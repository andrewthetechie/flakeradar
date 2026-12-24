// /admin/users: the table, create, edit, the confirms, the typed delete, the
// last-admin refusal, and the password reset.
import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { UsersPage } from "./UsersPage";
import { AuthContext, type AuthInfo } from "../AuthContext";
import { jsonResponse, stubAuthFetch, aMe } from "../../test/authStub";
import { formatExpiry, formatWhen } from "../../format";
import type { AdminUser } from "../adminApi";

afterEach(() => vi.unstubAllGlobals());

function aUser(overrides: Partial<AdminUser> = {}): AdminUser {
  return {
    id: 2,
    username: "bob",
    access_level: "read",
    all_repos: false,
    repos: ["acme/web"],
    must_change_password: false,
    totp_enabled: false,
    second_factor_blocked: false,
    disabled_at: null,
    created_at: "2026-07-01T00:00:00Z",
    created_by_name: "ada",
    last_login_at: "2026-07-20T08:00:00Z",
    login_method: "local",
    last_provider_login_at: null,
    provider_groups: null,
    link_expires_at: null,
    ...overrides,
  };
}

function renderPage(me = aMe({ access_level: "admin" }), provider: AuthInfo["provider"] = null) {
  const info: AuthInfo = {
    me,
    totpAvailable: true,
    captchaAvailable: true,
    provider,
    warnings: [],
    refresh: vi.fn(async () => {}),
    signOut: vi.fn(async () => {}),
  };
  return render(
    <AuthContext.Provider value={info}>
      <UsersPage />
    </AuthContext.Provider>,
  );
}

const rowOf = (username: string) =>
  screen.getAllByRole("row").filter((row) => row.textContent?.includes(username));

/** Stub the Users page's two reads; rules default to none. */
const stubUsersFetch = (
  routes: Array<[string, () => Response | Promise<Response>]>,
  rules: import("../adminApi").GroupMappingRule[] = [],
) => stubAuthFetch([["/api/admin/group-mappings", () => jsonResponse(200, { rules })], ...routes]);

