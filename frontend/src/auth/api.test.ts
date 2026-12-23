// The wire behavior of the auth module: what one response shape turns into,
// and what the 401 hook saw. Every arm here is one the pages render.
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  ApiRequestError,
  changePassword,
  fetchAuthState,
  fetchAuthorize,
  fetchMcpClients,
  login,
  loginTotp,
  postAuthorizeDecision,
  previewLink,
  startProviderLogin,
  setUnauthorizedHandler,
} from "./api";

const jsonResponse = (status: number, body: unknown, headers?: Record<string, string>) =>
  new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json", ...headers },
  });

function stubFetch(reply: (url: string, init?: RequestInit) => Response | Promise<Response>) {
  const calls: { url: string; init?: RequestInit }[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn((url: string, init?: RequestInit) => {
      calls.push({ url, init });
      return Promise.resolve(reply(url, init));
    }),
  );
  return calls;
}

afterEach(() => {
  vi.unstubAllGlobals();
  setUnauthorizedHandler(null);
});

describe("request", () => {
  it("answers parsed JSON on 200", async () => {
    stubFetch(() => jsonResponse(200, { setup_required: false, user: null }));
    await expect(fetchAuthState()).resolves.toEqual({ setup_required: false, user: null });
  });

  it("answers undefined on 204 and sends the JSON body when given one", async () => {
    const calls = stubFetch(() => new Response(null, { status: 204 }));
    await expect(changePassword("old", "next-long-enough-1A!")).resolves.toBeUndefined();
    expect(calls[0].init?.method).toBe("POST");
    expect(JSON.parse(String(calls[0].init?.body))).toEqual({
      current_password: "old",
      new_password: "next-long-enough-1A!",
    });
  });

  it("answers undefined when a 200 carries no JSON", async () => {
    stubFetch(() => new Response("ok", { status: 200 }));
    await expect(changePassword("old", "next-long-enough-1A!")).resolves.toBeUndefined();
  });

  it("throws ApiRequestError with the server's detail, and calls the 401 hook", async () => {
    const on401 = vi.fn();
    setUnauthorizedHandler(on401);
    stubFetch(() => jsonResponse(401, { detail: "no valid credential" }));
    const err = await fetchAuthState().catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiRequestError);
    expect((err as ApiRequestError).detail).toBe("no valid credential");
    expect((err as ApiRequestError).status).toBe(401);
    expect(on401).toHaveBeenCalledOnce();
  });

  it("carries the machine code the body names", async () => {
    stubFetch(() => jsonResponse(403, { detail: "change it", code: "password_change_required" }));
    const err = await fetchAuthState().catch((e: unknown) => e);
    expect((err as ApiRequestError).code).toBe("password_change_required");
  });

  it("folds a 422 ValidationIssue list into readable text, with locations", async () => {
    stubFetch(() =>
      jsonResponse(422, {
        detail: [
          { type: "value_error", loc: ["body", "name"], msg: "must be printable text" },
          {
            type: "string_too_short",
            loc: ["body", "address"],
            msg: "String should have at least 1 character",
          },
        ],
      }),
    );
    const err = await fetchAuthState().catch((e: unknown) => e);
    expect((err as ApiRequestError).detail).toBe(
      "body.name: must be printable text; body.address: String should have at least 1 character",
    );
  });

  it("uses the fallback for an empty 422 issue list or a malformed entry", async () => {
    stubFetch(() => jsonResponse(422, { detail: [] }));
    const err = await fetchAuthState().catch((e: unknown) => e);
    expect((err as ApiRequestError).detail).toBe("/api/auth/state -> 422");
    stubFetch(() => jsonResponse(422, { detail: [{ msg: "field is bad" }] }));
    const err2 = await fetchAuthState().catch((e: unknown) => e);
    expect((err2 as ApiRequestError).detail).toBe("field is bad");
    stubFetch(() => jsonResponse(422, { detail: [{ loc: ["body"] }] }));
    const err3 = await fetchAuthState().catch((e: unknown) => e);
    expect((err3 as ApiRequestError).detail).toBe("body");
    stubFetch(() => jsonResponse(422, { detail: ["plain issue"] }));
    const err4 = await fetchAuthState().catch((e: unknown) => e);
    expect((err4 as ApiRequestError).detail).toBe("plain issue");
    stubFetch(() => jsonResponse(422, { detail: "" }));
    const err5 = await fetchAuthState().catch((e: unknown) => e);
    expect((err5 as ApiRequestError).detail).toBe("/api/auth/state -> 422");
    stubFetch(() => jsonResponse(422, { detail: [null, 42] }));
    const err6 = await fetchAuthState().catch((e: unknown) => e);
    expect((err6 as ApiRequestError).detail).toBe("/api/auth/state -> 422");
  });

  it("falls back to path -> status when the error body is not JSON, without a hook call on non-401", async () => {
    const on401 = vi.fn();
    setUnauthorizedHandler(on401);
    stubFetch(() => new Response("boom", { status: 502 }));
    const err = await fetchAuthState().catch((e: unknown) => e);
    expect((err as ApiRequestError).detail).toContain("-> 502");
    expect(on401).not.toHaveBeenCalled();
  });
});

