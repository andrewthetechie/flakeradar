// /admin/repos: the Repo list with its Tracker and Destination assignment,
// the Edit assignment dialog, the plugin Destination notice, and the typed
// Repo/Project deletions.
import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ReposPage } from "./ReposPage";
import { jsonResponse, unmatched } from "../../test/authStub";
import type { RepoAssignment, TrackerInfo } from "../adminApi";

afterEach(() => vi.unstubAllGlobals());

const aTracker = (overrides: Partial<TrackerInfo> = {}): TrackerInfo => ({
  id: 1,
  name: "main GitHub",
  kind: "github",
  address: "https://github.com",
  issue_label: "flakeradar",
  declined_label: "wontfix",
  default_destination: null,
  enabled: true,
  is_default: true,
  has_credential: true,
  link_count: 0,
  assigned_repos: 0,
  credential_state: "ready",
  last_success_at: null,
  last_error_at: null,
  last_error: null,
  ...overrides,
});

const anAssignment = (overrides: Partial<RepoAssignment> = {}): RepoAssignment => ({
  repo: "acme/app",
  use_default_tracker: true,
  tracker_id: null,
  tracker_name: null,
  effective_tracker_id: 1,
  effective_tracker_name: "main GitHub",
  effective_tracker_kind: "github",
  destination: null,
  effective_destination: "acme/app",
  forge_kind: null,
  forge_address: null,
  upload_forge_kind: null,
  upload_forge_address: null,
  effective_forge_source: null,
  effective_forge_kind: null,
  effective_forge_address: null,
  ...overrides,
});

interface Backend {
  repos?: Array<{ name: string; projects: Array<{ name: string; root: string }> }>;
  assignments?: RepoAssignment[];
  trackers?: TrackerInfo[];
  putReply?: () => Response;
  deletes?: string[];
}

function stubBackend({
  repos = [
    {
      name: "acme/app",
      projects: [
        { name: "web", root: "web" },
        { name: "api", root: "api" },
      ],
    },
    { name: "demo/shop", projects: [{ name: "default", root: "." }] },
  ],
  assignments = [anAssignment(), anAssignment({ repo: "demo/shop" })],
  trackers = [aTracker()],
  putReply,
  deletes = [],
}: Backend = {}) {
  const puts: Array<{ url: string; body: unknown }> = [];
  vi.stubGlobal(
    "fetch",
    vi.fn((url: string, init?: RequestInit) => {
      const method = init?.method ?? "GET";
      if (url.startsWith("/api/admin/repos/assignment?") && method === "PUT") {
        puts.push({ url, body: JSON.parse(String(init?.body)) });
        if (putReply) return Promise.resolve(putReply());
        return Promise.resolve(jsonResponse(200, anAssignment()));
      }
      if (url === "/api/admin/repos" && method === "GET") {
        return Promise.resolve(
          jsonResponse(200, { items: assignments, total: assignments.length }),
        );
      }
      if (url === "/api/admin/trackers" && method === "GET") {
        return Promise.resolve(jsonResponse(200, { items: trackers, total: trackers.length }));
      }
      if (url === "/api/repos" && method === "GET") {
        return Promise.resolve(jsonResponse(200, repos));
      }
      if (url.startsWith("/api/repos?") && method === "DELETE") {
        deletes.push(url);
        return Promise.resolve(jsonResponse(200, { repo: "acme/app", deleted: {} }));
      }
      if (url.startsWith("/api/repos/projects/") && method === "DELETE") {
        deletes.push(url);
        return Promise.resolve(jsonResponse(200, { repo: "acme/app", deleted: {} }));
      }
      return unmatched(url);
    }),
  );
  return { puts, deletes };
}

