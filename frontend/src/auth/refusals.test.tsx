// The paths a working server does not take: failed and refused calls, closed
// dialogs, and the smaller states of each sign-in and admin page.
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  fetchRepos,
  setAcknowledge,
  setQuarantine,
  setUnauthorizedHandler,
  witnessUnauthorized,
} from "../api";
import { aMe, anAuthState, jsonResponse, stubAuthFetch, unmatched } from "../test/authStub";
import { ActivitySection } from "./ActivitySection";
import { AuditPage } from "./admin/AuditPage";
import { ReposPage } from "./admin/ReposPage";
import { TokensPage } from "./admin/TokensPage";
import { UsersPage } from "./admin/UsersPage";
import { createdBy, deleteRepo, type AdminUser, type ApiToken } from "./adminApi";
import { login } from "./api";
import { AuthContext, useAuth, type AuthInfo } from "./AuthContext";
import { CaptchaField } from "./CaptchaField";
import { ChangePasswordForm } from "./ChangePasswordForm";
import { CopyButton } from "./CopyButton";
import { LoginPage } from "./LoginPage";
import Root from "./Root";
import { safeReturnTarget } from "./routes";
import { ScopeEditor } from "./ScopeEditor";
import { SessionsSection } from "./SessionsSection";
import { TotpSection } from "./TotpSection";
import { UserMenu } from "./UserMenu";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  setUnauthorizedHandler(null);
  window.history.replaceState(null, "", "/");
});

/** Every request fails before it reaches a server. */
const offline = () =>
  vi.stubGlobal(
    "fetch",
    vi.fn(() => Promise.reject(new Error("offline"))),
  );

const refused = (detail: string) => () => jsonResponse(403, { detail });

/** A server that lists the admin's `items` and refuses every change. */
function listThenRefuse(items: unknown[], detail = "Refused.") {
  vi.stubGlobal(
    "fetch",
    vi.fn((url: string, init?: RequestInit) => {
      if ((init?.method ?? "GET") !== "GET") {
        return Promise.resolve(jsonResponse(403, { detail }));
      }
      if (url === "/api/admin/group-mappings")
        return Promise.resolve(jsonResponse(200, { rules: [] }));
      return /^\/api\/admin\/(users|tokens)\?/.test(url)
        ? Promise.resolve(jsonResponse(200, { items, total: 120 }))
        : unmatched(url);
    }),
  );
}

const at = (path: string) => window.history.replaceState(null, "", path);

function info(overrides: Partial<AuthInfo> = {}): AuthInfo {
  return {
    me: aMe({ access_level: "admin" }),
    totpAvailable: true,
    captchaAvailable: true,
    provider: null,
    warnings: [],
    refresh: vi.fn(async () => {}),
    signOut: vi.fn(async () => {}),
    ...overrides,
  };
}

const within_ = (node: React.ReactNode, value = info()) =>
  render(<AuthContext.Provider value={value}>{node}</AuthContext.Provider>);

const dialog = () => screen.getByRole("dialog");

/** Clicks a button of the page, waiting for the page to show it. */
const press = async (user: UserEvent, name: string | RegExp) =>
  user.click((await screen.findAllByRole("button", { name }))[0]);

const inDialog = (user: UserEvent, name: string | RegExp) =>
  user.click(within(dialog()).getByRole("button", { name }));

async function cancel(user: UserEvent) {
  await inDialog(user, "Cancel");
  expect(screen.queryByRole("dialog")).toBeNull();
}

describe("requests", () => {
  it("report a lost session from every request style", async () => {
    stubAuthFetch([["/api/", () => jsonResponse(401, {})]]);
    const lost = vi.fn();
    setUnauthorizedHandler(lost);
    await expect(fetchRepos()).rejects.toThrow("401");
    await expect(setQuarantine(1, true)).rejects.toThrow("401");
    await expect(setAcknowledge("tests", 1, true)).rejects.toThrow("401");
    expect(lost).toHaveBeenCalledTimes(3);
  });

  it("read a login answer that leaves fields out", async () => {
    const reply = (response: Response) => stubAuthFetch([["/api/auth/login", () => response]]);
    reply(jsonResponse(200, { status: "totp_required" }));
    await expect(login("a", "b")).resolves.toEqual({ kind: "totp_required", ticket: "" });
    reply(jsonResponse(429, {}, { "Retry-After": "soon" }));
    await expect(login("a", "b")).resolves.toEqual({
      kind: "rate_limited",
      retryAfterSeconds: 0,
    });
    reply(jsonResponse(429, {}, { "Retry-After": "-1" }));
    await expect(login("a", "b")).resolves.toMatchObject({ retryAfterSeconds: 0 });
    reply(jsonResponse(500, {}));
    await expect(login("a", "b")).resolves.toMatchObject({ detail: "/api/auth/login -> 500" });
    stubAuthFetch([["/api/repos?", () => new Response(null, { status: 200 })]]);
    await expect(deleteRepo("acme/app")).resolves.toBeUndefined();
  });

  it("keep a return target on this site", () => {
    expect(safeReturnTarget("http://[")).toBe("/");
  });
});

