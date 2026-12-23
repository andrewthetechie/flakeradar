// The MCP approval page: what it shows, what it refuses, and the one-decision
// rule. `assign` is a mock — jsdom cannot navigate — while the scheme
// predicates run their real logic.
import { act, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
const assign = vi.fn();
const trustedEvents = vi.hoisted(() => new WeakSet<Event>());
vi.mock("./trustedEvent", () => ({
  isTrustedEvent: (event: Event) => trustedEvents.has(event),
}));
vi.mock("./redirect", () => ({
  assign: (url: string) => assign(url),
  isWebUrl: (url: string) => /^https?:/i.test(url),
  isRefusedScheme: (url: string) => /^(javascript|data|blob|file):/i.test(url),
}));
import { AuthorizePage } from "./AuthorizePage";
import { AuthContext, type AuthInfo } from "./AuthContext";
import type { AuthorizeAnswer } from "./api";
import { aMe, jsonResponse, unmatched } from "../test/authStub";

function at(path: string) {
  window.history.replaceState(null, "", path);
}

function renderPage() {
  const info: AuthInfo = {
    me: aMe({ username: "ada" }),
    totpAvailable: true,
    captchaAvailable: true,
    provider: null,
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

/** Stubs the one endpoint the page talks to; any other request fails the test. */
function stubApi(reply: (url: string, init?: RequestInit) => Promise<Response>) {
  vi.stubGlobal(
    "fetch",
    vi.fn((url: string, init?: RequestInit) =>
      url.startsWith("/api/oauth/authorize") ? reply(url, init) : unmatched(url),
    ),
  );
}

function stubAuthorize(reply: () => AuthorizeAnswer) {
  const posts: unknown[] = [];
  stubApi((_url, init) => {
    if (init?.method === "POST") {
      posts.push(JSON.parse(String(init.body)));
      return Promise.resolve(jsonResponse(200, { redirect_to: "cursor://callback" }));
    }
    const answer = reply();
    if (answer.kind === "invalid")
      return Promise.resolve(jsonResponse(400, { detail: answer.detail }));
    if (answer.kind === "unavailable") return Promise.resolve(jsonResponse(404, {}));
    return Promise.resolve(jsonResponse(200, answer));
  });
  return { posts };
}

beforeEach(() => {
  at("/oauth/authorize?response_type=code&client_id=client-1");
  Object.defineProperty(document, "visibilityState", { configurable: true, value: "visible" });
  vi.spyOn(document, "hasFocus").mockReturnValue(true);
});
afterEach(() => {
  vi.unstubAllGlobals();
  vi.clearAllMocks();
  vi.restoreAllMocks();
  assign.mockReset();
  at("/");
});

/** A real user gesture (jsdom events are untrusted unless marked). */
function realGesture(key = "Tab") {
  const event = new KeyboardEvent("keydown", { key, bubbles: true });
  trustedEvents.add(event);
  document.dispatchEvent(event);
}

/** Arms the one-second guard and waits for both decision buttons to enable. */
async function waitReady() {
  realGesture();
  await vi.waitFor(() => expect(screen.getByRole("button", { name: "Deny" })).toBeEnabled(), {
    timeout: 3000,
  });
}

describe("AuthorizePage", () => {
  it("shows the signed-in user, the client, its redirect host and the access in words", async () => {
    stubAuthorize(() => okAnswer());
    renderPage();
    expect(await screen.findByText("Cursor")).toBeInTheDocument();
    expect(screen.getByText(/Signed in as/)).toHaveTextContent("ada");
    expect(screen.getByText("cursor://ide.cursor.sh/callback")).toBeInTheDocument();
    expect(screen.getByText(/read access, plus MCP write tools/)).toBeInTheDocument();
    // Write requested and possible: Read only is chosen by default.
    expect(screen.getByRole("radio", { name: /Read only/ })).toBeChecked();
    expect(screen.getByRole("radio", { name: /Read only/ })).not.toBeDisabled();
    expect(screen.getByRole("radio", { name: /Full access/ })).not.toBeChecked();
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
    const readOnly = await screen.findByRole("radio", { name: /Read only/ });
    expect(readOnly).toBeChecked();
    expect(readOnly).toBeDisabled();
    expect(screen.getByRole("radio", { name: /Full access/ })).toBeDisabled();
    expect(screen.getByText(/asked only for read access/)).toBeInTheDocument();
    expect(screen.getByText(/read-only access to your Repos/)).toBeInTheDocument();
  });

  it("forces Read only on when the account cannot write", async () => {
    stubAuthorize(() => okAnswer({ can_write: false }));
    renderPage();
    const readOnly = await screen.findByRole("radio", { name: /Read only/ });
    expect(readOnly).toBeChecked();
    expect(readOnly).toBeDisabled();
    expect(screen.getByText(/account cannot write/)).toBeInTheDocument();
  });

  it("approve sends the decision once and hands the browser to a web redirect", async () => {
    const user = userEvent.setup();
    const posts: unknown[] = [];
    let resolvePost!: (resp: Response) => void;
    stubApi((_url: string, init?: RequestInit) => {
      if (init?.method === "POST") {
        posts.push(JSON.parse(String(init.body)));
        return new Promise<Response>((r) => (resolvePost = r));
      }
      return Promise.resolve(jsonResponse(200, okAnswer()));
    });
    renderPage();
    await screen.findByText("Cursor");
    // Choose Full access: the approval carries write.
    await user.click(screen.getByRole("radio", { name: /Full access/ }));
    await waitReady();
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
    await waitReady();
    await user.click(screen.getByRole("button", { name: "Deny" }));
    await vi.waitFor(() => expect(posts.length).toBe(1));
    expect(posts[0]).toEqual({ request_id: "req-1", decision: "deny", read_only: true });
    expect(await screen.findByText(/The decision was sent/)).toBeInTheDocument();
  });

  it("sends read_only true when Read only is chosen, and false for Full access", async () => {
    const user = userEvent.setup();
    const { posts } = stubAuthorize(() => okAnswer());
    renderPage();
    await screen.findByText("Cursor");
    await user.click(screen.getByRole("radio", { name: /Full access/ }));
    expect(screen.getByText(/Full access adds MCP write tools/)).toBeInTheDocument();
    await waitReady();
    await user.click(screen.getByRole("button", { name: "Approve" }));
    await vi.waitFor(() => expect(posts.length).toBe(1));
    expect(posts[0]).toEqual({ request_id: "req-1", decision: "approve", read_only: false });
    expect(await screen.findByText(/This page can be closed/)).toBeInTheDocument();
  });

  it("switching from Full access back to Read only sends read_only true", async () => {
    const user = userEvent.setup();
    const { posts } = stubAuthorize(() => okAnswer());
    renderPage();
    await screen.findByText("Cursor");
    await user.click(screen.getByRole("radio", { name: /Full access/ }));
    await user.click(screen.getByRole("radio", { name: /Read only/ }));
    expect(screen.getByRole("radio", { name: /Read only/ })).toBeChecked();
    expect(screen.queryByText(/Full access adds MCP write tools/)).toBeNull();
    await waitReady();
    await user.click(screen.getByRole("button", { name: "Approve" }));
    await vi.waitFor(() => expect(posts.length).toBe(1));
    expect(posts[0]).toEqual({ request_id: "req-1", decision: "approve", read_only: true });
  });

  it("refuses a dangerous redirect scheme instead of opening it", async () => {
    const user = userEvent.setup();
    stubApi((_url: string, init?: RequestInit) => {
      if (init?.method === "POST") {
        return Promise.resolve(jsonResponse(200, { redirect_to: "javascript:alert(1)" }));
      }
      return Promise.resolve(jsonResponse(200, okAnswer()));
    });
    renderPage();
    await screen.findByText("Cursor");
    await waitReady();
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
    stubApi((_url: string, init?: RequestInit) => {
      if (init?.method === "POST")
        return Promise.resolve(jsonResponse(409, { detail: "already used" }));
      return Promise.resolve(jsonResponse(200, okAnswer()));
    });
    renderPage();
    await screen.findByText("Cursor");
    await waitReady();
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
    stubApi(() => Promise.reject(rejection));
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
    stubApi(() => held.then(settle));
    renderPage().unmount();
    await act(async () => release());
    expect(errors).not.toHaveBeenCalled();
  });

  it("sends one decision when the button is clicked twice before it redraws", async () => {
    const { posts } = stubAuthorize(() => okAnswer());
    renderPage();
    await screen.findByText("Cursor");
    await waitReady();
    const approve = screen.getByRole("button", { name: "Approve" });
    await act(async () => {
      approve.click();
      approve.click();
    });
    expect(posts).toHaveLength(1);
    expect(await screen.findByText(/This page can be closed/)).toBeInTheDocument();
  });

  it("shows a network failure of the decision and allows a retry", async () => {
    const user = userEvent.setup();
    stubApi((_url: string, init?: RequestInit) =>
      init?.method === "POST"
        ? Promise.reject("offline")
        : Promise.resolve(jsonResponse(200, okAnswer())),
    );
    renderPage();
    await screen.findByText("Cursor");
    await waitReady();
    await user.click(screen.getByRole("button", { name: "Approve" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("offline");
    expect(screen.getByRole("button", { name: "Approve" })).toBeEnabled();
  });

  it("has words for a 400 that gives none", async () => {
    stubApi(() => Promise.resolve(jsonResponse(400, {})));
    renderPage();
    expect(await screen.findByRole("alert")).toHaveTextContent("The sign-in request is not valid.");
  });
});

describe("AuthorizePage rendering details", () => {
  it("keeps the client query intact when asking the API", async () => {
    at("/oauth/authorize?response_type=code&client_id=c-9&scope=mcp%3Awrite&code_challenge=xyz");
    const urls: string[] = [];
    stubApi((url: string) => {
      urls.push(url);
      return Promise.resolve(jsonResponse(200, okAnswer()));
    });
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
    await waitReady();
    await user.click(screen.getByRole("button", { name: "Deny" }));
    const status = await screen.findByText(/^The decision was sent/);
    expect(status).toHaveAttribute("role", "status");
    void within;
  });
});

describe("AuthorizePage: deliberate decision guard (finding F-DBLCLICK)", () => {
  beforeEach(() => {
    Object.defineProperty(document, "visibilityState", { configurable: true, value: "visible" });
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

  it("keeps Approve and Deny disabled until focused and visible for a second and a real gesture", async () => {
    stubAuthorize(() => okAnswer({ requested: "read" }));
    renderPage();
    await screen.findByText("Cursor");
    const approve = screen.getByRole("button", { name: "Approve" });
    const deny = screen.getByRole("button", { name: "Deny" });
    expect(approve).toBeDisabled();
    expect(deny).toBeDisabled();
    expect(approve).toHaveAccessibleDescription(/visible and focused/);
    expect(deny).toHaveAccessibleDescription(/visible and focused/);

    // Time alone does not arm it, and synthetic events do not count.
    await sleep(1100);
    expect(approve).toBeDisabled();
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "Tab", bubbles: true }));
    document.dispatchEvent(new MouseEvent("pointermove", { bubbles: true }));
    await sleep(50);
    expect(approve).toBeDisabled();

    // A real gesture after the second has passed arms both.
    realGesture();
    await vi.waitFor(() => expect(approve).toBeEnabled());
    expect(deny).toBeEnabled();
  });

  it("restarts the wait and the gesture requirement after focus returns", async () => {
    stubAuthorize(() => okAnswer({ requested: "read" }));
    renderPage();
    await screen.findByText("Cursor");
    const approve = screen.getByRole("button", { name: "Approve" });
    realGesture();
    await sleep(300);
    window.dispatchEvent(new Event("blur"));
    expect(approve).toBeDisabled();

    await sleep(1100);
    expect(approve).toBeDisabled();
    window.dispatchEvent(new Event("focus"));
    await sleep(1100);
    // The earlier gesture no longer counts after the break.
    expect(approve).toBeDisabled();
    realGesture();
    await vi.waitFor(() => expect(approve).toBeEnabled());
  });

  it("steady clicks for three seconds with a moving pointer approve nothing", async () => {
    const { posts } = stubAuthorize(() => okAnswer({ requested: "read" }));
    renderPage();
    await screen.findByText("Cursor");
    const approve = screen.getByRole("button", { name: "Approve" });
    const deny = screen.getByRole("button", { name: "Deny" });
    for (let elapsed = 0; elapsed < 3000; elapsed += 125) {
      for (const type of ["pointermove", "pointerdown"]) {
        const event = new MouseEvent(type, { bubbles: true });
        trustedEvents.add(event);
        document.dispatchEvent(event);
      }
      approve.dispatchEvent(new MouseEvent("click", { bubbles: true }));
      await sleep(125);
    }
    expect(approve).toBeDisabled();
    expect(deny).toBeDisabled();
    expect(posts).toEqual([]);
  });

  it("offers Read only and Full access with Read only selected when write is requested", async () => {
    stubAuthorize(() => okAnswer({ requested: "write" }));
    renderPage();
    await screen.findByText("Cursor");
    expect(screen.getByRole("radio", { name: /Read only/ })).toBeChecked();
    expect(screen.getByRole("radio", { name: /Full access/ })).not.toBeChecked();
  });
});