describe("ReposPage", () => {
  it("lists repos and projects, and deletes them only after typing the name", async () => {
    const user = userEvent.setup();
    const { deletes } = stubBackend();
    render(<ReposPage />);
    await screen.findAllByText("acme/app");
    expect(screen.getAllByText("demo/shop")[0]).toBeInTheDocument();

    // Project delete: type the full Repo path and project.
    const appRow = screen
      .getAllByRole("listitem")
      .find((li) => li.textContent?.startsWith("acme/app"))!;
    await user.click(within(appRow).getAllByRole("button", { name: "Delete project" })[0]!);
    let dialog = screen.getByRole("dialog", { name: "Delete project acme/app / web" });
    const confirm = within(dialog).getByRole("button", { name: "Delete" });
    expect(confirm).toBeDisabled();
    await user.type(within(dialog).getByLabelText("Type acme/app/web to confirm"), "acme/app/web");
    await user.click(confirm);
    await vi.waitFor(() => expect(deletes).toEqual(["/api/repos/projects/web?repo=acme%2Fapp"]));

    // Repo delete: type the full Repo path.
    const shopRow = screen
      .getAllByRole("listitem")
      .find((li) => li.textContent?.startsWith("demo/shop"))!;
    await user.click(within(shopRow).getByRole("button", { name: "Delete repo" }));
    dialog = screen.getByRole("dialog", { name: "Delete repo demo/shop" });
    expect(dialog).toHaveTextContent("This cannot be undone");
    await user.type(within(dialog).getByLabelText("Type demo/shop to confirm"), "demo/shop");
    await user.click(within(dialog).getByRole("button", { name: "Delete" }));
    await vi.waitFor(() =>
      expect(deletes).toEqual([
        "/api/repos/projects/web?repo=acme%2Fapp",
        "/api/repos?repo=demo%2Fshop",
      ]),
    );
  });

  it("encodes a nested Repo name in the delete query", async () => {
    const user = userEvent.setup();
    const { deletes } = stubBackend({
      repos: [{ name: "group/sub/app", projects: [] }],
      assignments: [
        anAssignment({
          repo: "group/sub/app",
          effective_destination: "group/sub/app",
        }),
      ],
    });
    render(<ReposPage />);
    await screen.findAllByText("group/sub/app");
    const row = screen
      .getAllByRole("listitem")
      .find((li) => li.textContent?.startsWith("group/sub/app"))!;
    await user.click(within(row).getByRole("button", { name: "Delete repo" }));
    const dialog = screen.getByRole("dialog", { name: "Delete repo group/sub/app" });
    await user.type(
      within(dialog).getByLabelText("Type group/sub/app to confirm"),
      "group/sub/app",
    );
    await user.click(within(dialog).getByRole("button", { name: "Delete" }));
    await vi.waitFor(() => expect(deletes).toEqual(["/api/repos?repo=group%2Fsub%2Fapp"]));
  });

  it("shows each Repo's choice, effective Tracker and Destination, and plugin notice", async () => {
    const trackers = [
      aTracker(),
      aTracker({
        id: 2,
        name: "Jira plugin",
        kind: "plugin",
        address: "https://jira.example",
        is_default: false,
        default_destination: null,
      }),
      aTracker({
        id: 3,
        name: "team GitLab",
        kind: "gitlab",
        is_default: false,
        enabled: false,
      }),
    ];
    stubBackend({
      repos: [
        { name: "acme/app", projects: [] },
        { name: "acme/plugin", projects: [] },
        { name: "acme/none", projects: [] },
        { name: "acme/override", projects: [] },
        { name: "acme/missing", projects: [] },
        { name: "acme/unknown", projects: [] },
      ],
      assignments: [
        anAssignment(),
        anAssignment({
          repo: "acme/plugin",
          use_default_tracker: false,
          tracker_id: 2,
          tracker_name: "Jira plugin",
          effective_tracker_id: 2,
          effective_tracker_name: "Jira plugin",
          effective_tracker_kind: "plugin",
          destination: null,
          effective_destination: null,
        }),
        anAssignment({
          repo: "acme/none",
          use_default_tracker: false,
          effective_tracker_id: null,
          effective_tracker_name: null,
          effective_tracker_kind: null,
          effective_destination: null,
        }),
        anAssignment({
          repo: "acme/override",
          use_default_tracker: false,
          tracker_id: 3,
          tracker_name: "team GitLab",
          effective_tracker_id: 3,
          effective_tracker_name: "team GitLab",
          effective_tracker_kind: "gitlab",
          destination: "group/triage",
          effective_destination: "group/triage",
        }),
        anAssignment({
          repo: "acme/missing",
          use_default_tracker: false,
          tracker_id: 4,
          tracker_name: null,
          effective_tracker_id: 4,
          effective_tracker_name: "Fallback Name",
          effective_tracker_kind: "gitlab",
        }),
        anAssignment({
          repo: "acme/unknown",
          use_default_tracker: false,
          tracker_id: 5,
          tracker_name: null,
          effective_tracker_id: null,
          effective_tracker_name: null,
          effective_tracker_kind: null,
          effective_destination: null,
        }),
      ],
      trackers,
    });
    render(<ReposPage />);
    await screen.findByText("acme/plugin");
    const appRow = screen.getAllByText("acme/app").map((n) => n.closest("li") ?? n)[0]!;
    expect(appRow).toHaveTextContent("Default Tracker");
    expect(appRow).toHaveTextContent("Tracker in use");
    expect(appRow).toHaveTextContent("main GitHub (GitHub)");
    expect(appRow).toHaveTextContent("Destination in use");
    expect(appRow).toHaveTextContent("acme/app");
    expect(screen.queryByText(/No default Tracker/)).toBeNull();

    const pluginRow = screen.getAllByText("acme/plugin")[0]!.closest("li")!;
    expect(pluginRow).toHaveTextContent("Jira plugin (plugin)");
    expect(pluginRow).toHaveTextContent(
      "This plugin Tracker needs a Destination for this Repo, and resolves to none.",
    );

    const noneRow = screen.getAllByText("acme/none")[0]!.closest("li")!;
    expect(noneRow).toHaveTextContent("No Tracker");
    expect(noneRow).toHaveTextContent("No Tracker resolves for this Repo, so nothing is filed.");
    expect(noneRow).not.toHaveTextContent("Tracker in use");
    expect(noneRow).not.toHaveTextContent("Destination override");
    expect(noneRow).not.toHaveTextContent("Destination in use");

    const overrideRow = screen.getAllByText("acme/override")[0]!.closest("li")!;
    expect(overrideRow).toHaveTextContent("Named Tracker: team GitLab");
    expect(overrideRow).toHaveTextContent("team GitLab (GitLab) — disabled");
    expect(overrideRow).toHaveTextContent("group/triage");

    const missingRow = screen.getAllByText("acme/missing")[0]!.closest("li")!;
    expect(missingRow).toHaveTextContent("Named Tracker: Fallback Name");
    const unknownRow = screen.getAllByText("acme/unknown")[0]!.closest("li")!;
    expect(unknownRow).toHaveTextContent("Named Tracker: #5");
    expect(unknownRow).toHaveTextContent("No Tracker resolves for this Repo");
  });

  it("saves one Repo's assigned Tracker and Destination", async () => {
    const user = userEvent.setup();
    const trackers = [
      aTracker(),
      aTracker({
        id: 2,
        name: "team GitLab",
        kind: "gitlab",
        is_default: false,
        default_destination: "group/default",
      }),
    ];
    const { puts } = stubBackend({ trackers });
    render(<ReposPage />);
    await screen.findAllByText("acme/app");
    const appRow = screen.getAllByText("acme/app")[0]!.closest("li")!;
    await user.click(within(appRow).getByRole("button", { name: "Edit assignment for acme/app" }));
    const dialog = screen.getByRole("dialog", { name: "Edit assignment for acme/app" });
    const select = within(dialog).getByLabelText("Tracker");
    expect(select).toHaveValue("default");
    expect(within(dialog).getByLabelText("Destination override")).toHaveValue("");
    await user.selectOptions(select, "tracker:2");
    expect(within(dialog).getByText(/Using team GitLab \(GitLab\)/)).toBeInTheDocument();
    await user.type(within(dialog).getByLabelText("Destination override"), "team/triage");
    await user.click(within(dialog).getByRole("button", { name: "Save assignment" }));
    await vi.waitFor(() => expect(puts).toHaveLength(1));
    expect(puts[0].url).toBe("/api/admin/repos/assignment?repo=acme%2Fapp");
    expect(puts[0].body).toEqual({
      use_default_tracker: false,
      tracker_id: 2,
      destination: "team/triage",
      forge_kind: null,
      forge_address: null,
      clear_upload_forge: false,
    });
    await vi.waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("supports choosing no Tracker and clearing a Destination override", async () => {
    const user = userEvent.setup();
    const trackers = [
      aTracker({ is_default: false }),
      aTracker({ id: 2, name: "other", is_default: false, enabled: false }),
    ];
    const { puts } = stubBackend({
      repos: [
        { name: "acme/app", projects: [] },
        { name: "demo/shop", projects: [] },
        { name: "acme/none", projects: [] },
      ],
      trackers,
      assignments: [
        anAssignment({
          use_default_tracker: false,
          tracker_id: 2,
          tracker_name: "other",
          destination: "owner/old",
          effective_destination: "owner/old",
        }),
        anAssignment({ repo: "demo/shop" }),
        anAssignment({
          repo: "acme/none",
          use_default_tracker: false,
          tracker_id: null,
          effective_tracker_id: null,
          effective_tracker_name: null,
          effective_tracker_kind: null,
          effective_destination: null,
        }),
      ],
    });
    render(<ReposPage />);
    await screen.findAllByText("acme/app");
    expect(screen.getByRole("status")).toHaveTextContent(
      "No default Tracker. Repos that use the default file no issues.",
    );
    // A named choice that is not in the list, and a Repo with no Tracker.
    const noneRow = screen.getAllByText("acme/none")[0]!.closest("li")!;
    await user.click(within(noneRow).getByRole("button", { name: /Edit assignment/ }));
    const noneDialog = screen.getByRole("dialog", { name: "Edit assignment for acme/none" });
    expect(within(noneDialog).getByLabelText("Tracker")).toHaveValue("none");
    await user.click(within(noneDialog).getByRole("button", { name: "Cancel" }));
    const appRow = screen.getAllByText("acme/app")[0]!.closest("li")!;
    await user.click(within(appRow).getByRole("button", { name: /Edit assignment/ }));
    const dialog = screen.getByRole("dialog", { name: "Edit assignment for acme/app" });
    expect(
      within(dialog).getByRole("option", { name: /other \(GitHub\) — disabled/ }),
    ).toBeInTheDocument();
    await user.selectOptions(within(dialog).getByLabelText("Tracker"), "none");
    expect(within(dialog).getByText("No Tracker: nothing is filed for this Repo.")).toBeVisible();
    await user.clear(within(dialog).getByLabelText("Destination override"));
    await user.click(within(dialog).getByRole("button", { name: "Save assignment" }));
    await vi.waitFor(() => expect(puts).toHaveLength(1));
    expect(puts[0].body).toEqual({
      use_default_tracker: false,
      tracker_id: null,
      destination: null,
      forge_kind: null,
      forge_address: null,
      clear_upload_forge: false,
    });

    // The default choice when no default exists says so.
    await screen.findAllByText("acme/app");
    const shopRow = screen.getAllByText("demo/shop")[0]!.closest("li")!;
    await user.click(within(shopRow).getByRole("button", { name: /Edit assignment/ }));
    const shopDialog = screen.getByRole("dialog", { name: "Edit assignment for demo/shop" });
    expect(
      within(shopDialog).getByText(
        "No default Tracker is set; this Repo files nothing until one is chosen.",
      ),
    ).toBeVisible();
  });

  it("shows the newest upload Forge and where the effective Forge comes from", async () => {
    const rows = [
      {
        repo: "acme/upload",
        upload_forge_kind: "gitlab" as const,
        upload_forge_address: "https://gitlab.example",
        effective_forge_source: "upload" as const,
        effective_forge_kind: "gitlab" as const,
        effective_forge_address: "https://gitlab.example",
      },
      {
        repo: "acme/manual",
        upload_forge_kind: "gitlab" as const,
        upload_forge_address: "https://gitlab.example",
        effective_forge_source: "manual" as const,
        effective_forge_kind: "github" as const,
        effective_forge_address: "https://github.com",
      },
      {
        repo: "acme/tracker",
        upload_forge_kind: null,
        upload_forge_address: null,
        effective_forge_source: "tracker" as const,
        effective_forge_kind: "forgejo" as const,
        effective_forge_address: "https://codeberg.org",
      },
      {
        repo: "acme/pipeline",
        upload_forge_kind: null,
        upload_forge_address: null,
        effective_forge_source: "pipeline" as const,
        effective_forge_kind: "github" as const,
        effective_forge_address: "https://github.com",
      },
    ];
    stubBackend({
      repos: rows.map((row) => ({ name: row.repo, projects: [] })),
      assignments: rows.map((row) =>
        anAssignment({
          repo: row.repo,
          upload_forge_kind: row.upload_forge_kind,
          upload_forge_address: row.upload_forge_address,
          effective_forge_source: row.effective_forge_source,
          effective_forge_kind: row.effective_forge_kind,
          effective_forge_address: row.effective_forge_address,
          effective_destination: row.repo,
        }),
      ),
    });
    render(<ReposPage />);
    await screen.findAllByText("acme/upload");
    const expectations = [
      [
        "acme/upload",
        "GitLab at https://gitlab.example",
        "Open on GitLab at https://gitlab.example (from the latest JUnit upload)",
      ],
      [
        "acme/manual",
        "GitLab at https://gitlab.example",
        "Open on GitHub at https://github.com (set on this Repo)",
      ],
      ["acme/tracker", "none", "Open on Forgejo at https://codeberg.org (from the Repo's Tracker)"],
      [
        "acme/pipeline",
        "none",
        "Open on GitHub at https://github.com (from a GitHub Actions Pipeline)",
      ],
    ];
    for (const [repo, upload, source] of expectations) {
      const item = screen.getAllByText(repo!)[0]!.closest("li")!;
      const terms = within(item).getAllByRole("term");
      const uploadTerm = terms.find((term) => term.textContent === "Upload Forge")!;
      expect(uploadTerm.nextElementSibling).toHaveTextContent(upload!);
      expect(item).toHaveTextContent(source!);
    }
  });

  it("keeps a manual Forge when saving a Destination and shows the effective Forge", async () => {
    const user = userEvent.setup();
    const { puts } = stubBackend({
      assignments: [
        anAssignment({
          tracker_id: 1,
          tracker_name: "main GitHub",
          forge_kind: "gitlab",
          forge_address: "https://gitlab.example",
          effective_forge_kind: "gitlab",
          effective_forge_address: "https://gitlab.example",
          effective_destination: "group/sub/app",
        }),
      ],
    });
    render(<ReposPage />);
    const row = (await screen.findAllByText("acme/app"))[0]!.closest("li")!;
    expect(row).toHaveTextContent("Open on GitLab at https://gitlab.example");
    await user.click(within(row).getByRole("button", { name: "Edit assignment for acme/app" }));
    const dialog = screen.getByRole("dialog", { name: "Edit assignment for acme/app" });
    expect(within(dialog).getByLabelText("Source forge")).toHaveValue("gitlab");
    expect(within(dialog).getByLabelText("Forge address")).toHaveValue("https://gitlab.example");
    await user.type(within(dialog).getByLabelText("Destination override"), "group/triage");
    await user.click(within(dialog).getByRole("button", { name: "Save assignment" }));
    await vi.waitFor(() => expect(puts).toHaveLength(1));
    expect(puts[0].body).toEqual({
      use_default_tracker: true,
      tracker_id: null,
      destination: "group/triage",
      forge_kind: "gitlab",
      forge_address: "https://gitlab.example",
      clear_upload_forge: false,
    });
  });

  it("shows the legacy Forge address and clears the manual Forge with Automatic", async () => {
    const user = userEvent.setup();
    const { puts } = stubBackend({
      assignments: [
        anAssignment({
          forge_kind: "github",
          forge_address: "https://github.com",
          effective_forge_kind: "github",
          effective_forge_address: "https://github.com",
        }),
      ],
    });
    render(<ReposPage />);
    const row = (await screen.findAllByText("acme/app"))[0]!.closest("li")!;
    expect(row).toHaveTextContent("Open on GitHub at https://github.com");
    await user.click(within(row).getByRole("button", { name: "Edit assignment for acme/app" }));
    const dialog = screen.getByRole("dialog", { name: "Edit assignment for acme/app" });
    expect(within(dialog).getByLabelText("Source forge")).toHaveValue("github");
    expect(within(dialog).getByLabelText("Forge address")).toHaveValue("https://github.com");
    await user.selectOptions(within(dialog).getByLabelText("Source forge"), "automatic");
    expect(within(dialog).queryByLabelText("Forge address")).toBeNull();
    await user.click(within(dialog).getByRole("button", { name: "Save assignment" }));
    await vi.waitFor(() => expect(puts).toHaveLength(1));
    expect(puts[0].body).toEqual({
      use_default_tracker: true,
      tracker_id: null,
      destination: null,
      forge_kind: null,
      forge_address: null,
      clear_upload_forge: false,
    });
  });

  it("saves a newly chosen Forge kind and address", async () => {
    const user = userEvent.setup();
    const { puts } = stubBackend();
    render(<ReposPage />);
    const row = (await screen.findAllByText("acme/app"))[0]!.closest("li")!;
    expect(row).toHaveTextContent("No known Forge, so no source links.");
    await user.click(within(row).getByRole("button", { name: "Edit assignment for acme/app" }));
    const dialog = screen.getByRole("dialog", { name: "Edit assignment for acme/app" });
    expect(within(dialog).getByLabelText("Source forge")).toHaveValue("automatic");
    expect(within(dialog).queryByLabelText("Forge address")).toBeNull();
    await user.selectOptions(within(dialog).getByLabelText("Source forge"), "forgejo");
    expect(within(dialog).getByLabelText("Forge address")).toHaveValue("https://codeberg.org");
    await user.click(within(dialog).getByRole("button", { name: "Save assignment" }));
    await vi.waitFor(() => expect(puts).toHaveLength(1));
    expect(puts[0].body).toEqual({
      use_default_tracker: true,
      tracker_id: null,
      destination: null,
      forge_kind: "forgejo",
      forge_address: "https://codeberg.org",
      clear_upload_forge: false,
    });
  });

  it("says when no source link can be built from the Repo's Forge", async () => {
    const invalid =
      "No source links: the Forge address is not an absolute http or https web address.";
    const rows = [
      {
        repo: "group/sub/app",
        kind: "github" as const,
        address: "https://github.com",
        expected:
          "No source links: GitHub and Forgejo Repos have two path parts. Choose GitLab or Automatic.",
      },
      {
        repo: "group/sub/forgejo",
        kind: "forgejo" as const,
        address: "https://codeberg.org",
        expected:
          "No source links: GitHub and Forgejo Repos have two path parts. Choose GitLab or Automatic.",
      },
      {
        repo: "group/sub/gitlab",
        kind: "gitlab" as const,
        address: "https://gitlab.com",
        expected: "Open on GitLab at https://gitlab.com",
      },
      {
        repo: "acme/plain",
        kind: "github" as const,
        address: "http://github.com",
        expected: "Open on GitHub at http://github.com",
      },
      {
        repo: "acme/bare",
        kind: "github" as const,
        address: "github.com",
        expected: invalid,
      },
      {
        repo: "acme/ftp",
        kind: "github" as const,
        address: "ftp://github.com",
        expected: invalid,
      },
      {
        repo: "acme/user",
        kind: "github" as const,
        address: "https://user@github.com",
        expected: invalid,
      },
      {
        repo: "acme/pass",
        kind: "github" as const,
        address: "https://:secret@github.com",
        expected: invalid,
      },
      {
        repo: "acme/query",
        kind: "github" as const,
        address: "https://github.com/?q=1",
        expected: invalid,
      },
      {
        repo: "acme/fragment",
        kind: "github" as const,
        address: "https://github.com/#top",
        expected: invalid,
      },
    ];
    stubBackend({
      repos: rows.map((row) => ({ name: row.repo, projects: [] })),
      assignments: rows.map((row) =>
        anAssignment({
          repo: row.repo,
          effective_forge_kind: row.kind,
          effective_forge_address: row.address,
          effective_destination: row.repo,
        }),
      ),
    });
    render(<ReposPage />);
    await screen.findAllByText(rows[0]!.repo);
    for (const row of rows) {
      const item = screen.getAllByText(row.repo)[0]!.closest("li")!;
      expect(item).toHaveTextContent(row.expected);
    }
  });

  it("sets the Forge address placeholder when the Forge kind changes and keeps a custom address", async () => {
    const user = userEvent.setup();
    const { puts } = stubBackend();
    render(<ReposPage />);
    const row = (await screen.findAllByText("acme/app"))[0]!.closest("li")!;
    await user.click(within(row).getByRole("button", { name: "Edit assignment for acme/app" }));
    const dialog = screen.getByRole("dialog", { name: "Edit assignment for acme/app" });
    expect(
      within(dialog).getByText(
        "Use the Repo's Tracker when it is a Forge, or github.com when a Pipeline report names the github provider.",
      ),
    ).toBeInTheDocument();
    await user.selectOptions(within(dialog).getByLabelText("Source forge"), "gitlab");
    expect(within(dialog).getByLabelText("Forge address")).toHaveValue("https://gitlab.com");
    await user.selectOptions(within(dialog).getByLabelText("Source forge"), "forgejo");
    expect(within(dialog).getByLabelText("Forge address")).toHaveValue("https://codeberg.org");
    const address = within(dialog).getByLabelText("Forge address");
    await user.clear(address);
    await user.type(address, "https://git.example");
    await user.selectOptions(within(dialog).getByLabelText("Source forge"), "github");
    expect(within(dialog).getByLabelText("Forge address")).toHaveValue("https://git.example");
    await user.click(within(dialog).getByRole("button", { name: "Save assignment" }));
    await vi.waitFor(() => expect(puts).toHaveLength(1));
    expect(puts[0]!.body).toEqual({
      use_default_tracker: true,
      tracker_id: null,
      destination: null,
      forge_kind: "github",
      forge_address: "https://git.example",
      clear_upload_forge: false,
    });
  });

  it("blocks a plugin Tracker that has no Destination and shows the validation error", async () => {
    const user = userEvent.setup();
    const trackers = [
      aTracker(),
      aTracker({
        id: 2,
        name: "Jira plugin",
        kind: "plugin",
        is_default: false,
        default_destination: null,
      }),
    ];
    const { puts } = stubBackend({
      trackers,
      assignments: [anAssignment(), anAssignment({ repo: "demo/shop" })],
    });
    render(<ReposPage />);
    await screen.findAllByText("acme/app");
    const appRow = screen.getAllByText("acme/app")[0]!.closest("li")!;
    await user.click(within(appRow).getByRole("button", { name: /Edit assignment/ }));
    const dialog = screen.getByRole("dialog", { name: "Edit assignment for acme/app" });
    await user.selectOptions(within(dialog).getByLabelText("Tracker"), "tracker:2");
    expect(
      within(dialog).getByText(
        "This plugin Tracker needs a Destination for this Repo. Enter one, or set a default Destination on the Tracker.",
      ),
    ).toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: "Save assignment" }));
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(
      "This plugin Tracker needs a Destination for this Repo.",
    );
    expect(puts).toEqual([]);

    await user.type(within(dialog).getByLabelText("Destination override"), "QA");
    expect(within(dialog).queryByText(/needs a Destination for this Repo/)).toBeNull();
    await user.click(within(dialog).getByRole("button", { name: "Save assignment" }));
    await vi.waitFor(() => expect(puts).toHaveLength(1));
    expect(puts[0].body).toEqual({
      use_default_tracker: false,
      tracker_id: 2,
      destination: "QA",
      forge_kind: null,
      forge_address: null,
      clear_upload_forge: false,
    });
  });

  it("clears the upload Forge and says the next upload sets it again", async () => {
    const user = userEvent.setup();
    const { puts } = stubBackend({
      assignments: [
        anAssignment({
          upload_forge_kind: "gitlab",
          upload_forge_address: "https://gitlab.example",
          effective_forge_source: "upload",
          effective_forge_kind: "gitlab",
          effective_forge_address: "https://gitlab.example",
        }),
      ],
    });
    render(<ReposPage />);
    const row = (await screen.findAllByText("acme/app"))[0]!.closest("li")!;
    expect(row).toHaveTextContent("GitLab at https://gitlab.example");
    await user.click(within(row).getByRole("button", { name: "Edit assignment for acme/app" }));
    const dialog = screen.getByRole("dialog", { name: "Edit assignment for acme/app" });
    expect(within(dialog).getByText("Upload Forge")).toBeInTheDocument();
    expect(
      within(dialog).getByText("The next JUnit upload that names a Forge sets it again."),
    ).toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: "Clear upload Forge" }));
    expect(
      within(dialog).getByText(
        "The upload Forge is cleared when you save. The next JUnit upload that names a Forge sets it again.",
      ),
    ).toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: "Save assignment" }));
    await vi.waitFor(() => expect(puts).toHaveLength(1));
    expect(puts[0]!.body).toEqual({
      use_default_tracker: true,
      tracker_id: null,
      destination: null,
      forge_kind: null,
      forge_address: null,
      clear_upload_forge: true,
    });
  });

  it("shows a readable API refusal in the assignment dialog", async () => {
    const user = userEvent.setup();
    stubBackend({
      putReply: () =>
        jsonResponse(422, {
          detail: [
            {
              type: "value_error",
              loc: ["body", "destination"],
              msg: "destination must be 1 to 255 characters",
            },
          ],
        }),
    });
    render(<ReposPage />);
    await screen.findAllByText("acme/app");
    const appRow = screen.getAllByText("acme/app")[0]!.closest("li")!;
    await user.click(within(appRow).getByRole("button", { name: /Edit assignment/ }));
    const dialog = screen.getByRole("dialog", { name: "Edit assignment for acme/app" });
    await user.click(within(dialog).getByRole("button", { name: "Save assignment" }));
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(
      "body.destination: destination must be 1 to 255 characters",
    );
    expect(dialog).toBeInTheDocument();
  });

  it("does not show the no-default hint when no Tracker exists at all", async () => {
    stubBackend({
      trackers: [],
      assignments: [
        anAssignment({
          use_default_tracker: false,
          effective_tracker_id: null,
          effective_tracker_name: null,
          effective_tracker_kind: null,
          effective_destination: null,
        }),
      ],
    });
    render(<ReposPage />);
    await screen.findAllByText("acme/app");
    expect(screen.queryByText(/No default Tracker/)).toBeNull();
  });

  it("shows a load failure and closes the assignment dialog without saving", async () => {
    const user = userEvent.setup();
    vi.stubGlobal(
      "fetch",
      vi.fn(() => Promise.reject(new Error("offline"))),
    );
    render(<ReposPage />);
    expect(await screen.findByRole("alert")).toHaveTextContent("offline");
    cleanup();
    vi.unstubAllGlobals();
    stubBackend();
    render(<ReposPage />);
    await screen.findAllByText("acme/app");
    const appRow = screen.getAllByText("acme/app")[0]!.closest("li")!;
    await user.click(within(appRow).getByRole("button", { name: /Edit assignment/ }));
    const dialog = screen.getByRole("dialog", { name: "Edit assignment for acme/app" });
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(dialog).not.toBeInTheDocument();
  });
});