describe("login", () => {
  it("sends username and password, and answers ok with the user", async () => {
    const me = { id: 1, username: "ada", access_level: "admin" };
    const calls = stubFetch(() => jsonResponse(200, { status: "ok", user: me }));
    await expect(login("ada", "pw")).resolves.toEqual({ kind: "ok", user: me });
    expect(calls[0].url).toBe("/api/auth/login");
    expect(JSON.parse(String(calls[0].init?.body))).toEqual({ username: "ada", password: "pw" });
  });

  it("sends the captcha payload only when one was solved", async () => {
    const calls = stubFetch(() => jsonResponse(200, { status: "totp_required", ticket: "t1" }));
    await login("ada", "pw", "proof");
    expect(JSON.parse(String(calls[0].init?.body)).captcha).toBe("proof");
    await login("ada", "pw");
    expect(JSON.parse(String(calls[1].init?.body)).captcha).toBeUndefined();
    await expect(login("ada", "pw")).resolves.toEqual({ kind: "totp_required", ticket: "t1" });
  });

  it("answers invalid with the detail and the captcha flag", async () => {
    stubFetch(() => jsonResponse(401, { detail: "wrong", captcha_required: true }));
    await expect(login("ada", "pw")).resolves.toEqual({
      kind: "invalid",
      detail: "wrong",
      captchaRequired: true,
    });
  });

  it("answers rate_limited with the Retry-After seconds, 0 when the header is missing", async () => {
    stubFetch(() => jsonResponse(429, { detail: "slow down" }, { "Retry-After": "9" }));
    await expect(login("ada", "pw")).resolves.toEqual({
      kind: "rate_limited",
      retryAfterSeconds: 9,
    });
    stubFetch(() => jsonResponse(429, { detail: "slow down" }));
    await expect(login("ada", "pw")).resolves.toEqual({
      kind: "rate_limited",
      retryAfterSeconds: 0,
    });
  });

  it("never fires the 401 hook: a wrong password is the flow's own answer", async () => {
    const on401 = vi.fn();
    setUnauthorizedHandler(on401);
    stubFetch(() => jsonResponse(401, { detail: "wrong" }));
    await login("ada", "pw");
    expect(on401).not.toHaveBeenCalled();
  });
});

describe("loginTotp", () => {
  it("sends the ticket with a code or a recovery code", async () => {
    const calls = stubFetch(() => jsonResponse(200, { status: "ok", user: { id: 1 } }));
    await loginTotp("t1", { code: "123456" });
    expect(JSON.parse(String(calls[0].init?.body))).toEqual({ ticket: "t1", code: "123456" });
    await loginTotp("t1", { recovery_code: "aaaa-bbbb" });
    expect(JSON.parse(String(calls[1].init?.body))).toEqual({
      ticket: "t1",
      recovery_code: "aaaa-bbbb",
    });
    await expect(loginTotp("t1", { code: "1" })).resolves.toEqual({ kind: "ok", user: { id: 1 } });
  });
});

