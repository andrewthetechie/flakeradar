// The MCP approval page: what it shows, what it refuses, and the one-decision
// rule. `assign` is a mock — jsdom cannot navigate — while the scheme
// predicates run their real logic.
import { act, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
const assign = vi.fn();
vi.mock("./redirect", () => ({
  assign: (url: string) => assign(url),
  isWebUrl: (url: string) => /^https?:/i.test(url),
  isRefusedScheme: (url: string) => /^(javascript|data|blob|file):/i.test(url),
}));
import { AuthorizePage } from "./AuthorizePage";
import { AuthContext, type AuthInfo } from "./AuthContext";
import type { AuthorizeAnswer } from "./api";
import { aMe, jsonResponse } from "../test/authStub";

function at(path: string) {
  window.history.replaceState(null, "", path);
}

function renderPage() {
  const info: AuthInfo = {
    me: aMe({ username: "ada" }),
    totpAvailable: true,
    captchaAvailable: true,
    warnings: [],
    refresh: vi.fn(async () => {}),
    signOut: vi.fn(async () => {}),
  };
  return render(
    <AuthContext.Provider value={info}>
      <AuthorizePage />
    </AuthContext.Provider>,
  );
}

const okBase: Extract<AuthorizeAnswer, { kind: "ok" }> = {
  kind: "ok",
  request_id: "req-1",
  client: {
    name: "Cursor",
    id: "client-1",
    uri: "https://cursor.example",
    redirect_host: "cursor://ide.cursor.sh/callback",
    verified_by_metadata: true,
  },
  requested: "write",
  can_write: true,
};

function okAnswer(
  overrides: Partial<Extract<AuthorizeAnswer, { kind: "ok" }>> = {},
): AuthorizeAnswer {
  return { ...okBase, ...overrides };
}

function stubAuthorize(reply: () => AuthorizeAnswer) {
  const posts: unknown[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn((url: string, init?: RequestInit) => {
      if (url.startsWith("/api/oauth/authorize") && init?.method === "POST") {
        posts.push(JSON.parse(String(init.body)));
        return Promise.resolve(jsonResponse(200, { redirect_to: "cursor://callback" }));
      }
      if (url.startsWith("/api/oauth/authorize")) {
        const answer = reply();
        if (answer.kind === "invalid")
          return Promise.resolve(jsonResponse(400, { detail: answer.detail }));
        if (answer.kind === "unavailable") return Promise.resolve(jsonResponse(404, {}));
        return Promise.resolve(jsonResponse(200, answer));
      }
      return Promise.resolve(jsonResponse(200, {}));
    }),
  );
  return { posts };
}

beforeEach(() => at("/oauth/authorize?response_type=code&client_id=client-1"));
afterEach(() => {
  vi.unstubAllGlobals();
  vi.clearAllMocks();
  assign.mockReset();
  at("/");
});

describe("AuthorizePage", () => {
  it("shows the signed-in user, the client, its redirect host and the access in words", async () => {
    stubAuthorize(() => okAnswer());
    renderPage();
    expect(await screen.findByText("Cursor")).toBeInTheDocument();
    expect(screen.getByText(/Signed in as/)).toHaveTextContent("ada");
    expect(screen.getByText("cursor://ide.cursor.sh/callback")).toBeInTheDocument();
    expect(screen.getByText(/read access, plus MCP write tools/)).toBeInTheDocument();
    // Write requested and possible: the read-only choice is free.
    const checkbox = screen.getByRole("checkbox", { name: /Read only/ });
    expect(checkbox).not.toBeChecked();
    expect(checkbox).not.toBeDisabled();
  });

  it("warns when the client name is unverified, and stays quiet when verified", async () => {
    stubAuthorize(() => okAnswer({ client: { ...okBase.client, verified_by_metadata: false } }));
    const first = renderPage();
    expect(await screen.findByText(/name is unverified/)).toBeInTheDocument();
    first.unmount();

    // Same page, verified client: the warning is gone.
    stubAuthorize(() => okAnswer());
    renderPage();
    await screen.findAllByText("Cursor");
    expect(screen.queryByText(/name is unverified/)).toBeNull();
  });

  it("names the host that published a metadata client, and says the client chose the name", async () => {
    stubAuthorize(() =>
      okAnswer({
        client: { ...okBase.client, id: "https://evil.example/oauth/client.json" },
      }),
    );
    renderPage();
    const name = await screen.findByRole("heading", { level: 2, name: "Cursor" });
    expect(name.parentElement).toHaveTextContent("evil.example");
    expect(name.parentElement).toHaveTextContent("The client chose this name");
  });

  it("forces Read only on, with the reason, when only read was requested", async () => {
    stubAuthorize(() => okAnswer({ requested: "read" }));
    renderPage();
    const checkbox = await screen.findByRole("checkbox", { name: /Read only/ });
    expect(checkbox).toBeChecked();
    expect(checkbox).toBeDisabled();
    expect(screen.getByText(/asked only for read access/)).toBeInTheDocument();
    expect(screen.getByText(/read-only access to your Repos/)).toBeInTheDocument();
  });

  it("forces Read only on when the account cannot write", async () => {
    stubAuthorize(() => okAnswer({ can_write: false }));
    renderPage();
    const checkbox = await screen.findByRole("checkbox", { name: /Read only/ });
    expect(checkbox).toBeChecked();
    expect(checkbox).toBeDisabled();
    expect(screen.getByText(/account cannot write/)).toBeInTheDocument();
  });

  it("approve sends the decision once and hands the browser to a web redirect", async () => {
    const user = userEvent.setup();
    const posts: unknown[] = [];
    let resolvePost!: (resp: Response) => void;
    vi.stubGlobal(
      "fetch",
      vi.fn((_url: string, init?: RequestInit) => {
        if (init?.method === "POST") {
          posts.push(JSON.parse(String(init.body)));
          return new Promise<Response>((r) => (resolvePost = r));
        }
        return Promise.resolve(jsonResponse(200, okAnswer()));
      }),
    );
    renderPage();
    await screen.findByText("Cursor");
    // Leave Read only unticked: the approval carries write.
    await user.click(screen.getByRole("button", { name: "Approve" }));
    // While the decision is in flight, both buttons are down: a second
    // submission is impossible, and the request_id goes out once.
    expect(screen.getByRole("button", { name: "Sending…" })).toBeDisabled();
    await user.click(screen.getByRole("button", { name: "Deny" }));
    expect(posts).toEqual([{ request_id: "req-1", decision: "approve", read_only: false }]);
    resolvePost(jsonResponse(200, { redirect_to: "cursor://callback" }));
    await vi.waitFor(() => expect(assign).toHaveBeenCalledWith("cursor://callback"));
    // An app scheme leaves the page open, so it says the tab can be closed,
    // and the decision buttons are gone — there is nothing left to send.
    expect(await screen.findByText(/This page can be closed/)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Approve" })).toBeNull();
    expect(posts.length).toBe(1);
  });

  it("denies with read_only and shows the sent state", async () => {
    const user = userEvent.setup();
    const { posts } = stubAuthorize(() => okAnswer({ requested: "read" }));
    renderPage();
    await screen.findByText("Cursor");
    await user.click(screen.getByRole("button", { name: "Deny" }));
    await vi.waitFor(() => expect(posts.length).toBe(1));
    expect(posts[0]).toEqual({ request_id: "req-1", decision: "deny", read_only: true });
    expect(await screen.findByText(/The decision was sent/)).toBeInTheDocument();
  });

  it("ticking Read only off and on changes the approval it sends", async () => {
    const user = userEvent.setup();
    const { posts } = stubAuthorize(() => okAnswer());
    renderPage();
    await screen.findByText("Cursor");
    await user.click(screen.getByRole("checkbox", { name: /Read only/ })); // tick: read-only
    await user.click(screen.getByRole("button", { name: "Approve" }));
    await vi.waitFor(() => expect(posts.length).toBe(1));
    expect(posts[0]).toEqual({ request_id: "req-1", decision: "approve", read_only: true });
  });

  it("refuses a dangerous redirect scheme instead of opening it", async () => {
    const user = userEvent.setup();
    vi.stubGlobal(
      "fetch",
      vi.fn((_url: string, init?: RequestInit) => {
        if (init?.method === "POST") {
          return Promise.resolve(jsonResponse(200, { redirect_to: "javascript:alert(1)" }));
        }
        return Promise.resolve(jsonResponse(200, okAnswer()));
      }),
    );
    renderPage();
    await screen.findByText("Cursor");
    await user.click(screen.getByRole("button", { name: "Approve" }));
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("redirect this page refuses to open");
    expect(assign).not.toHaveBeenCalled();
  });

  it("shows a 400 and never redirects: no decision is sent", async () => {
    const { posts } = stubAuthorize(() => ({
      kind: "invalid",
      detail: "redirect_uri does not match",
    }));
    renderPage();
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("redirect_uri does not match");
    expect(screen.getByText(/Nothing was approved/)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Approve" })).toBeNull();
    expect(posts).toEqual([]);
  });

  it("says why when MCP sign-in is unavailable", async () => {
    stubAuthorize(() => ({ kind: "unavailable" }));
    renderPage();
    expect(
      await screen.findByText(
        /FLAKERADAR_PUBLIC_URL must be set to an https URL, or http on localhost/,
      ),
    ).toBeInTheDocument();
  });

  it("a failed decision announces the detail and allows a retry", async () => {
    const user = userEvent.setup();
    vi.stubGlobal(
      "fetch",
      vi.fn((_url: string, init?: RequestInit) => {
        if (init?.method === "POST")
          return Promise.resolve(jsonResponse(409, { detail: "already used" }));
        return Promise.resolve(jsonResponse(200, okAnswer()));
      }),
    );
    renderPage();
    await screen.findByText("Cursor");
    await user.click(screen.getByRole("button", { name: "Approve" }));
    expect(await screen.findByText("already used")).toBeInTheDocument();
    // The failure releases the guard: the user may try Deny instead.
    expect(screen.getByRole("button", { name: "Deny" })).toBeEnabled();
  });

  it("caps a very long client name visually", async () => {
    stubAuthorize(() =>
      okAnswer({
        client: { ...okBase.client, name: "a-very-long-client-name-without-spaces".repeat(6) },
      }),
    );
    renderPage();
    const name = await screen.findByText(/a-very-long-client-name-without-spaces/);
    expect(name.className).toContain("line-clamp-2");
    expect(name.className).toContain("[overflow-wrap:anywhere]");
  });
});

describe("AuthorizePage failures", () => {
  it.each([
    ["an error", new Error("connection refused"), "connection refused"],
    ["any other rejection", "offline", "offline"],
  ])("says that the API is unreachable after %s", async (_kind, rejection, shown) => {
    vi.stubGlobal("fetch", vi.fn().mockRejectedValue(rejection));
    renderPage();
    expect(await screen.findByRole("alert")).toHaveTextContent(
      `Could not reach the FlakeRadar API (${shown}).`,
    );
  });

  it.each([
    ["answers", () => Promise.resolve(jsonResponse(200, okAnswer()))],
    ["fails", () => Promise.reject(new Error("late"))],
  ])("ignores a request that %s after the page is gone", async (_kind, settle) => {
    const errors = vi.spyOn(console, "error");
    let release = () => {};
    const held = new Promise<void>((done) => (release = done));
    vi.stubGlobal(
      "fetch",
      vi.fn(() => held.then(settle)),
    );
    renderPage().unmount();
    await act(async () => release());
    expect(errors).not.toHaveBeenCalled();
  });

  it("sends one decision when the button is clicked twice before it redraws", async () => {
    const { posts } = stubAuthorize(() => okAnswer());
    renderPage();
    await screen.findByText("Cursor");
    const approve = screen.getByRole("button", { name: "Approve" });
    await act(async () => {
      approve.click();
      approve.click();
    });
    expect(posts).toHaveLength(1);
  });

  it("shows a network failure of the decision and allows a retry", async () => {
    const user = userEvent.setup();
    vi.stubGlobal(
      "fetch",
      vi.fn((_url: string, init?: RequestInit) =>
        init?.method === "POST"
          ? Promise.reject("offline")
          : Promise.resolve(jsonResponse(200, okAnswer())),
      ),
    );
    renderPage();
    await screen.findByText("Cursor");
    await user.click(screen.getByRole("button", { name: "Approve" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("offline");
    expect(screen.getByRole("button", { name: "Approve" })).toBeEnabled();
  });

  it("has words for a 400 that gives none", async () => {
    vi.stubGlobal("fetch", vi.fn().mockResolvedValue(jsonResponse(400, {})));
    renderPage();
    expect(await screen.findByRole("alert")).toHaveTextContent("The sign-in request is not valid.");
  });
});

describe("AuthorizePage rendering details", () => {
  it("keeps the client query intact when asking the API", async () => {
    at("/oauth/authorize?response_type=code&client_id=c-9&scope=mcp%3Awrite&code_challenge=xyz");
    const urls: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => {
        urls.push(url);
        return Promise.resolve(jsonResponse(200, okAnswer()));
      }),
    );
    renderPage();
    await screen.findByText("Cursor");
    expect(urls[0]).toBe(
      "/api/oauth/authorize?response_type=code&client_id=c-9&scope=mcp%3Awrite&code_challenge=xyz",
    );
  });

  it("the page shows the sent state inside the card, not an alert", async () => {
    const user = userEvent.setup();
    stubAuthorize(() => okAnswer({ requested: "read" }));
    renderPage();
    await screen.findByText("Cursor");
    await user.click(screen.getByRole("button", { name: "Deny" }));
    const status = await screen.findByText(/^The decision was sent/);
    expect(status).toHaveAttribute("role", "status");
    void within;
  });
});