describe("pieces", () => {
  it("refuse to read the User outside the shell", () => {
    const Probe = () => <>{useAuth().me.username}</>;
    vi.spyOn(console, "error").mockImplementation(() => {});
    expect(() => render(<Probe />)).toThrow("useAuth outside the shell");
    vi.restoreAllMocks();
  });

  it("ignore a captcha chunk that settles after the field is gone", async () => {
    for (const fails of [false, true]) {
      let settle = () => {};
      const loading = new Promise((resolve, reject) => {
        settle = () => (fails ? reject(new Error("chunk")) : resolve(null));
      });
      const onPayload = vi.fn();
      render(<CaptchaField onPayload={onPayload} loadWidget={() => loading}></CaptchaField>);
      cleanup();
      await act(async () => settle());
      expect(onPayload).toHaveBeenLastCalledWith(null);
    }
  });

  it("drop the Copied note after two seconds", async () => {
    vi.useFakeTimers();
    vi.stubGlobal("navigator", { clipboard: { writeText: () => Promise.resolve() } });
    render(<CopyButton text="secret" label="Copy it" />);
    await act(async () => void fireEvent.click(screen.getByRole("button")));
    expect(screen.getByRole("button")).toHaveTextContent("Copied");
    act(() => void vi.advanceTimersByTime(2000));
    expect(screen.getByRole("button")).toHaveTextContent("Copy");
  });

  it("add a Repo name to a Scope only once", async () => {
    const user = userEvent.setup();
    const onChange = vi.fn();
    render(
      <ScopeEditor
        scope={["acme/app"]}
        onChange={onChange}
        allRepos={false}
        onAllReposChange={() => {}}
      />,
    );
    await user.type(screen.getByLabelText("Repo name to add to the scope"), "acme/app{Enter}");
    expect(onChange).not.toHaveBeenCalled();
  });

  it("close the user menu on Escape and on each choice", async () => {
    const user = userEvent.setup();
    render(<UserMenu me={aMe({ access_level: "admin" })} onSignOut={() => {}} />);
    const open = () => press(user, "ada");
    await open();
    await user.keyboard("a{Escape}");
    expect(screen.queryByRole("menu")).toBeNull();
    for (const name of ["Account", "Users", "API tokens", "Audit log"]) {
      await open();
      await user.click(screen.getByRole("menuitem", { name }));
      expect(screen.queryByRole("menu")).toBeNull();
    }
  });
});

