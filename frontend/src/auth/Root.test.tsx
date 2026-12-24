// The shell's routing table: what each /api/auth/state answer and each path
// shows, the return target on a 401, and the sign-out move.
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import Root, { WarningBanner } from "./Root";
import { returnTargetFrom } from "./routes";
import { anAuthState, aMe, jsonResponse, stubAuthFetch } from "../test/authStub";
import { aTest } from "../test/fixtures";

/** The file's waitFor with a roomy ceiling: the full suite runs 48 jsdom
 *  environments in parallel, and the 1s default has flaked under that load. */
const wait = (fn: () => void) => vi.waitFor(fn, { timeout: 5000 });
import type { Me } from "./api";

/** Dashboard and account reads that answer neutral values, so a signed-in
 *  render is quiet: a wrong stub answers `{}` and the tree crashes. */
function stubSignedIn(user: Me) {
  return [
    ["/api/auth/state", () => jsonResponse(200, anAuthState({ user }))],
    ["/api/repos", () => jsonResponse(200, [])],
    ["/api/summary", () => jsonResponse(200, emptySummary())],
    ["/api/tests", () => jsonResponse(200, { items: [], total: 0, page: 1, page_size: 50 })],
    ["/api/reports/summary", () => jsonResponse(200, { pending: 0, failed: 0 })],
    ["/api/jobs/summary", () => jsonResponse(200, { pipelines: [] })],
    ["/api/jobs", () => jsonResponse(200, { items: [], total: 0, page: 1, page_size: 50 })],
    ["/api/account/sessions", () => jsonResponse(200, { items: [] })],
    ["/api/account/mcp-clients", () => jsonResponse(200, { items: [] })],
    ["/api/account/activity", () => jsonResponse(200, { items: [], total: 0 })],
    ["/api/admin/users", () => jsonResponse(200, { items: [], total: 0 })],
    ["/api/admin/group-mappings", () => jsonResponse(200, { rules: [] })],
    ["/api/admin/tokens", () => jsonResponse(200, { items: [], total: 0 })],
    ["/api/admin/trackers", () => jsonResponse(200, { items: [], total: 0 })],
    ["/api/admin/repos", () => jsonResponse(200, { items: [], total: 0 })],
    ["/api/admin/audit", () => jsonResponse(200, { items: [], total: 0 })],
    [
      "/api/oauth/authorize",
      () =>
        jsonResponse(200, {
          request_id: "r1",
          client: {
            name: "Cursor",
            id: "c1",
            uri: null,
            redirect_host: "cursor://x",
            verified_by_metadata: true,
          },
          requested: "read",
          can_write: false,
        }),
    ],
  ] as const satisfies Array<[string, () => Response]>;
}

/** The dashboard tiles' neutral answer, so a signed-in render gets that far. */
function emptySummary() {
  return {
    total_tests: 0,
    flaky_tests: 0,
    suspect_tests: 0,
    confirmed_flaky_tests: 0,
    new_flaky_7d: 0,
    total_runs: 0,
    executions_30d: 0,
    failures_30d: 0,
    flake_threshold: 0.5,
    category_counts: { network: 0, environment: 0, timing: 0, assertion: 0, other: 0 },
  };
}

function at(path: string) {
  window.history.replaceState(null, "", path);
}

afterEach(() => {
  vi.unstubAllGlobals();
  at("/");
});

