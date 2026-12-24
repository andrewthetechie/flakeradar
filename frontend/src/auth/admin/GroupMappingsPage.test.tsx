// /admin/group-mappings: the empty explanation, the rules table, add/edit/
// remove, the live preview, the confirmation warnings and the 409 paths.
import { fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { GroupMappingsPage } from "./GroupMappingsPage";
import { jsonResponse } from "../../test/authStub";
import type { GroupMappingPreview, GroupMappingRule, GroupMappingSave } from "../adminApi";

afterEach(() => vi.unstubAllGlobals());

const aRule = (overrides: Partial<GroupMappingRule> = {}): GroupMappingRule => ({
  group: "team-a",
  access_level: "read",
  all_repos: true,
  repos: [],
  ...overrides,
});

const aPreview = (overrides: Partial<GroupMappingPreview> = {}): GroupMappingPreview => ({
  gain: 0,
  lose: 0,
  change: 0,
  unknown_groups: 0,
  admins_local: 1,
  admins_after: 1,
  admins_unknown_groups: 0,
  actor_loses_access: false,
  ...overrides,
});

/** One fetch stub for the page's three routes; the handler can override each. */
function stubMappingFetch(
  handlers: {
    list?: (call: number) => Response | Promise<Response>;
    preview?: (body: unknown, call: number) => Response | Promise<Response>;
    save?: (body: unknown, call: number) => Response | Promise<Response>;
  } = {},
) {
  let listCalls = 0;
  let previewCalls = 0;
  let saveCalls = 0;
  const previewBodies: unknown[] = [];
  const saveBodies: unknown[] = [];
  const calls: string[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn((url: string, init?: RequestInit) => {
      const method = init?.method ?? "GET";
      calls.push(`${method} ${url}`);
      const body = init?.body ? JSON.parse(String(init.body)) : null;
      if (url === "/api/admin/group-mappings" && method === "GET") {
        listCalls++;
        return Promise.resolve(
          handlers.list ? handlers.list(listCalls) : jsonResponse(200, { rules: [] }),
        );
      }
      if (url === "/api/admin/group-mappings/preview" && method === "POST") {
        previewCalls++;
        previewBodies.push(body);
        return Promise.resolve(
          handlers.preview ? handlers.preview(body, previewCalls) : jsonResponse(200, aPreview()),
        );
      }
      if (url === "/api/admin/group-mappings" && method === "PUT") {
        saveCalls++;
        saveBodies.push(body);
        return Promise.resolve(
          handlers.save
            ? handlers.save(body, saveCalls)
            : jsonResponse(200, {
                rules: [],
                gain: 0,
                lose: 0,
                change: 0,
                unknown_groups: 0,
              }),
        );
      }
      return Promise.reject(new Error(`unexpected ${method} ${url}`));
    }),
  );
  return {
    previewBodies,
    saveBodies,
    calls,
    get previewCalls() {
      return previewCalls;
    },
    get saveCalls() {
      return saveCalls;
    },
    get listCalls() {
      return listCalls;
    },
    preview() {
      return jsonResponse(200, aPreview());
    },
  };
}

const saveDialog = () => screen.getByRole("dialog", { name: "Save Group mapping" });

const unsaved = () => screen.queryByText("Unsaved changes");

async function editRuleGroup(user: ReturnType<typeof userEvent.setup>, to: string) {
  await user.click(screen.getByRole("button", { name: "Edit rule for team-a" }));
  const dialog = screen.getByRole("dialog", { name: "Edit rule for team-a" });
  fireEvent.change(within(dialog).getByLabelText("Group"), { target: { value: to } });
  await user.click(within(dialog).getByRole("button", { name: "Save rule" }));
}

describe("GroupMappingsPage loading and empty state", () => {
  it("explains what a Group mapping does when there are no rules, and previews them", async () => {
    const server = stubMappingFetch({
      preview: () =>
        jsonResponse(
          200,
          aPreview({ gain: 2, lose: 1, change: 3, unknown_groups: 4, admins_after: 2 }),
        ),
    });
    render(<GroupMappingsPage />);
    expect(await screen.findByText(/turns a group from the identity provider/)).toBeInTheDocument();
    expect(screen.getByRole("heading", { name: "Group mapping" })).toBeInTheDocument();
    expect(
      within(screen.getByRole("navigation", { name: "Admin pages" })).getByText("Group mapping"),
    ).toHaveAttribute("aria-current", "page");
    expect(await screen.findByText("2 Users gain access.")).toBeInTheDocument();
    expect(screen.getByText("1 User loses access completely.")).toBeInTheDocument();
    expect(screen.getByText("3 Users get less or different access.")).toBeInTheDocument();
    expect(
      screen.getByText(
        "4 Users have not signed in through the provider since groups were set up, or it sent none. They keep their access until their next login.",
      ),
    ).toBeInTheDocument();
    expect(
      screen.queryByText("Users with unknown groups keep their access until their next login."),
    ).toBeNull();
    expect(
      screen.getByText("After this save, 2 admins can sign in: 1 local, 1 through the provider."),
    ).toBeInTheDocument();
    expect(server.previewCalls).toBe(1);
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
    expect(unsaved()).toBeNull();
  });

  it("shows a load error from the server detail and from an unreachable server", async () => {
    stubMappingFetch({ list: () => jsonResponse(500, { detail: "db down" }) });
    const first = render(<GroupMappingsPage />);
    expect(await screen.findByRole("alert")).toHaveTextContent("db down");
    expect(screen.queryByRole("heading", { name: "Rules" })).toBeNull();
    first.unmount();

    vi.stubGlobal(
      "fetch",
      vi.fn(() => Promise.reject(new Error("offline"))),
    );
    render(<GroupMappingsPage />);
    expect(await screen.findByRole("alert")).toHaveTextContent("offline");
  });

  it("ignores a load that settles after the page is gone", async () => {
    for (const kind of ["resolve", "reject"] as const) {
      let settle: (value: Response | Error) => void = () => {};
      const pending = new Promise<Response>((resolve, reject) => {
        settle = (value) => (value instanceof Error ? reject(value) : resolve(value));
      });
      vi.stubGlobal(
        "fetch",
        vi.fn(() => pending),
      );
      const { unmount } = render(<GroupMappingsPage />);
      unmount();
      settle(kind === "resolve" ? jsonResponse(200, { rules: [] }) : new Error("offline"));
      await Promise.resolve();
      await Promise.resolve();
      expect(document.body.textContent).not.toContain("offline");
      expect(screen.queryByRole("heading", { name: "Rules" })).toBeNull();
    }
  });
});

describe("GroupMappingsPage rules and editor", () => {
  it("lists rules, edits them with duplicate checks, and removes one with focus on Add", async () => {
    const user = userEvent.setup();
    const rules = [
      aRule(),
      aRule({ group: "team-b", access_level: "admin", all_repos: true, repos: [] }),
    ];
    const server = stubMappingFetch({
      list: () => jsonResponse(200, { rules }),
      preview: (body) =>
        jsonResponse(200, aPreview({ gain: (body as { rules: unknown[] }).rules.length })),
    });
    render(<GroupMappingsPage />);
    expect(await screen.findByText("team-a")).toBeInTheDocument();
    for (const header of ["Group", "Access level", "Scope", "Actions"]) {
      expect(screen.getByRole("columnheader", { name: header })).toBeInTheDocument();
    }
    expect(screen.getAllByRole("cell", { name: "All repos" })).toHaveLength(2);

    await user.click(screen.getByRole("button", { name: "Edit rule for team-a" }));
    const dialog = screen.getByRole("dialog", { name: "Edit rule for team-a" });
    expect(within(dialog).getByLabelText("Group")).toHaveValue("team-a");
    expect(
      within(dialog).getByText("Only the provider's administrators may change this group."),
    ).toBeInTheDocument();
    fireEvent.change(within(dialog).getByLabelText("Group"), { target: { value: "team-b" } });
    expect(within(dialog).getByText("This group already has a rule.")).toBeInTheDocument();
    expect(within(dialog).getByRole("button", { name: "Save rule" })).toBeDisabled();
    fireEvent.change(within(dialog).getByLabelText("Group"), { target: { value: "team-a2" } });
    await user.selectOptions(within(dialog).getByLabelText("Access level"), "write");
    await user.click(within(dialog).getByRole("button", { name: "Save rule" }));
    expect(await screen.findByText("team-a2")).toBeInTheDocument();
    expect(server.previewBodies.at(-1)).toEqual({
      rules: [
        aRule({ group: "team-a2", access_level: "write" }),
        aRule({ group: "team-b", access_level: "admin", all_repos: true, repos: [] }),
      ],
    });

    await user.click(screen.getByRole("button", { name: "Edit rule for team-b" }));
    const adminDialog = screen.getByRole("dialog", { name: "Edit rule for team-b" });
    expect(within(adminDialog).getByText("An admin always has all Repos.")).toBeInTheDocument();
    expect(within(adminDialog).queryByLabelText(/All repos/)).toBeNull();
    fireEvent.change(within(adminDialog).getByLabelText("Access level"), {
      target: { value: "read" },
    });
    expect(within(adminDialog).getByLabelText(/All repos/)).not.toBeChecked();
    expect(
      within(adminDialog).getByText(
        /Choose all Repos, add at least one Repo, or choose Sign-in only, no Repos/,
      ),
    ).toBeVisible();
    expect(within(adminDialog).getByRole("button", { name: "Save rule" })).toBeDisabled();
    await user.click(within(adminDialog).getByRole("button", { name: "Cancel" }));

    await user.click(screen.getByRole("button", { name: "Remove rule for team-a2" }));
    expect(screen.queryByText("team-a2")).toBeNull();
    expect(screen.getByRole("button", { name: "Add rule" })).toHaveFocus();
    expect(server.previewBodies.at(-1)).toEqual({
      rules: [aRule({ group: "team-b", access_level: "admin", all_repos: true, repos: [] })],
    });
  });

  it("adds a rule through each validation reason and an admin rule with all Repos", async () => {
    const user = userEvent.setup();
    const server = stubMappingFetch({ list: () => jsonResponse(200, { rules: [aRule()] }) });
    render(<GroupMappingsPage />);
    await screen.findByText("team-a");
    await user.click(screen.getByRole("button", { name: "Add rule" }));
    const dialog = screen.getByRole("dialog", { name: "Add rule" });
    const group = within(dialog).getByLabelText("Group");
    expect(within(dialog).getByText("Enter a group name.")).toBeInTheDocument();
    expect(within(dialog).getByRole("button", { name: "Save rule" })).toBeDisabled();

    await user.type(group, "team-x");
    expect(
      within(dialog).getByText(
        /Choose all Repos, add at least one Repo, or choose Sign-in only, no Repos/,
      ),
    ).toBeVisible();
    expect(within(dialog).getByRole("button", { name: "Save rule" })).toBeDisabled();
    await user.type(within(dialog).getByLabelText("Repo name to add to the scope"), "acme/web");
    await user.click(within(dialog).getByRole("button", { name: "Add" }));
    expect(within(dialog).getByRole("button", { name: "Save rule" })).toBeEnabled();

    fireEvent.change(group, { target: { value: "team-a" } });
    expect(within(dialog).getByText("This group already has a rule.")).toBeInTheDocument();
    fireEvent.change(group, { target: { value: " team-a" } });
    expect(within(dialog).getByText(/start or end/)).toBeInTheDocument();
    fireEvent.change(group, { target: { value: "a".repeat(256) } });
    expect(within(dialog).getByText(/255 characters/)).toBeInTheDocument();
    fireEvent.change(group, { target: { value: "team\u0007x" } });
    expect(within(dialog).getByText(/control characters/)).toBeInTheDocument();
    fireEvent.change(group, { target: { value: "   " } });
    expect(within(dialog).getByText("Enter a group name.")).toBeInTheDocument();
    fireEvent.change(group, { target: { value: "team-x" } });

    await user.selectOptions(within(dialog).getByLabelText("Access level"), "write");
    await user.selectOptions(within(dialog).getByLabelText("Access level"), "admin");
    expect(within(dialog).getByText("An admin always has all Repos.")).toBeInTheDocument();
    expect(within(dialog).queryByLabelText(/All repos/)).toBeNull();
    await user.click(within(dialog).getByRole("button", { name: "Save rule" }));
    expect(await screen.findByText("team-x")).toBeInTheDocument();
    expect(server.previewBodies.at(-1)).toEqual({
      rules: [
        aRule(),
        aRule({ group: "team-x", access_level: "admin", all_repos: true, repos: [] }),
      ],
    });
  });

  it("supports a non-admin Repo list and returns focus after Escape", async () => {
    const user = userEvent.setup();
    const server = stubMappingFetch({ list: () => jsonResponse(200, { rules: [] }) });
    render(<GroupMappingsPage />);
    await screen.findByText(/turns a group from the identity provider/);
    const add = screen.getByRole("button", { name: "Add rule" });
    add.focus();
    await user.click(add);
    const dialog = screen.getByRole("dialog", { name: "Add rule" });
    expect(screen.getByRole("dialog")).toHaveFocus();
    await user.type(within(dialog).getByLabelText("Group"), "team-list");
    await user.type(within(dialog).getByLabelText("Repo name to add to the scope"), "acme/web");
    await user.click(within(dialog).getByRole("button", { name: "Add" }));
    await user.selectOptions(within(dialog).getByLabelText("Access level"), "write");
    await user.click(within(dialog).getByRole("button", { name: "Save rule" }));
    expect(await screen.findByText("team-list")).toBeInTheDocument();
    expect(server.previewBodies.at(-1)).toEqual({
      rules: [
        aRule({
          group: "team-list",
          access_level: "write",
          all_repos: false,
          repos: ["acme/web"],
        }),
      ],
    });
    expect(screen.getByText("acme/web")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Edit rule for team-list" }));
    expect(screen.getByRole("dialog")).toHaveFocus();
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(screen.getByRole("button", { name: "Edit rule for team-list" })).toHaveFocus();
  });
});

describe("GroupMappingsPage preview", () => {
  it("labels the counts and lets the admin preview again after a failure", async () => {
    const user = userEvent.setup();
    let previewReply: () => Response | Promise<Response> = () =>
      jsonResponse(
        200,
        aPreview({ gain: 2, lose: 1, change: 3, unknown_groups: 4, admins_after: 2 }),
      );
    const server = stubMappingFetch({
      list: () => jsonResponse(200, { rules: [aRule()] }),
      preview: () => previewReply(),
    });
    render(<GroupMappingsPage />);
    expect(await screen.findByText("2 Users gain access.")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
    expect(unsaved()).toBeNull();
    await editRuleGroup(user, "team-changed");
    expect(await screen.findByText("Unsaved changes")).toBeInTheDocument();
    await vi.waitFor(() => expect(screen.getByRole("button", { name: "Save" })).toBeEnabled());
    const before = server.previewCalls;

    previewReply = () => jsonResponse(422, { detail: "bad repo" });
    await user.click(screen.getByRole("button", { name: "Preview again" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("bad repo");
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
    // The last preview counts stay on the page while the new preview fails.
    expect(screen.getByText("2 Users gain access.")).toBeInTheDocument();

    let release: (response: Response) => void = () => {};
    const pending = new Promise<Response>((resolve) => (release = resolve));
    previewReply = () => pending;
    await user.click(screen.getByRole("button", { name: "Preview again" }));
    expect(screen.getByText("Checking what these rules do…")).toBeInTheDocument();
    release(jsonResponse(200, aPreview({ gain: 9 })));
    expect(await screen.findByText("9 Users gain access.")).toBeInTheDocument();
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.getByRole("button", { name: "Save" })).toBeEnabled();
    expect(server.previewCalls).toBe(before + 2);

    previewReply = () => Promise.reject(new Error("offline"));
    await user.click(screen.getByRole("button", { name: "Preview again" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("offline");
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
  });

  it("disables Save and Preview again when the stored rules are invalid", async () => {
    const server = stubMappingFetch({
      list: () =>
        jsonResponse(200, {
          rules: [aRule({ access_level: "admin", all_repos: false, repos: [] })],
        }),
    });
    render(<GroupMappingsPage />);
    expect(await screen.findByText("team-a")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Preview again" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
    expect(server.previewCalls).toBe(0);
  });

  it("ignores a preview that settles after the page is gone", async () => {
    for (const kind of ["resolve", "reject"] as const) {
      let settle: (value: Response | Error) => void = () => {};
      const pending = new Promise<Response>((resolve, reject) => {
        settle = (value) => (value instanceof Error ? reject(value) : resolve(value));
      });
      vi.stubGlobal(
        "fetch",
        vi.fn((url: string) => {
          if (url === "/api/admin/group-mappings")
            return Promise.resolve(jsonResponse(200, { rules: [aRule()] }));
          return pending;
        }),
      );
      const { unmount } = render(<GroupMappingsPage />);
      expect(await screen.findByText("team-a")).toBeInTheDocument();
      unmount();
      settle(kind === "resolve" ? jsonResponse(200, aPreview()) : new Error("offline"));
      await Promise.resolve();
      await Promise.resolve();
      expect(document.body.textContent).not.toContain("offline");
    }
  });
});

describe("GroupMappingsPage saving", () => {
  it("confirms with every warning, sends the confirmed preview and shows the saved counts", async () => {
    const user = userEvent.setup();
    const initial = [aRule()];
    const savedRules = [aRule({ group: "team-b", access_level: "write" })];
    const confirmed = aPreview({
      gain: 1,
      lose: 2,
      change: 3,
      unknown_groups: 4,
      admins_local: 0,
      admins_after: 1,
      admins_unknown_groups: 2,
      actor_loses_access: true,
    });
    const saved: GroupMappingSave = {
      rules: savedRules,
      gain: 5,
      lose: 6,
      change: 7,
      unknown_groups: 8,
    };
    const server = stubMappingFetch({
      list: () => jsonResponse(200, { rules: initial }),
      preview: () => jsonResponse(200, confirmed),
      save: () => jsonResponse(200, saved),
    });
    render(<GroupMappingsPage />);
    expect(await screen.findByText("1 User gains access.")).toBeInTheDocument();
    await editRuleGroup(user, "team-a2");
    expect(await screen.findByText("Unsaved changes")).toBeInTheDocument();
    await vi.waitFor(() => expect(screen.getByRole("button", { name: "Save" })).toBeEnabled());
    await user.click(screen.getByRole("button", { name: "Save" }));
    await user.click(within(saveDialog()).getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(server.saveCalls).toBe(0);
    await user.click(screen.getByRole("button", { name: "Save" }));
    const dialog = saveDialog();
    const lines = Array.from(dialog.querySelectorAll("p"));
    expect(lines.map((line) => line.textContent)).toEqual([
      "This save ends your own session and MCP connections. You must sign in again through the provider.",
      "No local admin exists. When the provider is down or sends no groups, nobody can sign in as admin.",
      "2 admins have unknown groups and cannot sign in until the provider sends groups.",
      "2 Users lose access completely: they are signed out, their MCP connections end, and they cannot sign in until a rule matches one of their groups.",
      "After this save, 1 admin can sign in: 0 local, 1 through the provider.",
    ]);
    expect(lines[0]!.className).toContain("border-critical/60");
    expect(lines[1]!.className).toContain("border-critical/60");
    expect(lines[4]!.className).not.toContain("border-critical/60");
    await user.click(within(dialog).getByRole("button", { name: "Save changes" }));
    await vi.waitFor(() => expect(server.saveCalls).toBe(1));
    expect(server.saveBodies[0]).toEqual({
      rules: [aRule({ group: "team-a2" })],
      expected: confirmed,
      expected_before: initial,
    });
    const savedPanel = (await screen.findByText("Group mapping saved.")).parentElement!;
    expect(savedPanel).toHaveTextContent("5 Users gain access.");
    expect(savedPanel).toHaveTextContent("6 Users lose access completely.");
    expect(savedPanel).toHaveTextContent("7 Users get less or different access.");
    expect(savedPanel).toHaveTextContent(
      "8 Users have not signed in through the provider since groups were set up, or it sent none. They keep their access until their next login.",
    );
    expect(await screen.findByText("team-b")).toBeInTheDocument();
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(unsaved()).toBeNull();
  });

  it("disables Save and shows the no-admin warning on the page and in the dialog words", async () => {
    const user = userEvent.setup();
    stubMappingFetch({
      list: () => jsonResponse(200, { rules: [aRule()] }),
      preview: () =>
        jsonResponse(200, aPreview({ admins_local: 0, admins_after: 0, admins_unknown_groups: 1 })),
    });
    render(<GroupMappingsPage />);
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "This save leaves no admin who can sign in. Add an admin rule or a local admin first.",
    );
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
    expect(
      screen.getByText("After this save, 0 admins can sign in: 0 local, 0 through the provider."),
    ).toBeInTheDocument();
    await editRuleGroup(user, "team-changed");
    expect(await screen.findByText("Unsaved changes")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
    // The dialog body carries the same sentence for the helper that renders it.
    const { confirmationLines } = await import("./groupMapping");
    expect(confirmationLines(aPreview({ admins_local: 0, admins_after: 0 }))).toContainEqual({
      text: "This save leaves no admin who can sign in. Add an admin rule or a local admin first.",
      warning: true,
    });
    // No dialog can be opened while Save is disabled.
    expect(screen.queryByRole("dialog")).toBeNull();
    await user.tab();
  });

  it("shows a 409 detail, reloads the starting rules and previews again before the next save", async () => {
    const user = userEvent.setup();
    const initial = [aRule()];
    const ourRules = [aRule({ group: "team-ours" })];
    const otherAdminRules = [aRule({ group: "team-b", all_repos: true })];
    const firstPreview = aPreview({ gain: 1 });
    const secondPreview = aPreview({ gain: 2 });
    let listCall = 0;
    let previewCall = 0;
    let saveCall = 0;
    const server = stubMappingFetch({
      list: () => {
        listCall++;
        return jsonResponse(200, {
          rules: listCall === 1 ? initial : otherAdminRules,
        });
      },
      preview: () => {
        previewCall++;
        return jsonResponse(200, previewCall === 1 ? firstPreview : secondPreview);
      },
      save: () => {
        saveCall++;
        if (saveCall === 1)
          return jsonResponse(409, {
            detail: "The Group mapping changed since the preview. Preview again.",
          });
        return jsonResponse(200, {
          rules: ourRules,
          gain: 2,
          lose: 0,
          change: 0,
          unknown_groups: 0,
        });
      },
    });
    render(<GroupMappingsPage />);
    expect(await screen.findByText("1 User gains access.")).toBeInTheDocument();
    await editRuleGroup(user, "team-ours");
    expect(await screen.findByText("2 Users gain access.")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Save" }));
    await user.click(within(saveDialog()).getByRole("button", { name: "Save changes" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "The Group mapping changed since the preview. Preview again.",
    );
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(server.listCalls).toBe(2);
    await vi.waitFor(() => expect(screen.getByRole("button", { name: "Save" })).toBeEnabled());
    expect(server.saveBodies[0]).toEqual({
      rules: ourRules,
      expected: secondPreview,
      expected_before: initial,
    });
    await user.click(screen.getByRole("button", { name: "Save" }));
    await user.click(within(saveDialog()).getByRole("button", { name: "Save changes" }));
    await vi.waitFor(() => expect(server.saveCalls).toBe(2));
    expect(server.saveBodies[1]).toEqual({
      rules: ourRules,
      expected: secondPreview,
      expected_before: otherAdminRules,
    });
    expect(screen.getByText("Group mapping saved.").parentElement).toHaveTextContent(
      "2 Users gain access.",
    );
  });

  it("still previews again when the rule list cannot be reloaded after a 409", async () => {
    const user = userEvent.setup();
    let listCall = 0;
    const server = stubMappingFetch({
      list: () => {
        listCall++;
        if (listCall === 1) return jsonResponse(200, { rules: [aRule()] });
        return Promise.reject(new Error("offline"));
      },
      save: () =>
        jsonResponse(409, { detail: "The Users changed since the preview. Preview again." }),
    });
    render(<GroupMappingsPage />);
    expect(await screen.findByText("This changes nobody's access.")).toBeInTheDocument();
    await editRuleGroup(user, "team-changed");
    await vi.waitFor(() => expect(screen.getByRole("button", { name: "Save" })).toBeEnabled());
    const before = server.previewCalls;
    await user.click(screen.getByRole("button", { name: "Save" }));
    await user.click(within(saveDialog()).getByRole("button", { name: "Save changes" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "The Users changed since the preview. Preview again.",
    );
    await vi.waitFor(() => expect(server.previewCalls).toBe(before + 1));
    expect(screen.getByRole("button", { name: "Save" })).toBeEnabled();
  });

  it("shows a 422 detail without previewing, and Preview again clears it", async () => {
    const user = userEvent.setup();
    const server = stubMappingFetch({
      list: () => jsonResponse(200, { rules: [aRule()] }),
      save: () => jsonResponse(422, { detail: "repo must look like 'owner/name'" }),
    });
    render(<GroupMappingsPage />);
    expect(await screen.findByText("This changes nobody's access.")).toBeInTheDocument();
    await editRuleGroup(user, "team-changed");
    await vi.waitFor(() => expect(screen.getByRole("button", { name: "Save" })).toBeEnabled());
    const before = server.previewCalls;
    await user.click(screen.getByRole("button", { name: "Save" }));
    await user.click(within(saveDialog()).getByRole("button", { name: "Save changes" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("repo must look like 'owner/name'");
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
    expect(server.previewCalls).toBe(before);
    await user.click(screen.getByRole("button", { name: "Preview again" }));
    await vi.waitFor(() => expect(server.previewCalls).toBe(before + 1));
    await vi.waitFor(() => expect(screen.getByRole("button", { name: "Save" })).toBeEnabled());
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("shows an unreachable save error on the page and keeps Save disabled", async () => {
    const user = userEvent.setup();
    stubMappingFetch({
      list: () => jsonResponse(200, { rules: [aRule()] }),
      save: () => Promise.reject(new Error("offline")),
    });
    render(<GroupMappingsPage />);
    expect(await screen.findByText("This changes nobody's access.")).toBeInTheDocument();
    await editRuleGroup(user, "team-changed");
    await vi.waitFor(() => expect(screen.getByRole("button", { name: "Save" })).toBeEnabled());
    await user.click(screen.getByRole("button", { name: "Save" }));
    await user.click(within(saveDialog()).getByRole("button", { name: "Save changes" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("offline");
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
  });

  it("marks unsaved changes, disables Save, and asks before leaving the page", async () => {
    const user = userEvent.setup();
    stubMappingFetch({
      list: () => jsonResponse(200, { rules: [aRule()] }),
    });
    render(<GroupMappingsPage />);
    expect(await screen.findByText("This changes nobody's access.")).toBeInTheDocument();
    const clean = new Event("beforeunload", { cancelable: true });
    window.dispatchEvent(clean);
    expect(clean.defaultPrevented).toBe(false);
    expect(unsaved()).toBeNull();
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();

    await editRuleGroup(user, "team-changed");
    expect(await screen.findByText("Unsaved changes")).toBeInTheDocument();
    await vi.waitFor(() => expect(screen.getByRole("button", { name: "Save" })).toBeEnabled());
    const dirty = new Event("beforeunload", { cancelable: true });
    window.dispatchEvent(dirty);
    expect(dirty.defaultPrevented).toBe(true);

    await user.click(screen.getByRole("button", { name: "Edit rule for team-changed" }));
    const back = screen.getByRole("dialog", { name: "Edit rule for team-changed" });
    fireEvent.change(within(back).getByLabelText("Group"), { target: { value: "team-a" } });
    await user.click(within(back).getByRole("button", { name: "Save rule" }));
    await vi.waitFor(() => expect(unsaved()).toBeNull());
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
    const cleanAgain = new Event("beforeunload", { cancelable: true });
    window.dispatchEvent(cleanAgain);
    expect(cleanAgain.defaultPrevented).toBe(false);
  });

  it("lets an admin choose Sign-in only, no Repos and shows it in the table and editor", async () => {
    const user = userEvent.setup();
    const server = stubMappingFetch({ list: () => jsonResponse(200, { rules: [] }) });
    render(<GroupMappingsPage />);
    await screen.findByText(/turns a group from the identity provider/);
    await user.click(screen.getByRole("button", { name: "Add rule" }));
    const dialog = screen.getByRole("dialog", { name: "Add rule" });
    await user.type(within(dialog).getByLabelText("Group"), "team-only");
    const signInOnly = within(dialog).getByLabelText("Sign-in only, no Repos");
    expect(within(dialog).getByRole("button", { name: "Save rule" })).toBeDisabled();

    // All repos and the empty Scope both clear the explicit sign-in-only choice.
    await user.click(within(dialog).getByLabelText(/All repos/));
    expect(within(dialog).getByRole("button", { name: "Save rule" })).toBeEnabled();
    await user.click(signInOnly);
    expect(within(dialog).getByLabelText(/All repos/)).not.toBeChecked();
    expect(signInOnly).toBeChecked();
    await user.click(within(dialog).getByLabelText(/All repos/));
    expect(signInOnly).not.toBeChecked();
    await user.click(within(dialog).getByLabelText(/All repos/));
    expect(within(dialog).getByText(/Choose all Repos, add at least one Repo/)).toBeVisible();

    // A Repo from the list clears sign-in-only; removing the last Repo needs a choice again.
    await user.click(signInOnly);
    await user.type(within(dialog).getByLabelText("Repo name to add to the scope"), "acme/web");
    await user.click(within(dialog).getByRole("button", { name: "Add" }));
    expect(signInOnly).not.toBeChecked();
    await user.click(within(dialog).getByRole("button", { name: "Remove acme/web" }));
    expect(within(dialog).getByText(/Choose all Repos, add at least one Repo/)).toBeVisible();
    await user.click(signInOnly);
    expect(signInOnly).toBeChecked();
    await user.click(signInOnly);
    expect(signInOnly).not.toBeChecked();
    expect(within(dialog).getByText(/Choose all Repos, add at least one Repo/)).toBeVisible();
    await user.click(signInOnly);
    expect(within(dialog).getByRole("button", { name: "Save rule" })).toBeEnabled();
    await user.click(within(dialog).getByRole("button", { name: "Save rule" }));

    expect(await screen.findByText("team-only")).toBeInTheDocument();
    expect(screen.getByRole("cell", { name: "Sign-in only, no Repos" })).toBeInTheDocument();
    expect(server.previewBodies.at(-1)).toEqual({
      rules: [aRule({ group: "team-only", all_repos: false, repos: [] })],
    });
    await user.click(screen.getByRole("button", { name: "Edit rule for team-only" }));
    const editDialog = screen.getByRole("dialog", { name: "Edit rule for team-only" });
    expect(within(editDialog).getByLabelText("Sign-in only, no Repos")).toBeChecked();
    expect(within(editDialog).getByRole("button", { name: "Save rule" })).toBeEnabled();
  });

  it("shows the server's 422 for more than 500 rules as any other 422", async () => {
    stubMappingFetch({
      preview: () => jsonResponse(422, { detail: "a Group mapping can have at most 500 rules" }),
    });
    render(<GroupMappingsPage />);
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "a Group mapping can have at most 500 rules",
    );
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Preview again" })).toBeEnabled();
  });
});