describe("sign-in and account", () => {
  it("says the server is out of reach at both sign-in steps", async () => {
    const user = userEvent.setup();
    stubAuthFetch([
      ["/api/auth/login/totp", () => Promise.reject(new Error("offline"))],
      ["/api/auth/login", () => jsonResponse(200, { status: "totp_required", ticket: "t" })],
    ]);
    render(<LoginPage captchaAvailable={false} onSignedIn={async () => {}} />);
    await user.type(screen.getByLabelText("Username"), "ada");
    await user.type(screen.getByLabelText("Password"), "password{Enter}");
    await user.type(await screen.findByLabelText("Authenticator code"), "123456{Enter}");
    expect(await screen.findByRole("alert")).toHaveTextContent("Could not reach");
  });

  it("asks to try again shortly when the server names no wait", async () => {
    const user = userEvent.setup();
    stubAuthFetch([["/api/auth/login", () => jsonResponse(429, {})]]);
    render(<LoginPage captchaAvailable={false} onSignedIn={async () => {}} />);
    await user.type(screen.getByLabelText("Username"), "ada");
    await user.type(screen.getByLabelText("Password"), "password{Enter}");
    expect(await screen.findByRole("alert")).toHaveTextContent("Try again shortly.");
  });

  it("shows why a password change failed and ignores an early submit", async () => {
    const user = userEvent.setup();
    offline();
    render(<ChangePasswordForm onSaved={async () => {}} />);
    const form = screen.getByRole("button", { name: "Change password" }).closest("form")!;
    fireEvent.submit(form);
    expect(fetch).not.toHaveBeenCalled();
    await user.type(screen.getByLabelText("Current password"), "Old-password-1!");
    await user.type(screen.getByLabelText("New password"), "New-password-2!");
    await user.type(screen.getByLabelText("Repeat new password"), "New-password-2!{Enter}");
    expect(await screen.findByRole("alert")).toHaveTextContent("offline");
  });

  it("shows why the activity and the sessions could not load", async () => {
    offline();
    render(<ActivitySection />);
    render(<SessionsSection />);
    await waitFor(() => expect(screen.getAllByText(/offline/)).toHaveLength(2));
  });

  it("names a session with no address and lets the choice be dropped", async () => {
    const user = userEvent.setup();
    const session = {
      id: 1,
      created_at: "2026-07-01T00:00:00Z",
      last_seen_at: "2026-07-01T00:00:00Z",
      ip: null,
      user_agent: null,
      current: true,
    };
    stubAuthFetch([["/api/account/sessions", () => jsonResponse(200, { items: [session] })]]);
    render(<SessionsSection />);
    await press(user, /End session/);
    expect(dialog()).toHaveTextContent("This is the session you are using");
    await cancel(user);
    expect(screen.getAllByText("—")).toHaveLength(2);
  });

  it("shows why 2FA could not be set up, confirmed or turned off", async () => {
    const user = userEvent.setup();
    const setup = { secret: "ABCD", otpauth_uri: "otpauth://totp/x", qr_svg: "<svg/>" };
    const password = async (button: string) => {
      await user.type(screen.getByLabelText("Current password"), "password");
      await press(user, button);
    };

    offline();
    within_(<TotpSection />);
    await password("Set up 2FA");
    expect(await screen.findByRole("alert")).toHaveTextContent("offline");
    cleanup();

    stubAuthFetch([["/api/account/totp/start", refused("Wrong password.")]]);
    within_(<TotpSection />);
    await password("Set up 2FA");
    expect(await screen.findByRole("alert")).toHaveTextContent("Wrong password.");
    cleanup();

    stubAuthFetch([
      ["/api/account/totp/start", () => jsonResponse(200, setup)],
      ["/api/account/totp/confirm", () => Promise.reject(new Error("offline"))],
    ]);
    within_(<TotpSection />);
    await password("Set up 2FA");
    await user.type(await screen.findByLabelText("Code from the app"), "000000{Enter}");
    expect(await screen.findByRole("alert")).toHaveTextContent("offline");
    await press(user, "Cancel");
    expect(screen.queryByLabelText("Code from the app")).toBeNull();
    cleanup();

    offline();
    within_(<TotpSection />, info({ me: aMe({ totp_enabled: true }) }));
    await password("Turn off 2FA");
    expect(await screen.findByRole("alert")).toHaveTextContent("offline");
  });
});