describe("the shell", () => {
  it("shows a loading state, then the error banner with Try again when the state call fails", async () => {
    const user = userEvent.setup();
    vi.stubGlobal(
      "fetch",
      vi.fn(() => Promise.reject(new TypeError("network down"))),
    );
    render(<Root />);
    expect(screen.getByRole("status")).toHaveTextContent("Loading FlakeRadar…");
    await wait(() =>
      expect(screen.getByRole("alert")).toHaveTextContent("Could not reach the FlakeRadar API"),
    );
    // A retry that succeeds routes on from the error state.
    vi.stubGlobal(
      "fetch",
      vi.fn(() => Promise.resolve(jsonResponse(200, anAuthState()))),
    );
    await user.click(screen.getByRole("button", { name: "Try again" }));
    await wait(() => expect(screen.getByLabelText("Repo")).toBeInTheDocument());
  });

  it("setup_required shows /setup, whichever path was typed", async () => {
    at("/account");
    const urls = stubAuthFetch([
      [
        "/api/auth/state",
        () => jsonResponse(200, anAuthState({ setup_required: true, user: null })),
      ],
    ]);
    render(<Root />);
    await wait(() => expect(screen.getByText(/Create the first admin/)).toBeInTheDocument());
    await wait(() => expect(window.location.pathname).toBe("/setup"));
    // No dashboard call was made: the only request so far is the state call.
    expect(urls).toEqual(["/api/auth/state"]);
  });

  it("no user shows /login; a signed-in-path deep link becomes the return target", async () => {
    at("/account");
    stubAuthFetch([["/api/auth/state", () => jsonResponse(200, anAuthState({ user: null }))]]);
    render(<Root />);
    await wait(() => expect(screen.getByRole("heading", { name: "Sign in" })).toBeInTheDocument());
    // The URL is rewritten by an effect, after the page has rendered.
    await wait(() =>
      expect(window.location.pathname + window.location.search).toBe("/login?next=%2Faccount"),
    );
  });

  it("a signed-in user reaches the MCP approval page", async () => {
    stubAuthFetch([...stubSignedIn(aMe({ access_level: "write" }))]);
    render(<Root />);
    await wait(() => expect(screen.getByLabelText("Repo")).toBeInTheDocument());
    at("/oauth/authorize?response_type=code&client_id=c-1");
    window.dispatchEvent(new PopStateEvent("popstate"));
    await wait(() =>
      expect(screen.getByRole("heading", { name: "Authorize client" })).toBeInTheDocument(),
    );
  });

  it("signed out, the authorize path and query become the return target", async () => {
    at("/oauth/authorize?response_type=code&client_id=c-1&scope=mcp%3Aread");
    stubAuthFetch([["/api/auth/state", () => jsonResponse(200, anAuthState({ user: null }))]]);
    render(<Root />);
    await wait(() => expect(screen.getByRole("heading", { name: "Sign in" })).toBeInTheDocument());
    // The query round-trips exactly (the %-in-%3A is itself encoded in the URL).
    await wait(() =>
      expect(returnTargetFrom(window.location.search)).toBe(
        "/oauth/authorize?response_type=code&client_id=c-1&scope=mcp%3Aread",
      ),
    );
  });

  it("a signed-out dashboard deep link becomes the return target, query included", async () => {
    at("/?repo=demo/shop&view=jobs&test=9");
    const urls = stubAuthFetch([
      ["/api/auth/state", () => jsonResponse(200, anAuthState({ user: null }))],
    ]);
    render(<Root />);
    await vi.waitFor(() =>
      expect(screen.getByRole("heading", { name: "Sign in" })).toBeInTheDocument(),
    );
    // The whole path and query, ready to come back after signing in.
    await wait(() =>
      expect(window.location.pathname + window.location.search).toBe(
        "/login?next=%2F%3Frepo%3Ddemo%2Fshop%26view%3Djobs%26test%3D9",
      ),
    );
    // Nothing of the dashboard was requested: only the state call.
    expect(urls).toEqual(["/api/auth/state"]);
  });

  it("signed out, a link secret is read from the fragment and removed before the rewrite", async () => {
    at("/login#link=secret-root-1");
    stubAuthFetch([
      ["/api/auth/state", () => jsonResponse(200, anAuthState({ user: null }))],
      ["/api/auth/link", () => jsonResponse(200, { username: "carol" })],
    ]);
    render(<Root />);
    await wait(() => expect(screen.getByText("carol")).toBeInTheDocument());
    await wait(() => expect(window.location.hash).toBe(""));
    expect(window.location.pathname + window.location.search).toBe("/login");
  });

  it("signed in, a link fragment is removed from the address", async () => {
    at("/login#link=secret-root-2");
    stubAuthFetch([...stubSignedIn(aMe({ access_level: "admin" }))]);
    render(<Root />);
    await wait(() => expect(screen.getByLabelText("Repo")).toBeInTheDocument());
    await wait(() => expect(window.location.hash).toBe(""));
  });

  it("a link pasted into an open tab reloads for a link fragment only", async () => {
    at("/login");
    stubAuthFetch([["/api/auth/state", () => jsonResponse(200, anAuthState({ user: null }))]]);
    render(<Root />);
    await wait(() => expect(screen.getByRole("heading", { name: "Sign in" })).toBeInTheDocument());
    const reload = vi.fn();
    vi.stubGlobal("location", { hash: "#other=1", reload });
    window.dispatchEvent(new HashChangeEvent("hashchange"));
    expect(reload).not.toHaveBeenCalled();
    vi.stubGlobal("location", { hash: "#link=abc", reload });
    window.dispatchEvent(new HashChangeEvent("hashchange"));
    expect(reload).toHaveBeenCalledTimes(1);
  });

  it("an explicit /login?next= keeps its own target", async () => {
    at("/login?next=%2F%3Frepo%3Dx");
    stubAuthFetch([["/api/auth/state", () => jsonResponse(200, anAuthState({ user: null }))]]);
    render(<Root />);
    await wait(() => expect(screen.getByRole("heading", { name: "Sign in" })).toBeInTheDocument());
    await wait(() => expect(window.location.search).toBe("?next=%2F%3Frepo%3Dx"));
  });

  it("a provider refusal keeps its code in the address so a reload shows it again", async () => {
    at("/login?provider_error=no_group_match");
    stubAuthFetch([["/api/auth/state", () => jsonResponse(200, anAuthState({ user: null }))]]);
    render(<Root />);
    await wait(() =>
      expect(screen.getByRole("alert")).toHaveTextContent("None of your groups grants access"),
    );
    await wait(() =>
      expect(window.location.pathname + window.location.search).toBe(
        "/login?provider_error=no_group_match",
      ),
    );
  });

  it("must_change_password shows the gate, not the dashboard", async () => {
    stubAuthFetch([
      [
        "/api/auth/state",
        () => jsonResponse(200, anAuthState({ user: aMe({ must_change_password: true }) })),
      ],
    ]);
    render(<Root />);
    await wait(() =>
      expect(screen.getByRole("heading", { name: "Choose your own password" })).toBeInTheDocument(),
    );
    expect(screen.queryByLabelText("Repo")).toBeNull();
  });

  it("a signed-in user reaches the dashboard, the account page and the admin pages", async () => {
    stubAuthFetch([...stubSignedIn(aMe({ access_level: "admin" }))]);
    render(<Root />);
    await wait(() => expect(screen.getByLabelText("Repo")).toBeInTheDocument());

    at("/account");
    window.dispatchEvent(new PopStateEvent("popstate"));
    await wait(() => expect(screen.getByRole("heading", { name: "Account" })).toBeInTheDocument());

    at("/admin/users");
    window.dispatchEvent(new PopStateEvent("popstate"));
    await wait(() => expect(screen.getByRole("heading", { name: "Users" })).toBeInTheDocument());

    at("/admin/group-mappings");
    window.dispatchEvent(new PopStateEvent("popstate"));
    await wait(() =>
      expect(screen.getByRole("heading", { name: "Group mapping" })).toBeInTheDocument(),
    );
  });

  it("a non-admin on an admin path sees the dashboard", async () => {
    at("/admin/users");
    stubAuthFetch([...stubSignedIn(aMe({ access_level: "write" }))]);
    render(<Root />);
    await wait(() => expect(screen.getByLabelText("Repo")).toBeInTheDocument());
    expect(screen.queryByRole("heading", { name: "Users" })).toBeNull();
  });

  it("a read-only User on an admin path gets the dashboard with the shell's context", async () => {
    at("/admin/users");
    stubAuthFetch([
      [
        "/api/auth/state",
        () => jsonResponse(200, anAuthState({ user: aMe({ access_level: "read" }) })),
      ],
      ["/api/repos", () => jsonResponse(200, [])],
      ["/api/summary", () => jsonResponse(200, emptySummary())],
      [
        "/api/tests",
        () =>
          jsonResponse(200, {
            items: [
              aTest({
                id: 1,
                repo: "demo/shop",
                project: "default",
                fingerprint: "f",
                classname: "c",
                name: "renders",
                tier: "flaky",
                last_status: "failed",
              }),
            ],
            total: 1,
            page: 1,
            page_size: 50,
          }),
      ],
      ["/api/reports/summary", () => jsonResponse(200, { pending: 0, failed: 0 })],
      ["/api/jobs/summary", () => jsonResponse(200, { pipelines: [] })],
      ["/api/jobs", () => jsonResponse(200, { items: [], total: 0, page: 1, page_size: 50 })],
    ]);
    render(<Root />);
    await wait(() =>
      expect(screen.getByRole("heading", { name: "Flakiness leaderboard" })).toBeInTheDocument(),
    );
    expect(screen.getByRole("button", { name: "ada" })).toBeInTheDocument();
    expect(screen.queryByRole("columnheader", { name: "Quarantine" })).toBeNull();
    expect(screen.queryByRole("button", { name: /Quarantine/ })).toBeNull();
    expect(screen.queryByRole("heading", { name: "Users" })).toBeNull();
  });

  it("shows only the no-local-admin banner when no 2FA key warning is present", async () => {
    stubAuthFetch([
      [
        "/api/auth/state",
        () =>
          jsonResponse(
            200,
            anAuthState({
              user: aMe({ access_level: "admin" }),
              warnings: [{ code: "no_local_admin", affected: 0 }],
            }),
          ),
      ],
      ...stubSignedIn(aMe({ access_level: "admin" })).slice(1),
    ]);
    render(<Root />);
    await wait(() => expect(screen.getAllByRole("alert")).toHaveLength(1));
    expect(screen.getByRole("alert")).toHaveTextContent("No active local admin exists.");
    expect(screen.queryByText(/2FA secrets cannot be decrypted/)).toBeNull();
  });

  it("shows both admin banners at the same time", async () => {
    stubAuthFetch([
      [
        "/api/auth/state",
        () =>
          jsonResponse(
            200,
            anAuthState({
              user: aMe({ access_level: "admin" }),
              warnings: [
                { code: "totp_key_unreadable", affected: 2 },
                { code: "no_local_admin", affected: 0 },
              ],
            }),
          ),
      ],
      ...stubSignedIn(aMe({ access_level: "admin" })).slice(1),
    ]);
    render(<Root />);
    await wait(() => expect(screen.getAllByRole("alert")).toHaveLength(2));
    const alerts = screen.getAllByRole("alert");
    expect(alerts[0]).toHaveTextContent("2FA secrets cannot be decrypted.");
    expect(alerts[1]).toHaveTextContent("No active local admin exists.");
    expect(alerts[1]).toHaveTextContent("create an admin User with a password");
    expect(alerts[0].parentElement).toBe(alerts[1].parentElement);
    expect(alerts[0]).toHaveClass("rounded-lg");
    expect(alerts[1]).toHaveClass("rounded-lg");
  });

  it("the admin sees the unreadable-key banner with the affected count and the repair", async () => {
    stubAuthFetch([
      [
        "/api/auth/state",
        () =>
          jsonResponse(
            200,
            anAuthState({
              user: aMe({ access_level: "admin" }),
              warnings: [{ code: "totp_key_unreadable", affected: 3 }],
            }),
          ),
      ],
      ["/api/repos", () => jsonResponse(200, [])],
      ["/api/summary", () => jsonResponse(200, emptySummary())],
      ["/api/tests", () => jsonResponse(200, { items: [], total: 0, page: 1, page_size: 50 })],
      ["/api/reports/summary", () => jsonResponse(200, { pending: 0, failed: 0 })],
      ["/api/jobs/summary", () => jsonResponse(200, { pipelines: [] })],
      ["/api/jobs", () => jsonResponse(200, { items: [], total: 0, page: 1, page_size: 50 })],
    ]);
    render(<Root />);
    const banner = await wait(() => screen.findByRole("alert"));
    expect(banner).toHaveTextContent("2FA secrets cannot be decrypted.");
    expect(banner).toHaveTextContent("3 users have");
    expect(banner).toHaveTextContent(
      "FLAKERADAR_ENCRYPTION_KEY (or FLAKERADAR_ENCRYPTION_KEY_FILE)",
    );
    expect(banner).toHaveTextContent("FLAKERADAR_ENCRYPTION_KEY_PREVIOUS");
  });

  it("renders a failing-Tracker banner naming up to five and counting the rest", () => {
    render(
      <WarningBanner
        warnings={[
          {
            code: "tracker_failing",
            trackers: ["GitHub", "GitLab", "Forgejo", "Jira", "Linear", "Extra", "More"],
          },
        ]}
      />,
    );
    const banner = screen.getByRole("alert");
    expect(banner).toHaveTextContent(
      'Trackers "GitHub", "GitLab", "Forgejo", "Jira", "Linear" and 2 more are failing.',
    );
    expect(banner).not.toHaveTextContent("Extra");
    expect(banner).not.toHaveTextContent("More");
    expect(banner.querySelector("a")).toHaveAttribute("href", "/admin/trackers");
    expect(banner).toHaveTextContent("to see the errors and test the connections.");
  });

  it("renders one failing Tracker as singular and both warnings together", () => {
    render(
      <WarningBanner
        warnings={[
          { code: "totp_key_unreadable", affected: 1 },
          { code: "tracker_failing", trackers: ["GitHub"] },
        ]}
      />,
    );
    const banners = screen.getAllByRole("alert");
    expect(banners).toHaveLength(2);
    expect(banners[0]).toHaveTextContent("1 user has 2FA enabled");
    expect(banners[1]).toHaveTextContent('Tracker "GitHub" is failing.');
    expect(banners[1]).toHaveTextContent("to see the error and test the connection.");
  });

  it("a 401 from a signed-in call rewrites to /login with the current page as next", async () => {
    at("/account");
    stubAuthFetch([
      ["/api/account/activity", () => jsonResponse(200, { items: [], total: 0 })],
      ["/api/account/sessions", () => jsonResponse(401, { detail: "session gone" })],
      ["/api/account/mcp-clients", () => jsonResponse(200, { items: [] })],
      ["/api/auth/state", () => jsonResponse(200, anAuthState())],
    ]);
    render(<Root />);
    await wait(() =>
      expect(window.location.pathname + window.location.search).toBe("/login?next=%2Faccount"),
    );
  });

  it("sign out ends the session and lands on /login", async () => {
    const user = userEvent.setup();
    let signedOut = false;
    stubAuthFetch([
      [
        "/api/auth/logout",
        () => {
          signedOut = true;
          return new Response(null, { status: 204 });
        },
      ],
      ["/api/auth/state", () => jsonResponse(200, anAuthState({ user: signedOut ? null : aMe() }))],
      ["/api/repos", () => jsonResponse(200, [])],
      ["/api/summary", () => jsonResponse(200, emptySummary())],
      ["/api/tests", () => jsonResponse(200, { items: [], total: 0, page: 1, page_size: 50 })],
      ["/api/reports/summary", () => jsonResponse(200, { pending: 0, failed: 0 })],
      ["/api/jobs/summary", () => jsonResponse(200, { pipelines: [] })],
      ["/api/jobs", () => jsonResponse(200, { items: [], total: 0, page: 1, page_size: 50 })],
    ]);
    render(<Root />);
    await wait(() => expect(screen.getByRole("button", { name: /ada/ })).toBeInTheDocument());
    await user.click(screen.getByRole("button", { name: /ada/ }));
    await user.click(screen.getByRole("menuitem", { name: "Log out" }));
    await wait(() => expect(screen.getByRole("heading", { name: "Sign in" })).toBeInTheDocument());
    expect(signedOut).toBe(true);
    await wait(() => expect(window.location.pathname).toBe("/login"));
    expect(screen.queryByText(/identity provider may still be open/)).toBeNull();
  });

  it("sign out of a federated User notes that the provider session may still be open", async () => {
    const user = userEvent.setup();
    let signedOut = false;
    const federated = aMe({ login_method: "federated" });
    stubAuthFetch([
      [
        "/api/auth/logout",
        () => {
          signedOut = true;
          return new Response(null, { status: 204 });
        },
      ],
      [
        "/api/auth/state",
        () => jsonResponse(200, anAuthState({ user: signedOut ? null : federated })),
      ],
      ["/api/repos", () => jsonResponse(200, [])],
      ["/api/summary", () => jsonResponse(200, emptySummary())],
      ["/api/tests", () => jsonResponse(200, { items: [], total: 0, page: 1, page_size: 50 })],
      ["/api/reports/summary", () => jsonResponse(200, { pending: 0, failed: 0 })],
      ["/api/jobs/summary", () => jsonResponse(200, { pipelines: [] })],
      ["/api/jobs", () => jsonResponse(200, { items: [], total: 0, page: 1, page_size: 50 })],
    ]);
    render(<Root />);
    await wait(() => expect(screen.getByRole("button", { name: /ada/ })).toBeInTheDocument());
    await user.click(screen.getByRole("button", { name: /ada/ }));
    await user.click(screen.getByRole("menuitem", { name: "Log out" }));
    await wait(() =>
      expect(screen.getByText(/identity provider may still be open/)).toBeInTheDocument(),
    );
  });
});