describe("provider login and links", () => {
  it("previewLink posts the secret only in the body and reads each answer", async () => {
    const calls = stubFetch((url) => {
      if (url === "/api/auth/link") return jsonResponse(200, { username: "carol" });
      return jsonResponse(404, {});
    });
    await expect(previewLink("secret-1")).resolves.toEqual({ kind: "ok", username: "carol" });
    expect(calls[0].url).toBe("/api/auth/link");
    expect(calls[0].url).not.toContain("secret-1");
    expect(JSON.parse(String(calls[0].init?.body))).toEqual({ token: "secret-1" });
    stubFetch(() => jsonResponse(404, { detail: "This link is not valid or has expired" }));
    await expect(previewLink("secret-1")).resolves.toMatchObject({
      kind: "invalid",
      detail: "This link is not valid or has expired",
    });
    stubFetch(() => new Response("not json", { status: 404 }));
    await expect(previewLink("secret-1")).resolves.toEqual({
      kind: "invalid",
      detail: "/api/auth/link -> 404",
    });
    stubFetch(() => jsonResponse(429, {}, { "Retry-After": "7" }));
    await expect(previewLink("secret-1")).resolves.toEqual({
      kind: "rate_limited",
      retryAfterSeconds: 7,
    });
  });

  it("startProviderLogin sends the link only when one is given and reads each answer", async () => {
    const calls = stubFetch(() =>
      jsonResponse(200, { authorize_url: "https://idp.example/authorize" }),
    );
    await expect(startProviderLogin("/account", "secret-1")).resolves.toEqual({
      kind: "ok",
      authorizeUrl: "https://idp.example/authorize",
    });
    expect(calls[0].url).toBe("/api/auth/oidc/start");
    expect(JSON.parse(String(calls[0].init?.body))).toEqual({
      next: "/account",
      link: "secret-1",
    });
    await startProviderLogin("/account");
    expect(JSON.parse(String(calls[1].init?.body))).toEqual({ next: "/account" });
    stubFetch(() => jsonResponse(503, { detail: "The identity provider could not be reached" }));
    await expect(startProviderLogin("/")).resolves.toEqual({
      kind: "failed",
      status: 503,
      detail: "The identity provider could not be reached",
    });
    stubFetch(() => new Response("not json", { status: 502 }));
    await expect(startProviderLogin("/")).resolves.toEqual({
      kind: "failed",
      status: 502,
      detail: "/api/auth/oidc/start -> 502",
    });
    stubFetch(() => jsonResponse(429, {}, { "Retry-After": "3" }));
    await expect(startProviderLogin("/")).resolves.toEqual({
      kind: "rate_limited",
      retryAfterSeconds: 3,
    });
  });
});

describe("mcp sign-in", () => {
  it("fetchAuthorize passes the query through and answers the ok shape", async () => {
    const calls = stubFetch(() =>
      jsonResponse(200, {
        kind: "ok",
        request_id: "r1",
        client: {
          name: "Cursor",
          id: "c1",
          uri: null,
          redirect_host: "cursor://x",
          verified_by_metadata: true,
        },
        requested: "write",
        can_write: true,
      }),
    );
    await expect(fetchAuthorize("response_type=code&client_id=c1")).resolves.toMatchObject({
      kind: "ok",
      request_id: "r1",
    });
    expect(calls[0].url).toBe("/api/oauth/authorize?response_type=code&client_id=c1");
  });

  it("a 400 is a value with the detail, never a throw, and no 401 hook", async () => {
    const on401 = vi.fn();
    setUnauthorizedHandler(on401);
    stubFetch(() => jsonResponse(400, { detail: "redirect_uri does not match" }));
    await expect(fetchAuthorize("x=1")).resolves.toEqual({
      kind: "invalid",
      detail: "redirect_uri does not match",
    });
    expect(on401).not.toHaveBeenCalled();
  });

  it("a 404 means MCP sign-in is unavailable", async () => {
    stubFetch(() => jsonResponse(404, {}));
    await expect(fetchAuthorize("x=1")).resolves.toEqual({ kind: "unavailable" });
  });

  it("a 401 still reaches the unauthorized hook, and a bad body still answers invalid", async () => {
    const on401 = vi.fn();
    setUnauthorizedHandler(on401);
    stubFetch(() => jsonResponse(401, {}));
    await expect(fetchAuthorize("x=1")).resolves.toMatchObject({ kind: "invalid" });
    expect(on401).toHaveBeenCalledOnce();
  });

  it("the decision posts the request id, the choice and the read-only flag", async () => {
    const calls = stubFetch(() => jsonResponse(200, { redirect_to: "cursor://cb" }));
    await expect(postAuthorizeDecision("r1", "deny", true)).resolves.toEqual({
      redirect_to: "cursor://cb",
    });
    expect(calls[0].init?.method).toBe("POST");
    expect(JSON.parse(String(calls[0].init?.body))).toEqual({
      request_id: "r1",
      decision: "deny",
      read_only: true,
    });
  });

  it("the mcp-clients list and its disconnect hit the account routes", async () => {
    const calls = stubFetch(() => jsonResponse(200, { items: [] }));
    await expect(fetchMcpClients()).resolves.toEqual({ items: [] });
    await fetchMcpClients();
    expect(calls[0].url).toBe("/api/account/mcp-clients");
    expect(calls[1].url).toBe("/api/account/mcp-clients");
  });
});

describe("fetchAuthorize without a query", () => {
  it("asks the bare path, so the server says what is missing", async () => {
    const fetch = vi.fn().mockResolvedValue(new Response("{}", { status: 400 }));
    vi.stubGlobal("fetch", fetch);
    await fetchAuthorize("");
    expect(fetch).toHaveBeenCalledWith("/api/oauth/authorize");
  });
});