describe("the shell", () => {
  const admin = aMe({ access_level: "admin" });
  const signedIn = (state = anAuthState({ user: admin })) =>
    stubAuthFetch([
      ["/api/auth/state", () => jsonResponse(200, state)],
      ["/api/admin/", () => jsonResponse(200, { items: [], total: 0 })],
      ["/api/repos", () => jsonResponse(200, [])],
      ["/api/account/sessions", () => jsonResponse(200, { items: [] })],
      ["/api/account/activity", () => jsonResponse(200, { items: [], total: 0 })],
      ["/api/account/mcp-clients", () => jsonResponse(200, { items: [] })],
    ]);

  it("shows a failure that is not an Error", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(() => Promise.reject("unplugged")),
    );
    render(<Root />);
    expect(await screen.findByText(/unplugged/)).toBeInTheDocument();
  });

  it("mounts each admin page and signs out from its frame", async () => {
    const user = userEvent.setup();
    for (const [path, heading] of [
      ["/admin/tokens", "API tokens"],
      ["/admin/trackers", "Trackers"],
      ["/admin/repos", "All repos"],
      ["/admin/audit", "Audit log"],
    ]) {
      at(path);
      signedIn();
      render(<Root />);
      expect(await screen.findByRole("heading", { name: heading })).toBeInTheDocument();
      cleanup();
    }
    let out = false;
    const urls = stubAuthFetch([
      ["/api/auth/state", () => jsonResponse(200, anAuthState({ user: out ? null : admin }))],
      [
        "/api/auth/logout",
        () => {
          out = true;
          return jsonResponse(200, {});
        },
      ],
      ["/api/repos", () => jsonResponse(200, [])],
      ["/api/admin/repos", () => jsonResponse(200, { items: [], total: 0 })],
      ["/api/admin/trackers", () => jsonResponse(200, { items: [], total: 0 })],
    ]);
    at("/admin/repos");
    render(<Root />);
    await user.click(await screen.findByRole("button", { name: "ada" }));
    await user.click(screen.getByRole("menuitem", { name: "Log out" }));
    expect(await screen.findByRole("heading", { name: "Sign in" })).toBeInTheDocument();
    expect(urls).toContain("/api/auth/logout");
  });

  it("warns an admin about one User with an unreadable secret", async () => {
    at("/account");
    signedIn(
      anAuthState({
        user: admin,
        warnings: [{ code: "totp_key_unreadable", affected: 1 }],
      }),
    );
    render(<Root />);
    expect(await screen.findByText(/user has 2FA enabled/)).toBeInTheDocument();
    cleanup();
    signedIn(anAuthState({ user: admin, warnings: undefined }));
    render(<Root />);
    await screen.findByRole("button", { name: "ada" });
    expect(screen.queryByText(/2FA enabled whose secret/)).toBeNull();
  });

  it("goes where the sign-in was headed, and a 401 there changes nothing", async () => {
    const user = userEvent.setup();
    let session = false;
    stubAuthFetch([
      ["/api/auth/state", () => jsonResponse(200, anAuthState({ user: session ? admin : null }))],
      [
        "/api/auth/login",
        () => {
          session = true;
          return jsonResponse(200, { status: "ok", user: admin });
        },
      ],
      ["/api/admin/", () => jsonResponse(200, { items: [], total: 0 })],
    ]);
    at("/login?next=%2Fadmin%2Ftokens");
    render(<Root />);
    await screen.findByLabelText("Username");
    act(() => witnessUnauthorized());
    expect(window.location.pathname).toBe("/login");
    await user.type(screen.getByLabelText("Username"), "ada");
    await user.type(screen.getByLabelText("Password"), "password{Enter}");
    await waitFor(() => expect(window.location.pathname).toBe("/admin/tokens"));
  });
});

const aUser = (overrides: Partial<AdminUser> = {}): AdminUser => ({
  id: 2,
  username: "bob",
  access_level: "read",
  all_repos: true,
  repos: [],
  must_change_password: false,
  totp_enabled: false,
  second_factor_blocked: false,
  disabled_at: "2026-07-02T00:00:00Z",
  created_at: "2026-07-01T00:00:00Z",
  created_by_name: "",
  last_login_at: null,
  login_method: "local",
  last_provider_login_at: null,
  provider_groups: null,
  link_expires_at: null,
  ...overrides,
});

const aToken = (overrides: Partial<ApiToken> = {}): ApiToken => ({
  id: 7,
  name: "ci",
  access_level: "write",
  all_repos: false,
  repos: ["acme/app"],
  created_at: "2026-07-01T00:00:00Z",
  created_by: "ada",
  expires_at: null,
  revoked_at: null,
  status: "active",
  secrets: [
    {
      id: 1,
      hint: "abcd",
      created_at: "2026-07-01T00:00:00Z",
      valid_until: "2026-07-03T00:00:00Z",
      last_used_at: null,
    },
  ],
  ...overrides,
});