describe("UsersPage", () => {
  it("lists users with access, scope, status and last login", async () => {
    stubUsersFetch([
      [
        "/api/admin/users",
        () =>
          jsonResponse(200, {
            items: [
              aUser(),
              aUser({
                id: 3,
                username: "carol",
                access_level: "admin",
                all_repos: true,
                repos: [],
                disabled_at: "2026-07-19T00:00:00Z",
                last_login_at: null,
              }),
            ],
            total: 2,
          }),
      ],
    ]);
    renderPage();
    const bob = await screen.findByText("bob");
    expect(bob).toBeInTheDocument();
    const bobRow = rowOf("bob")[0];
    expect(within(bobRow!).getByText("read")).toBeInTheDocument();
    expect(within(bobRow!).getByText("acme/web")).toBeInTheDocument();
    expect(within(bobRow!).getByText(formatWhen("2026-07-20T08:00:00Z"))).toBeInTheDocument();
    const carolRow = rowOf("carol")[0];
    expect(within(carolRow!).getByText("disabled")).toBeInTheDocument();
    expect(within(carolRow!).getAllByText("never")).toHaveLength(2);
    expect(within(carolRow!).getByText("All repos")).toBeInTheDocument();
  });

  it("shows login method, last provider login and groups, and hides 2FA reset for federated Users", async () => {
    stubUsersFetch([
      [
        "/api/admin/users",
        () =>
          jsonResponse(200, {
            items: [
              aUser({
                id: 4,
                username: "carol",
                login_method: "federated",
                last_login_at: null,
                last_provider_login_at: "2026-07-20T08:00:00Z",
                provider_groups: ["team-a", "team-b"],
                totp_enabled: true,
              }),
              aUser({ id: 5, username: "dave", login_method: "federated", provider_groups: null }),
              aUser({ id: 6, username: "erin", login_method: "federated", provider_groups: [] }),
            ],
            total: 3,
          }),
      ],
    ]);
    renderPage();
    expect(await screen.findByText("carol")).toBeInTheDocument();
    for (const header of ["Login method", "Last provider login", "Groups"]) {
      expect(screen.getByRole("columnheader", { name: header })).toBeInTheDocument();
    }
    const carol = rowOf("carol")[0]!;
    expect(within(carol).getByText("federated")).toBeInTheDocument();
    expect(within(carol).getByText(formatWhen("2026-07-20T08:00:00Z"))).toBeInTheDocument();
    expect(within(carol).getByText("team-a, team-b")).toBeInTheDocument();
    expect(within(carol).queryByRole("button", { name: "Reset 2FA" })).toBeNull();
    const dave = rowOf("dave")[0]!;
    expect(within(dave).getByText("unknown")).toBeInTheDocument();
    const erin = rowOf("erin")[0]!;
    expect(within(erin).getByText("none")).toBeInTheDocument();
  });

  it("creates a federated User without a password", async () => {
    const user = userEvent.setup();
    const posts: unknown[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string, init?: RequestInit) => {
        if (url === "/api/admin/group-mappings")
          return Promise.resolve(jsonResponse(200, { rules: [] }));
        if (url === "/api/admin/users" && init?.method === "POST") {
          posts.push(JSON.parse(String(init.body)));
          return Promise.resolve(jsonResponse(200, aUser()));
        }
        return Promise.resolve(jsonResponse(200, { items: [], total: 0 }));
      }),
    );
    renderPage(aMe({ access_level: "admin" }), { button_label: "Sign in with Keycloak" });
    await user.click(await screen.findByRole("button", { name: "Create user" }));
    const dialog = screen.getByRole("dialog", { name: "Create user" });
    await user.click(within(dialog).getByRole("radio", { name: "Federated User" }));
    expect(within(dialog).queryByLabelText("Initial password")).toBeNull();
    await user.click(within(dialog).getByRole("radio", { name: "Local User" }));
    expect(within(dialog).getByLabelText(/Initial password/)).toBeInTheDocument();
    await user.click(within(dialog).getByRole("radio", { name: "Federated User" }));
    await user.type(within(dialog).getByLabelText("Username"), "dave");
    await user.click(within(dialog).getByLabelText(/All repos/));
    await user.click(within(dialog).getByRole("button", { name: "Save" }));
    await vi.waitFor(() => expect(posts[0]).toBeDefined());
    expect(posts[0]).toEqual({
      username: "dave",
      access_level: "read",
      all_repos: true,
      repos: [],
    });
    expect("password" in (posts[0] as object)).toBe(false);
  });

  it("sends, replaces and cancels a link with the URL shown once and focus back on the row", async () => {
    const user = userEvent.setup();
    let linked = false;
    let links = 0;
    const calls: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string, init?: RequestInit) => {
        if (url === "/api/admin/group-mappings")
          return Promise.resolve(jsonResponse(200, { rules: [] }));
        calls.push(`${init?.method ?? "GET"} ${url}`);
        if (url === "/api/admin/users/2/link" && init?.method === "POST") {
          links++;
          linked = true;
          return Promise.resolve(
            jsonResponse(200, {
              url: `http://localhost:8000/login#link=secret-${links}`,
              expires_at: "2026-07-29T12:00:00Z",
            }),
          );
        }
        if (url === "/api/admin/users/2/link" && init?.method === "DELETE") {
          linked = false;
          return Promise.resolve(new Response(null, { status: 204 }));
        }
        return Promise.resolve(
          jsonResponse(200, {
            items: [
              aUser({
                id: 2,
                username: "carol",
                login_method: "federated",
                link_expires_at: linked ? "2026-07-29T12:00:00Z" : null,
              }),
            ],
            total: 1,
          }),
        );
      }),
    );
    renderPage(aMe({ access_level: "admin" }), { button_label: "Sign in with Keycloak" });
    await screen.findByText("carol");
    await user.click(screen.getByRole("button", { name: "Send link" }));
    const confirm = await screen.findByRole("dialog", { name: "Send link for carol" });
    expect(confirm).toHaveTextContent("replaces the provider identity of carol");
    expect(confirm).toHaveTextContent(
      "Whoever completes the provider login with it signs in as carol. Send it only to that person.",
    );
    expect(confirm).toHaveTextContent(
      "When rules exist, the Group mapping then sets their Access level and Scope.",
    );
    expect(calls).not.toContain("POST /api/admin/users/2/link");
    await user.click(within(confirm).getByRole("button", { name: "Create link" }));
    const dialog = await screen.findByRole("dialog", { name: "Single-use link for carol" });
    expect(dialog).toHaveTextContent(
      "Whoever completes the provider login with it signs in as carol. Send it only to that person.",
    );
    expect(dialog).toHaveTextContent("http://localhost:8000/login#link=secret-1");
    expect(dialog).toHaveTextContent(`expires ${formatExpiry("2026-07-29T12:00:00Z")}`);
    expect(dialog).toHaveTextContent("replaces the provider identity of carol");
    expect(dialog).toHaveTextContent(
      "When rules exist, the Group mapping then sets their Access level and Scope.",
    );
    expect(within(dialog).getByRole("button", { name: "Copy link" })).toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: "Done" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(screen.queryByText("http://localhost:8000/login#link=secret-1")).toBeNull();
    const replace = screen.getByRole("button", { name: "Replace link" });
    expect(replace).toHaveFocus();

    await user.click(replace);
    const replaceConfirm = await screen.findByRole("dialog", { name: "Replace link for carol" });
    await user.click(within(replaceConfirm).getByRole("button", { name: "Create link" }));
    const second = await screen.findByRole("dialog", { name: "Single-use link for carol" });
    expect(second).toHaveTextContent("http://localhost:8000/login#link=secret-2");
    expect(second).toHaveTextContent("This link replaces the previous link.");
    await user.click(within(second).getByRole("button", { name: "Done" }));

    await user.click(screen.getByRole("button", { name: "Cancel link" }));
    await vi.waitFor(() => expect(calls).toContain("DELETE /api/admin/users/2/link"));
    expect(await screen.findByRole("button", { name: "Send link" })).toBeInTheDocument();
  });

  it("says an admin action cancelled the unused sign-in link", async () => {
    const user = userEvent.setup();
    let disabled = false;
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string, init?: RequestInit) => {
        if (url === "/api/admin/users/2/disable" && init?.method === "POST") {
          disabled = true;
          return Promise.resolve(jsonResponse(200, aUser({ disabled_at: "2026-07-21T12:00:00Z" })));
        }
        return Promise.resolve(
          jsonResponse(200, {
            items: [
              aUser({
                link_expires_at: disabled ? null : "2026-07-29T12:00:00Z",
                disabled_at: disabled ? "2026-07-21T12:00:00Z" : null,
              }),
            ],
            total: 1,
          }),
        );
      }),
    );
    renderPage(aMe({ access_level: "admin" }), { button_label: "Sign in with Keycloak" });
    await screen.findByText("bob");
    await user.click(screen.getByRole("button", { name: "Disable" }));
    const dialog = await screen.findByRole("dialog", { name: "Disable bob" });
    await user.click(within(dialog).getByRole("button", { name: "Disable" }));
    await vi.waitFor(() =>
      expect(screen.getByRole("status")).toHaveTextContent(
        "The unused sign-in link for bob was cancelled.",
      ),
    );
  });

  it("announces a refused link and a refused cancel", async () => {
    const user = userEvent.setup();
    let linkAttempt = 0;
    let cancelAttempt = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string, init?: RequestInit) => {
        if (url === "/api/admin/group-mappings")
          return Promise.resolve(jsonResponse(200, { rules: [] }));
        if (url === "/api/admin/users/2/link" && init?.method === "POST") {
          linkAttempt++;
          return Promise.resolve(jsonResponse(409, { detail: "Provider login is not configured" }));
        }
        if (url === "/api/admin/users/2/link" && init?.method === "DELETE") {
          cancelAttempt++;
          return Promise.resolve(jsonResponse(404, { detail: "This User has no active link" }));
        }
        return Promise.resolve(
          jsonResponse(200, {
            items: [
              aUser({
                username: "carol",
                login_method: "federated",
                link_expires_at: "2026-07-29T12:00:00Z",
              }),
            ],
            total: 1,
          }),
        );
      }),
    );
    renderPage(aMe({ access_level: "admin" }), { button_label: "Sign in with Keycloak" });
    await screen.findByText("carol");
    await user.click(screen.getByRole("button", { name: "Replace link" }));
    const confirm = await screen.findByRole("dialog", { name: "Replace link for carol" });
    await user.click(within(confirm).getByRole("button", { name: "Create link" }));
    await vi.waitFor(() =>
      expect(screen.getByRole("alert")).toHaveTextContent("Provider login is not configured"),
    );
    await user.click(within(confirm).getByRole("button", { name: "Cancel" }));
    await user.click(screen.getByRole("button", { name: "Cancel link" }));
    await vi.waitFor(() =>
      expect(screen.getByRole("alert")).toHaveTextContent("This User has no active link"),
    );
    expect(linkAttempt).toBe(1);
    expect(cancelAttempt).toBe(1);
  });

  it("warns before creating a link for a Local User that it converts the User and ends sessions", async () => {
    const user = userEvent.setup();
    let linkPosts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string, init?: RequestInit) => {
        if (url === "/api/admin/group-mappings")
          return Promise.resolve(jsonResponse(200, { rules: [] }));
        if (url === "/api/admin/users/2/link" && init?.method === "POST") {
          linkPosts++;
          return Promise.resolve(
            jsonResponse(200, {
              url: "http://localhost:8000/login#link=local-1",
              expires_at: "2026-07-29T12:00:00Z",
            }),
          );
        }
        return Promise.resolve(
          jsonResponse(200, { items: [aUser({ id: 2, username: "bob" })], total: 1 }),
        );
      }),
    );
    renderPage(aMe({ access_level: "admin" }), { button_label: "Sign in with Keycloak" });
    await screen.findByText("bob");
    await user.click(screen.getByRole("button", { name: "Send link" }));
    const dialog = await screen.findByRole("dialog", { name: "Send link for bob" });
    expect(dialog).toHaveTextContent(
      "Whoever completes the provider login with it signs in as bob. Send it only to that person.",
    );
    expect(dialog).toHaveTextContent("converts bob to a Federated User");
    expect(dialog).toHaveTextContent("password, 2FA and recovery codes are removed");
    expect(dialog).toHaveTextContent("sessions and MCP connections end");
    expect(dialog).toHaveTextContent(
      "When rules exist, the Group mapping then sets their Access level and Scope.",
    );
    expect(linkPosts).toBe(0);
    await user.click(within(dialog).getByRole("button", { name: "Create link" }));
    const linkDialog = await screen.findByRole("dialog", { name: "Single-use link for bob" });
    expect(linkDialog).toHaveTextContent(
      "Whoever completes the provider login with it signs in as bob. Send it only to that person.",
    );
    expect(linkDialog).toHaveTextContent("http://localhost:8000/login#link=local-1");
    expect(linkDialog).toHaveTextContent(
      "When rules exist, the Group mapping then sets their Access level and Scope.",
    );
    expect(linkPosts).toBe(1);
  });

  it("warns when the list shows the target is the last active local admin", async () => {
    const user = userEvent.setup();
    stubUsersFetch([
      [
        "/api/admin/users",
        () =>
          jsonResponse(200, {
            items: [
              aUser({
                id: 3,
                username: "root",
                access_level: "admin",
                all_repos: true,
                repos: [],
              }),
              aUser({
                id: 4,
                username: "fed-admin",
                access_level: "admin",
                all_repos: true,
                repos: [],
                login_method: "federated",
              }),
            ],
            total: 2,
          }),
      ],
    ]);
    renderPage(aMe({ access_level: "admin" }), { button_label: "Sign in with Keycloak" });
    await screen.findByText("root");
    const rootRow = screen
      .getAllByRole("row")
      .filter((row) => row.textContent?.includes("root"))[0]!;
    await user.click(within(rootRow).getByRole("button", { name: "Send link" }));
    const dialog = await screen.findByRole("dialog", { name: "Send link for root" });
    expect(dialog).toHaveTextContent("root is the last active local admin");
    expect(dialog).toHaveTextContent("The server refuses this link when it is used");
  });

  it("uses a conditional last active local admin warning when the page is not complete", async () => {
    const user = userEvent.setup();
    stubUsersFetch([
      [
        "/api/admin/users",
        () =>
          jsonResponse(200, {
            items: [
              aUser({
                id: 3,
                username: "root",
                access_level: "admin",
                all_repos: true,
                repos: [],
              }),
            ],
            total: 30,
          }),
      ],
    ]);
    renderPage(aMe({ access_level: "admin" }), { button_label: "Sign in with Keycloak" });
    await screen.findByText("root");
    const rootRow = screen
      .getAllByRole("row")
      .filter((row) => row.textContent?.includes("root"))[0]!;
    await user.click(within(rootRow).getByRole("button", { name: "Send link" }));
    const dialog = await screen.findByRole("dialog", { name: "Send link for root" });
    expect(dialog).toHaveTextContent(
      "If root is the last active local admin, the server refuses the link when it is used.",
    );
    expect(dialog).not.toHaveTextContent("Make another local admin first.");
    expect(dialog).not.toHaveTextContent("root is the last active local admin. The server refuses");
  });

  it("never prints Invalid Date when a CLI-made User has no creator name or date", async () => {
    const cliAdmin = {
      ...aUser({ id: 7, username: "first-admin" }),
      created_by_name: null,
      created_by: null,
      created_at: null,
    } as unknown as AdminUser;
    stubUsersFetch([
      ["/api/admin/users", () => jsonResponse(200, { items: [cliAdmin], total: 1 })],
    ]);
    renderPage();
    const row = (await screen.findByText("first-admin")).closest("tr")!;
    expect(row).toHaveTextContent("by —, —");
    expect(row).not.toHaveTextContent("Invalid Date");
  });

  it("warns that a password makes a federated User local", async () => {
    const user = userEvent.setup();
    stubUsersFetch([
      [
        "/api/admin/users",
        () =>
          jsonResponse(200, {
            items: [
              aUser({
                id: 2,
                username: "carol",
                login_method: "federated",
                totp_enabled: true,
              }),
            ],
            total: 1,
          }),
      ],
    ]);
    renderPage();
    await screen.findByText("carol");
    expect(screen.queryByRole("button", { name: "Reset 2FA" })).toBeNull();
    await user.click(screen.getByRole("button", { name: "Set password" }));
    const dialog = screen.getByRole("dialog", { name: "Set a new password for carol" });
    expect(dialog).toHaveTextContent("turns carol into a Local User");
  });

  it("starts a new user as read with no Repo and keeps Save disabled until a Scope is chosen", async () => {
    const user = userEvent.setup();
    stubUsersFetch([["/api/admin/users", () => jsonResponse(200, { items: [], total: 0 })]]);
    renderPage();
    await user.click(await screen.findByRole("button", { name: "Create user" }));
    const dialog = screen.getByRole("dialog", { name: "Create user" });
    expect(within(dialog).getByRole("radio", { name: "read" })).toBeChecked();
    expect(within(dialog).getByRole("radio", { name: "write" })).not.toBeChecked();
    const allRepos = within(dialog).getByLabelText(/All repos/);
    expect(allRepos).not.toBeChecked();
    const save = within(dialog).getByRole("button", { name: "Save" });
    await user.type(within(dialog).getByLabelText("Username"), "dave");
    await user.type(within(dialog).getByLabelText(/Initial password/), "set-by-admin-1!");
    expect(save).toBeDisabled();
    expect(within(dialog).getByText(/Choose all repos or add at least one repo/)).toBeVisible();
    await user.click(allRepos);
    expect(save).toBeEnabled();
    await user.click(allRepos);
    expect(save).toBeDisabled();
    await user.type(
      within(dialog).getByLabelText("Repo name to add to the scope"),
      "acme/web{Enter}",
    );
    expect(save).toBeEnabled();
  });

  it("creates a user with the access level and scope the dialog collects", async () => {
    const user = userEvent.setup();
    const posts: unknown[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string, init?: RequestInit) => {
        if (url === "/api/admin/group-mappings")
          return Promise.resolve(jsonResponse(200, { rules: [] }));
        if (url === "/api/admin/users" && init?.method === "POST") {
          posts.push(JSON.parse(String(init.body)));
          return Promise.resolve(jsonResponse(200, aUser()));
        }
        return Promise.resolve(jsonResponse(200, { items: [], total: 0 }));
      }),
    );
    renderPage();
    await user.click(await screen.findByRole("button", { name: "Create user" }));
    const dialog = screen.getByRole("dialog", { name: "Create user" });
    await user.type(within(dialog).getByLabelText("Username"), "dave");
    await user.type(within(dialog).getByLabelText(/Initial password/), "set-by-admin-1!");
    await user.click(within(dialog).getByRole("radio", { name: "write" }));
    await user.type(
      within(dialog).getByLabelText("Repo name to add to the scope"),
      "acme/web{Enter}",
    );
    await user.click(within(dialog).getByRole("button", { name: "Save" }));
    await vi.waitFor(() => expect(posts[0]).toBeDefined());
    expect(posts[0]).toEqual({
      username: "dave",
      password: "set-by-admin-1!",
      access_level: "write",
      all_repos: false,
      repos: ["acme/web"],
    });
  });

  it("an admin user hides the scope editor and always sends all_repos", async () => {
    const user = userEvent.setup();
    let created: unknown = null;
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string, init?: RequestInit) => {
        if (url === "/api/admin/group-mappings")
          return Promise.resolve(jsonResponse(200, { rules: [] }));
        if (url === "/api/admin/users" && init?.method === "POST") {
          created = JSON.parse(String(init.body));
          return Promise.resolve(jsonResponse(200, aUser()));
        }
        return Promise.resolve(jsonResponse(200, { items: [], total: 0 }));
      }),
    );
    renderPage();
    await user.click(await screen.findByRole("button", { name: "Create user" }));
    const dialog = screen.getByRole("dialog", { name: "Create user" });
    await user.type(within(dialog).getByLabelText("Username"), "root");
    await user.type(within(dialog).getByLabelText(/Initial password/), "set-by-admin-1!");
    await user.click(within(dialog).getByRole("radio", { name: "admin" }));
    expect(within(dialog).queryByText("Scope")).toBeNull();
    expect(within(dialog).getByText("An admin always has all repos.")).toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: "Save" }));
    await vi.waitFor(() => expect(created).not.toBeNull());
    expect(created).toMatchObject({ access_level: "admin", all_repos: true, repos: [] });
  });

  it("edits the access level and scope of an existing user", async () => {
    const user = userEvent.setup();
    let patched: unknown = null;
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string, init?: RequestInit) => {
        if (url === "/api/admin/group-mappings")
          return Promise.resolve(jsonResponse(200, { rules: [] }));
        if (url === "/api/admin/users/2" && init?.method === "PATCH") {
          patched = JSON.parse(String(init.body));
          return Promise.resolve(jsonResponse(200, aUser()));
        }
        return Promise.resolve(jsonResponse(200, { items: [aUser()], total: 1 }));
      }),
    );
    renderPage();
    const row = await screen.findByText("bob");
    expect(row).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Edit" }));
    const dialog = screen.getByRole("dialog", { name: "Edit bob" });
    await user.click(within(dialog).getByRole("radio", { name: "write" }));
    await user.type(
      within(dialog).getByLabelText("Repo name to add to the scope"),
      "acme/api{Enter}",
    );
    await user.click(within(dialog).getByRole("button", { name: "Save" }));
    await vi.waitFor(() => expect(patched).not.toBeNull());
    expect(patched).toEqual({
      access_level: "write",
      all_repos: false,
      repos: ["acme/web", "acme/api"],
    });
  });

  it("a scope-only edit cancels the link, and an unchanged edit says nothing", async () => {
    const user = userEvent.setup();
    let saveCount = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string, init?: RequestInit) => {
        if (url === "/api/admin/users/2" && init?.method === "PATCH") {
          saveCount += 1;
          return Promise.resolve(
            jsonResponse(200, aUser({ link_expires_at: "2026-07-29T12:00:00Z" })),
          );
        }
        return Promise.resolve(
          jsonResponse(200, {
            items: [aUser({ link_expires_at: "2026-07-29T12:00:00Z" })],
            total: 1,
          }),
        );
      }),
    );
    renderPage();
    await screen.findByText("bob");
    await user.click(screen.getByRole("button", { name: "Edit" }));
    const unchanged = screen.getByRole("dialog", { name: "Edit bob" });
    await user.click(within(unchanged).getByRole("button", { name: "Save" }));
    await vi.waitFor(() => expect(saveCount).toBe(1));
    expect(screen.queryByRole("status")).toBeNull();

    await user.click(screen.getByRole("button", { name: "Edit" }));
    const dialog = screen.getByRole("dialog", { name: "Edit bob" });
    await user.type(
      within(dialog).getByLabelText("Repo name to add to the scope"),
      "ACME/API{Enter}",
    );
    await user.click(within(dialog).getByRole("button", { name: "Save" }));
    await vi.waitFor(() =>
      expect(screen.getByRole("status")).toHaveTextContent(
        "The unused sign-in link for bob was cancelled.",
      ),
    );
    expect(saveCount).toBe(2);
  });

  it("disable and enable go through their confirms", async () => {
    const user = userEvent.setup();
    const posts: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string, init?: RequestInit) => {
        if (url === "/api/admin/group-mappings")
          return Promise.resolve(jsonResponse(200, { rules: [] }));
        if (init?.method === "POST") posts.push(url);
        return Promise.resolve(jsonResponse(200, { items: [aUser()], total: 1 }));
      }),
    );
    renderPage();
    await screen.findByText("bob");
    await user.click(screen.getByRole("button", { name: "Disable" }));
    const dialog = screen.getByRole("dialog", { name: "Disable bob" });
    expect(dialog).toHaveTextContent("sessions end");
    await user.click(within(dialog).getByRole("button", { name: "Disable" }));
    await vi.waitFor(() => expect(posts).toContain("/api/admin/users/2/disable"));
  });

  it("delete needs the username typed, and announces a refusal", async () => {
    const user = userEvent.setup();
    const deletes: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string, init?: RequestInit) => {
        if (url === "/api/admin/group-mappings")
          return Promise.resolve(jsonResponse(200, { rules: [] }));
        if (init?.method === "DELETE") {
          deletes.push(url);
          return Promise.resolve(
            jsonResponse(409, { detail: "cannot delete the last active admin" }),
          );
        }
        return Promise.resolve(jsonResponse(200, { items: [aUser()], total: 1 }));
      }),
    );
    renderPage();
    await screen.findByText("bob");
    await user.click(screen.getByRole("button", { name: "Delete" }));
    const dialog = screen.getByRole("dialog", { name: "Delete bob" });
    const confirm = within(dialog).getByRole("button", { name: "Delete user" });
    expect(confirm).toBeDisabled();
    await user.type(within(dialog).getByLabelText("Type bob to confirm"), "bob");
    await user.click(confirm);
    await vi.waitFor(() =>
      expect(within(dialog).getByRole("alert")).toHaveTextContent(
        "cannot delete the last active admin",
      ),
    );
    expect(deletes).toEqual(["/api/admin/users/2"]);
    expect(dialog).toBeInTheDocument(); // still open on the refusal
  });

  it("sets a new password for a user and says the link was cancelled", async () => {
    const user = userEvent.setup();
    let sent: unknown = null;
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string, init?: RequestInit) => {
        if (url === "/api/admin/group-mappings")
          return Promise.resolve(jsonResponse(200, { rules: [] }));
        if (url === "/api/admin/users/2/password" && init?.method === "POST") {
          sent = JSON.parse(String(init.body));
          return Promise.resolve(new Response(null, { status: 204 }));
        }
        return Promise.resolve(
          jsonResponse(200, {
            items: [aUser({ link_expires_at: "2026-07-29T12:00:00Z" })],
            total: 1,
          }),
        );
      }),
    );
    renderPage();
    await screen.findByText("bob");
    await user.click(screen.getByRole("button", { name: "Set password" }));
    const dialog = screen.getByRole("dialog", { name: "Set a new password for bob" });
    await user.type(within(dialog).getByLabelText(/New password/), "new-admin-set-1!");
    await user.click(within(dialog).getByRole("button", { name: "Set password" }));
    await vi.waitFor(() => expect(sent).toEqual({ new_password: "new-admin-set-1!" }));
    await vi.waitFor(() =>
      expect(screen.getByRole("status")).toHaveTextContent(
        "The unused sign-in link for bob was cancelled.",
      ),
    );
    expect(screen.queryByRole("dialog", { name: "Set a new password for bob" })).toBeNull();
  });

  it("resets a user's 2FA when they have it on", async () => {
    const user = userEvent.setup();
    const posts: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string, init?: RequestInit) => {
        if (url === "/api/admin/group-mappings")
          return Promise.resolve(jsonResponse(200, { rules: [] }));
        if (init?.method === "POST") posts.push(url);
        return Promise.resolve(
          jsonResponse(200, { items: [aUser({ totp_enabled: true })], total: 1 }),
        );
      }),
    );
    renderPage();
    await screen.findByText("bob");
    await user.click(screen.getByRole("button", { name: "Reset 2FA" }));
    const dialog = screen.getByRole("dialog", { name: "Reset 2FA for bob" });
    await user.click(within(dialog).getByRole("button", { name: "Reset 2FA" }));
    await vi.waitFor(() => expect(posts).toContain("/api/admin/users/2/totp/reset"));
  });

  it("says a user's codes are blocked and offers the 2FA reset", async () => {
    stubUsersFetch([
      [
        "/api/admin/users",
        () =>
          jsonResponse(200, {
            items: [aUser({ totp_enabled: true, second_factor_blocked: true })],
            total: 1,
          }),
      ],
    ]);
    renderPage();
    await screen.findByText("bob");
    expect(screen.getByText(/codes blocked/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Reset 2FA" })).toBeInTheDocument();
  });

  it("an admin user is editable and can be demoted", async () => {
    const user = userEvent.setup();
    let patched: unknown = null;
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string, init?: RequestInit) => {
        if (url === "/api/admin/group-mappings")
          return Promise.resolve(jsonResponse(200, { rules: [] }));
        if (url === "/api/admin/users/3" && init?.method === "PATCH") {
          patched = JSON.parse(String(init.body));
          return Promise.resolve(jsonResponse(200, aUser()));
        }
        return Promise.resolve(
          jsonResponse(200, {
            items: [
              aUser({ id: 3, username: "root", access_level: "admin", all_repos: true, repos: [] }),
            ],
            total: 1,
          }),
        );
      }),
    );
    renderPage();
    const row = await screen.findByText("root");
    expect(row).toBeInTheDocument();
    // The admin row has an Edit button (how the last-admin lockout is recovered).
    await user.click(screen.getByRole("button", { name: "Edit" }));
    const dialog = screen.getByRole("dialog", { name: "Edit root" });
    expect(within(dialog).getByText("An admin always has all repos.")).toBeInTheDocument();
    expect(within(dialog).queryByLabelText(/All repos/)).toBeNull();
    await user.click(within(dialog).getByRole("radio", { name: "write" }));
    // Switching an admin to another level clears All repos, so a Scope has to
    // be chosen before Save is enabled.
    const allRepos = within(dialog).getByLabelText(/All repos/);
    expect(allRepos).not.toBeChecked();
    const save = within(dialog).getByRole("button", { name: "Save" });
    expect(save).toBeDisabled();
    expect(within(dialog).getByText(/Choose all repos or add at least one repo/)).toBeVisible();
    await user.type(
      within(dialog).getByLabelText("Repo name to add to the scope"),
      "acme/web{Enter}",
    );
    expect(save).toBeEnabled();
    await user.click(save);
    await vi.waitFor(() => expect(patched).not.toBeNull());
    expect(patched).toEqual({ access_level: "write", all_repos: false, repos: ["acme/web"] });
  });

  it("pages the list like the audit page does, keeping the page in the URL", async () => {
    const user = userEvent.setup();
    const calls: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => {
        if (url === "/api/admin/group-mappings")
          return Promise.resolve(jsonResponse(200, { rules: [] }));
        calls.push(url);
        return Promise.resolve(
          jsonResponse(200, {
            items: [aUser({ id: 99, username: "overflow" })],
            total: 30,
          }),
        );
      }),
    );
    renderPage();
    await screen.findByText("overflow");
    expect(calls[0]).toContain("limit=25");
    expect(calls[0]).toContain("offset=0");
    await user.click(screen.getByRole("button", { name: "Next ›" }));
    await vi.waitFor(() => expect(window.location.search).toBe("?page=2"));
    expect(calls.at(-1)).toContain("offset=25");
    expect(screen.getByRole("navigation", { name: "Leaderboard pages" })).toHaveTextContent(
      "Page 2 of 2",
    );
  });

  it("shows a failed list read as the page's error line", async () => {
    stubUsersFetch([["/api/admin/users", () => jsonResponse(500, { detail: "db down" })]]);
    renderPage();
    await vi.waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("db down"));
  });

  it("does not warn about the last local admin when another active local admin exists", async () => {
    const user = userEvent.setup();
    stubUsersFetch([
      [
        "/api/admin/users",
        () =>
          jsonResponse(200, {
            items: [
              aUser({
                id: 3,
                username: "root",
                access_level: "admin",
                all_repos: true,
                repos: [],
              }),
              aUser({
                id: 4,
                username: "root2",
                access_level: "admin",
                all_repos: true,
                repos: [],
              }),
            ],
            total: 2,
          }),
      ],
    ]);
    renderPage(aMe({ access_level: "admin" }), { button_label: "Sign in with Keycloak" });
    await screen.findByText("root2");
    const rootRow = rowOf("root")[0]!;
    await user.click(within(rootRow).getByRole("button", { name: "Send link" }));
    const dialog = await screen.findByRole("dialog", { name: "Send link for root" });
    expect(dialog).toHaveTextContent("converts root to a Federated User");
    expect(dialog).not.toHaveTextContent("last active local admin");
  });

  it("surfaces a network failure while creating or cancelling a link", async () => {
    const user = userEvent.setup();
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string, init?: RequestInit) => {
        if (url === "/api/admin/group-mappings")
          return Promise.resolve(jsonResponse(200, { rules: [] }));
        if (url === "/api/admin/users/2/link") return Promise.reject(new Error("offline"));
        return Promise.resolve(
          jsonResponse(200, {
            items: [
              aUser({
                id: 2,
                username: "carol",
                login_method: "federated",
                link_expires_at: init?.method === "DELETE" ? null : "2026-07-29T12:00:00Z",
              }),
            ],
            total: 1,
          }),
        );
      }),
    );
    renderPage(aMe({ access_level: "admin" }), { button_label: "Sign in with Keycloak" });
    await screen.findByText("carol");
    await user.click(screen.getByRole("button", { name: "Replace link" }));
    const confirm = await screen.findByRole("dialog", { name: "Replace link for carol" });
    await user.click(within(confirm).getByRole("button", { name: "Create link" }));
    await vi.waitFor(() =>
      expect(within(confirm).getByRole("alert")).toHaveTextContent("Error: offline"),
    );
    await user.click(within(confirm).getByRole("button", { name: "Cancel" }));
    await user.click(screen.getByRole("button", { name: "Cancel link" }));
    await vi.waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("Error: offline"));
  });

  it("closes a link dialog whose row was removed meanwhile without focusing a detached button", async () => {
    const user = userEvent.setup();
    let listed = true;
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string, init?: RequestInit) => {
        if (url === "/api/admin/group-mappings")
          return Promise.resolve(jsonResponse(200, { rules: [] }));
        if (url === "/api/admin/users/2/link" && init?.method === "POST") {
          listed = false;
          return Promise.resolve(
            jsonResponse(200, {
              url: "http://localhost:8000/login#link=gone-1",
              expires_at: "2026-07-29T12:00:00Z",
            }),
          );
        }
        return Promise.resolve(
          jsonResponse(200, {
            items: listed
              ? [
                  aUser({
                    id: 2,
                    username: "carol",
                    login_method: "federated",
                  }),
                ]
              : [],
            total: listed ? 1 : 0,
          }),
        );
      }),
    );
    renderPage(aMe({ access_level: "admin" }), { button_label: "Sign in with Keycloak" });
    await screen.findByText("carol");
    await user.click(screen.getByRole("button", { name: "Send link" }));
    const confirm = await screen.findByRole("dialog", { name: "Send link for carol" });
    await user.click(within(confirm).getByRole("button", { name: "Create link" }));
    const dialog = await screen.findByRole("dialog", { name: "Single-use link for carol" });
    expect(screen.queryByRole("button", { name: "Send link" })).toBeNull();
    await user.click(within(dialog).getByRole("button", { name: "Done" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(document.activeElement).toBe(document.body);
  });

  it("shows why the Group mapping rules could not load", async () => {
    stubAuthFetch([
      ["/api/admin/group-mappings", () => jsonResponse(500, { detail: "rules down" })],
      ["/api/admin/users", () => jsonResponse(200, { items: [], total: 0 })],
    ]);
    renderPage();
    await vi.waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("rules down"));
  });

  it("makes a federated User's Access level and Scope read-only while rules exist", async () => {
    const user = userEvent.setup();
    stubUsersFetch(
      [
        [
          "/api/admin/users",
          () =>
            jsonResponse(200, {
              items: [
                aUser({
                  id: 4,
                  username: "carol",
                  login_method: "federated",
                  access_level: "write",
                  all_repos: false,
                  repos: ["acme/web"],
                }),
                aUser({ id: 2, username: "bob" }),
              ],
              total: 2,
            }),
        ],
      ],
      [
        {
          group: "team-a",
          access_level: "write",
          all_repos: false,
          repos: ["acme/web"],
        },
      ],
    );
    renderPage(aMe({ access_level: "admin" }), { button_label: "Sign in with Keycloak" });
    expect(await screen.findByText("carol")).toBeInTheDocument();
    const carolRow = rowOf("carol")[0]!;
    expect(within(carolRow).getByRole("link", { name: "Set by Group mapping" })).toHaveAttribute(
      "href",
      "/admin/group-mappings",
    );
    const bobRow = rowOf("bob")[0]!;
    expect(within(bobRow).queryByRole("link", { name: "Set by Group mapping" })).toBeNull();

    await user.click(within(carolRow).getByRole("button", { name: "Edit" }));
    const carolDialog = screen.getByRole("dialog", { name: "Edit carol" });
    expect(within(carolDialog).getByText("write")).toBeInTheDocument();
    expect(within(carolDialog).getByText("acme/web")).toBeInTheDocument();
    expect(within(carolDialog).getByRole("link", { name: "Set by Group mapping" })).toHaveAttribute(
      "href",
      "/admin/group-mappings",
    );
    expect(within(carolDialog).queryByRole("radio", { name: "read" })).toBeNull();
    expect(within(carolDialog).queryByLabelText(/All repos/)).toBeNull();
    expect(within(carolDialog).queryByRole("button", { name: "Save" })).toBeNull();
    await user.click(within(carolDialog).getByRole("button", { name: "Cancel" }));

    await user.click(within(bobRow).getByRole("button", { name: "Edit" }));
    const bobDialog = screen.getByRole("dialog", { name: "Edit bob" });
    expect(within(bobDialog).getByRole("radio", { name: "read" })).toBeChecked();
    expect(within(bobDialog).getByRole("button", { name: "Save" })).toBeInTheDocument();
  });

  it("hides Access level and Scope for a new federated User while rules exist and sends the placeholder", async () => {
    const user = userEvent.setup();
    const posts: unknown[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string, init?: RequestInit) => {
        if (url === "/api/admin/group-mappings")
          return Promise.resolve(
            jsonResponse(200, {
              rules: [{ group: "team-a", access_level: "read", all_repos: true, repos: [] }],
            }),
          );
        if (url === "/api/admin/users" && init?.method === "POST") {
          posts.push(JSON.parse(String(init.body)));
          return Promise.resolve(jsonResponse(200, aUser()));
        }
        return Promise.resolve(jsonResponse(200, { items: [], total: 0 }));
      }),
    );
    renderPage(aMe({ access_level: "admin" }), { button_label: "Sign in with Keycloak" });
    await user.click(await screen.findByRole("button", { name: "Create user" }));
    const dialog = screen.getByRole("dialog", { name: "Create user" });
    expect(within(dialog).getByRole("radio", { name: "read" })).toBeChecked();
    await user.click(within(dialog).getByRole("radio", { name: "Federated User" }));
    expect(within(dialog).queryByText("Access level")).toBeNull();
    expect(within(dialog).queryByText("Scope")).toBeNull();
    expect(within(dialog).getByText(/Group mapping sets a Federated User/)).toBeInTheDocument();
    expect(within(dialog).getByRole("link", { name: "Set by Group mapping" })).toHaveAttribute(
      "href",
      "/admin/group-mappings",
    );
    await user.type(within(dialog).getByLabelText("Username"), "dave");
    expect(within(dialog).getByRole("button", { name: "Save" })).toBeEnabled();
    await user.click(within(dialog).getByRole("button", { name: "Save" }));
    await vi.waitFor(() => expect(posts[0]).toBeDefined());
    expect(posts[0]).toEqual({
      username: "dave",
      access_level: "read",
      all_repos: false,
      repos: [],
    });
  });

  it("still shows Access level and Scope for a new local User while rules exist", async () => {
    const user = userEvent.setup();
    stubUsersFetch(
      [["/api/admin/users", () => jsonResponse(200, { items: [], total: 0 })]],
      [{ group: "team-a", access_level: "read", all_repos: true, repos: [] }],
    );
    renderPage();
    await user.click(await screen.findByRole("button", { name: "Create user" }));
    const dialog = screen.getByRole("dialog", { name: "Create user" });
    expect(within(dialog).getByText("Access level")).toBeInTheDocument();
    expect(within(dialog).getByText("Scope")).toBeInTheDocument();
    expect(within(dialog).getByLabelText(/All repos/)).toBeInTheDocument();
  });

  it("warns on delete for a federated User when the provider is configured and rules exist", async () => {
    const user = userEvent.setup();
    const warning =
      "A deleted federated User is created again, with a new User ID, at their next login if the Group mapping allows it. Disable the User instead to keep the User ID.";
    stubUsersFetch(
      [
        [
          "/api/admin/users",
          () =>
            jsonResponse(200, {
              items: [aUser({ id: 4, username: "carol", login_method: "federated" })],
              total: 1,
            }),
        ],
      ],
      [{ group: "team-a", access_level: "read", all_repos: true, repos: [] }],
    );
    renderPage(aMe({ access_level: "admin" }), { button_label: "Sign in with Keycloak" });
    await screen.findByText("carol");
    await user.click(within(rowOf("carol")[0]!).getByRole("button", { name: "Delete" }));
    expect(screen.getByRole("dialog", { name: "Delete carol" })).toHaveTextContent(warning);
  });

  it("does not warn on delete for a local User or without rules or a provider", async () => {
    const user = userEvent.setup();
    const warning = "A deleted federated User is created again";
    const rules = [{ group: "team-a", access_level: "read" as const, all_repos: true, repos: [] }];
    stubUsersFetch(
      [
        [
          "/api/admin/users",
          () =>
            jsonResponse(200, {
              items: [aUser({ id: 2, username: "bob" })],
              total: 1,
            }),
        ],
      ],
      rules,
    );
    const first = renderPage(aMe({ access_level: "admin" }), {
      button_label: "Sign in with Keycloak",
    });
    await screen.findByText("bob");
    await user.click(within(rowOf("bob")[0]!).getByRole("button", { name: "Delete" }));
    expect(screen.getByRole("dialog", { name: "Delete bob" })).not.toHaveTextContent(warning);
    first.unmount();

    stubUsersFetch(
      [
        [
          "/api/admin/users",
          () =>
            jsonResponse(200, {
              items: [aUser({ id: 4, username: "carol", login_method: "federated" })],
              total: 1,
            }),
        ],
      ],
      [],
    );
    const second = renderPage(aMe({ access_level: "admin" }), {
      button_label: "Sign in with Keycloak",
    });
    await screen.findByText("carol");
    await user.click(within(rowOf("carol")[0]!).getByRole("button", { name: "Delete" }));
    expect(screen.getByRole("dialog", { name: "Delete carol" })).not.toHaveTextContent(warning);
    second.unmount();

    stubUsersFetch(
      [
        [
          "/api/admin/users",
          () =>
            jsonResponse(200, {
              items: [aUser({ id: 4, username: "carol", login_method: "federated" })],
              total: 1,
            }),
        ],
      ],
      rules,
    );
    renderPage(aMe({ access_level: "admin" }), null);
    await screen.findByText("carol");
    await user.click(within(rowOf("carol")[0]!).getByRole("button", { name: "Delete" }));
    expect(screen.getByRole("dialog", { name: "Delete carol" })).not.toHaveTextContent(warning);
  });
});