describe("admin pages", () => {
  it("show the server's reason for a list and a delete it refused", async () => {
    const user = userEvent.setup();
    stubAuthFetch([["/api/", refused("Not for you.")]]);
    within_(<TokensPage />);
    expect(await screen.findByText("Not for you.")).toBeInTheDocument();
    cleanup();
    listThenRefuse([aToken()]);
    within_(<TokensPage />);
    await press(user, "Revoke");
    offline();
    await inDialog(user, "Revoke token");
    expect(await within(dialog()).findByRole("alert")).toHaveTextContent("offline");
  });

  it("name a creator under either spelling, or none", () => {
    const user = (fields: object) => createdBy({ ...aUser(), ...fields } as AdminUser);
    expect(user({ created_by_name: undefined, created_by: "cli" })).toBe("cli");
    expect(user({ created_by_name: undefined })).toBe("");
    expect(user({ created_by_name: null, created_by: null })).toBe("");
    expect(user({ created_by_name: "", created_by: "cli" })).toBe("cli");
  });

  it("say why they could not load", async () => {
    for (const page of [<UsersPage />, <TokensPage />, <ReposPage />, <AuditPage />]) {
      offline();
      within_(page);
      expect(await screen.findByText(/offline/)).toBeInTheDocument();
      cleanup();
    }
  });

  it("enables a User, keeps the page in the URL and drops unwanted dialogs", async () => {
    const user = userEvent.setup();
    at("/admin/users?page=2");
    listThenRefuse([aUser()]);
    within_(<UsersPage />);
    await press(user, "Enable");
    await inDialog(user, "Enable");
    expect(await within(dialog()).findByRole("alert")).toHaveTextContent("Refused.");
    await cancel(user);
    for (const name of ["Create user", "Edit", "Set password"]) {
      await press(user, name);
      await cancel(user);
    }
    await press(user, /Next/);
    await waitFor(() => expect(window.location.search).toBe("?page=3"));
    await press(user, /Prev/);
    await press(user, /Prev/);
    await waitFor(() => expect(window.location.search).toBe(""));
  });

  it("shows why a User could not be saved, refused or not", async () => {
    const user = userEvent.setup();
    for (const [failure, shown] of [
      ["refused", "Refused."],
      ["offline", "offline"],
    ]) {
      listThenRefuse([aUser()]);
      within_(<UsersPage />);
      await screen.findByText("bob");
      if (failure === "offline") offline();
      await press(user, "Edit");
      await user.click(within(dialog()).getByRole("radio", { name: "write" }));
      await inDialog(user, "Save");
      expect(await within(dialog()).findByText(new RegExp(shown))).toBeInTheDocument();
      await cancel(user);
      await press(user, "Set password");
      await user.type(within(dialog()).getByLabelText(/password/i), "New-password-2!");
      await inDialog(user, "Set password");
      expect(await within(dialog()).findByText(new RegExp(shown))).toBeInTheDocument();
      cleanup();
    }
  });

  it("revokes a token, and drops each token dialog", async () => {
    const user = userEvent.setup();
    at("/admin/tokens?page=2");
    stubAuthFetch([
      ["/api/admin/tokens", () => jsonResponse(200, { items: [aToken()], total: 120 })],
    ]);
    within_(<TokensPage />);
    expect(await screen.findByText("never")).toBeInTheDocument();
    expect(screen.getByText(/valid until/)).toBeInTheDocument();
    for (const name of ["Create token", "Edit", "Rotate", "Revoke"]) {
      await press(user, name);
      await cancel(user);
    }
    await press(user, "Revoke");
    await inDialog(user, "Revoke token");
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    await press(user, /Prev/);
    await waitFor(() => expect(window.location.search).toBe(""));
  });

  it("sends each changed field of a token and shows a refusal", async () => {
    const user = userEvent.setup();
    listThenRefuse([aToken()]);
    within_(<TokensPage />);
    await press(user, "Edit");
    const form = within(dialog());
    await user.type(form.getByLabelText("Name"), "-2");
    await user.click(form.getByRole("radio", { name: "read" }));
    await user.type(form.getByLabelText("Repo name to add to the scope"), "acme/web{Enter}");
    await user.click(form.getByLabelText("All repos"));
    await user.click(form.getByRole("radio", { name: "On date" }));
    fireEvent.change(form.getByLabelText("Expiry date"), { target: { value: "2030-01-01" } });
    await inDialog(user, "Save");
    expect(await form.findByText("Refused.")).toBeInTheDocument();
    const sent = vi.mocked(fetch).mock.calls.at(-1)?.[1]?.body;
    expect(JSON.parse(String(sent))).toEqual({
      name: "ci-2",
      access_level: "read",
      all_repos: true,
      repos: [],
      expires_at: "2030-01-01T00:00:00Z",
    });
  });

  it("sends a new Scope alone, and a removed expiry", async () => {
    const user = userEvent.setup();
    listThenRefuse([aToken({ expires_at: "2030-01-01T00:00:00Z" })]);
    within_(<TokensPage />);
    await press(user, "Edit");
    const form = within(dialog());
    await user.type(form.getByLabelText("Repo name to add to the scope"), "acme/web{Enter}");
    await user.click(form.getByRole("radio", { name: "Never" }));
    await inDialog(user, "Save");
    await form.findByText("Refused.");
    const sent = vi.mocked(fetch).mock.calls.at(-1)?.[1]?.body;
    expect(JSON.parse(String(sent))).toEqual({
      repos: ["acme/app", "acme/web"],
      expires_at: null,
    });
  });

  it("shows why a token could not be created or rotated", async () => {
    const user = userEvent.setup();
    listThenRefuse([aToken()]);
    within_(<TokensPage />);
    await press(user, "Rotate");
    await inDialog(user, "Rotate");
    expect(await within(dialog()).findByText("Refused.")).toBeInTheDocument();
    offline();
    await inDialog(user, "Rotate");
    expect(await within(dialog()).findByText(/offline/)).toBeInTheDocument();
    await cancel(user);
    await press(user, "Create token");
    await user.type(within(dialog()).getByLabelText("Name"), "new");
    await user.click(within(dialog()).getByLabelText("All repos"));
    await inDialog(user, "Create token");
    expect(await within(dialog()).findByText(/offline/)).toBeInTheDocument();
  });

  it("says when there are no Repos, and drops a delete", async () => {
    const user = userEvent.setup();
    stubAuthFetch([
      ["/api/repos", () => jsonResponse(200, [])],
      ["/api/admin/repos", () => jsonResponse(200, { items: [], total: 0 })],
      ["/api/admin/trackers", () => jsonResponse(200, { items: [], total: 0 })],
    ]);
    within_(<ReposPage />);
    expect(await screen.findByText("No repos yet.")).toBeInTheDocument();
    cleanup();
    stubAuthFetch([
      ["/api/repos", () => jsonResponse(200, [{ name: "acme/app", projects: [] }])],
      ["/api/admin/repos", () => jsonResponse(200, { items: [], total: 0 })],
      ["/api/admin/trackers", () => jsonResponse(200, { items: [], total: 0 })],
    ]);
    within_(<ReposPage />);
    await press(user, "Delete repo");
    await cancel(user);
  });

  it("reads each audit filter from the URL and clears it again", async () => {
    stubAuthFetch([["/api/admin/audit", () => jsonResponse(200, { items: [], total: 0 })]]);
    at("/admin/audit?caller_kind=user&caller_id=3&outcome=ok&from=2026-07-01&to=2026-07-02&page=2");
    within_(<AuditPage />);
    fireEvent.submit(screen.getByLabelText("Caller id").closest("form")!);
    for (const label of ["Caller kind", "Outcome", "From", "To"]) {
      fireEvent.change(screen.getByLabelText(label), { target: { value: "" } });
    }
    await waitFor(() => expect(window.location.search).toBe("?caller_id=3"));
  });

  it("shows an empty reads tab, and a read across the Scope", async () => {
    const read = {
      day: "2026-07-21",
      caller_kind: "user",
      caller_id: 1,
      caller_name: "ada",
      client_name: null,
      secret_id: null,
      repo: null,
      action: "read.repos",
      count: 1,
    };
    for (const items of [[], [read]]) {
      at("/admin/audit?tab=reads");
      stubAuthFetch([["/api/admin/audit/reads", () => jsonResponse(200, { items, total: 1 })]]);
      within_(<AuditPage />);
      expect(
        await screen.findByText(items.length === 0 ? "No reads for these filters." : "read.repos"),
      ).toBeInTheDocument();
      cleanup();
    }
  });

  it("ignores an audit answer the filters have moved past", async () => {
    for (const [tab, settle] of [
      ["events", "answer"],
      ["reads", "answer"],
      ["events", "fail"],
    ]) {
      at(`/admin/audit?tab=${tab}`);
      const pending: Array<(late: boolean) => void> = [];
      vi.stubGlobal(
        "fetch",
        vi.fn(
          () =>
            new Promise<Response>((resolve, reject) => {
              pending.push((late) =>
                late && settle === "fail"
                  ? reject(new Error("late failure"))
                  : resolve(jsonResponse(200, { items: [], total: 0 })),
              );
            }),
        ),
      );
      within_(<AuditPage />);
      fireEvent.change(screen.getByLabelText("Caller id"), { target: { value: "9" } });
      await waitFor(() => expect(pending).toHaveLength(2));
      await act(async () => pending[1](false));
      await act(async () => pending[0](true));
      expect(screen.queryByText(/late failure/)).toBeNull();
      cleanup();
    }
  });
});
