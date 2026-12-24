// /admin/trackers: the health list, create/edit, the separate credential save,
// Test connection, disable/enable and the delete confirmation with its counts.
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { TrackersPage } from "./TrackersPage";
import { jsonResponse } from "../../test/authStub";
import { deleteTracker, type RepoAssignment, type TrackerInfo } from "../adminApi";

afterEach(() => vi.unstubAllGlobals());

const aTracker = (overrides: Partial<TrackerInfo> = {}): TrackerInfo => ({
  id: 1,
  name: "github.com",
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
  last_success_at: "2026-07-21T09:00:00Z",
  last_error_at: null,
  last_error: null,
  ...overrides,
});

interface Call {
  url: string;
  init?: RequestInit;
}

interface FakeServer {
  trackers: TrackerInfo[];
  assignments: RepoAssignment[];
  calls: Call[];
}

function fakeServer(
  trackers: TrackerInfo[],
  assignments: RepoAssignment[] = [],
  override?: (
    method: string,
    url: string,
    path: string,
    init: RequestInit | undefined,
    state: FakeServer,
  ) => Response | undefined,
): FakeServer {
  const state: FakeServer = { trackers, assignments, calls: [] };
  vi.stubGlobal(
    "fetch",
    vi.fn((url: string, init?: RequestInit) => {
      const method = init?.method ?? "GET";
      const path = url.split("?")[0]!;
      state.calls.push({ url, init });
      const custom = override?.(method, url, path, init, state);
      if (custom) return Promise.resolve(custom);
      const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : null;
      if (path === "/api/admin/trackers" && method === "GET") {
        return Promise.resolve(
          jsonResponse(200, { items: state.trackers, total: state.trackers.length }),
        );
      }
      if (path === "/api/admin/trackers" && method === "POST" && body) {
        const next: TrackerInfo = {
          id: Math.max(0, ...state.trackers.map((t) => t.id)) + 1,
          name: String(body.name),
          kind: body.kind as TrackerInfo["kind"],
          address: String(body.address),
          issue_label: String(body.issue_label),
          declined_label: String(body.declined_label),
          default_destination: (body.default_destination as string | null) ?? null,
          enabled: body.enabled as boolean,
          is_default: body.is_default as boolean,
          has_credential: false,
          link_count: 0,
          assigned_repos: 0,
          credential_state: "none",
          last_success_at: null,
          last_error_at: null,
          last_error: null,
        };
        state.trackers.push(next);
        return Promise.resolve(jsonResponse(201, next));
      }
      if (path === "/api/admin/repos" && method === "GET") {
        return Promise.resolve(
          jsonResponse(200, { items: state.assignments, total: state.assignments.length }),
        );
      }
      const trackerMatch =
        /^\/api\/admin\/trackers\/(\d+)(?:\/(credential|test|disable|enable))?$/.exec(path);
      if (trackerMatch) {
        const id = Number(trackerMatch[1]);
        const action = trackerMatch[2];
        const tracker = state.trackers.find((t) => t.id === id);
        if (!tracker) return Promise.resolve(jsonResponse(404, { detail: "Tracker not found" }));
        if (action === "credential" && method === "PUT" && body) {
          tracker.has_credential = true;
          tracker.credential_state = "ready";
          return Promise.resolve(jsonResponse(200, tracker));
        }
        if (action === "test" && method === "POST") {
          tracker.last_success_at = "2026-07-22T10:00:00Z";
          return Promise.resolve(jsonResponse(200, { ok: true, detail: "Signed in as ada" }));
        }
        if ((action === "disable" || action === "enable") && method === "POST") {
          tracker.enabled = action === "enable";
          return Promise.resolve(jsonResponse(200, tracker));
        }
        if (!action && method === "DELETE") {
          state.trackers = state.trackers.filter((t) => t.id !== id);
          return Promise.resolve(new Response(null, { status: 204 }));
        }
        if (!action && method === "PATCH" && body) {
          if (body.name != null) tracker.name = String(body.name);
          if (body.kind != null) tracker.kind = body.kind as TrackerInfo["kind"];
          if (body.address != null) tracker.address = String(body.address);
          if (body.issue_label != null) tracker.issue_label = String(body.issue_label);
          if (body.declined_label != null) tracker.declined_label = String(body.declined_label);
          if ("default_destination" in body) {
            tracker.default_destination = body.default_destination as string | null;
          }
          if (body.is_default != null) tracker.is_default = body.is_default as boolean;
          if (body.address != null || body.kind != null) {
            tracker.has_credential = false;
            tracker.credential_state = "none";
          }
          return Promise.resolve(jsonResponse(200, tracker));
        }
      }
      return Promise.resolve(jsonResponse(500, { detail: `unexpected ${method} ${url}` }));
    }),
  );
  return state;
}

const rowOf = (name: string) => {
  const node = screen.getAllByText(name).find((n) => n.closest("li"));
  return node!.closest("li")!;
};

describe("TrackersPage", () => {
  it("lists Trackers with state, default, links, health and the credential notices", async () => {
    fakeServer([
      aTracker({
        link_count: 4,
        default_destination: "acme/triage",
        last_success_at: "2026-07-21T09:00:00Z",
      }),
      aTracker({
        id: 2,
        name: "old GitLab",
        kind: "gitlab",
        address: "https://gitlab.example/group",
        enabled: false,
        is_default: false,
        has_credential: false,
        credential_state: "none",
        last_success_at: null,
        last_error_at: "2026-07-20T08:00:00Z",
        last_error: "HTTP 401 Unauthorized",
        issue_label: "flake",
        declined_label: "wontfix",
      }),
      aTracker({
        id: 3,
        name: "broken",
        is_default: false,
        credential_state: "unreadable",
        last_error_at: "2026-07-19T08:00:00Z",
        last_error: "cannot be read with the current key",
      }),
    ]);
    render(<TrackersPage />);
    await screen.findByText("github.com");
    const first = rowOf("github.com");
    expect(first).toHaveTextContent("GitHub");
    expect(first).toHaveTextContent("Default");
    expect(first).toHaveTextContent("enabled");
    expect(first).toHaveTextContent("acme/triage");
    expect(first).toHaveTextContent("4");
    expect(first).toHaveTextContent("stored");
    expect(first).toHaveTextContent("Jul 21");
    expect(within(first).getByRole("button", { name: "Edit github.com" })).toBeInTheDocument();
    expect(
      within(first).getByRole("button", { name: "Replace credential for github.com" }),
    ).toBeInTheDocument();
    expect(
      within(first).getByRole("button", { name: "Test connection to github.com" }),
    ).toBeInTheDocument();
    expect(within(first).getByRole("button", { name: "Disable github.com" })).toBeInTheDocument();
    expect(within(first).getByRole("button", { name: "Delete github.com" })).toBeInTheDocument();

    const old = rowOf("old GitLab");
    expect(old).toHaveTextContent("disabled");
    expect(old).toHaveTextContent("No credential is stored.");
    expect(old).toHaveTextContent("Last error: HTTP 401 Unauthorized");
    expect(within(old).getByRole("button", { name: "Edit old GitLab" })).toBeInTheDocument();
    expect(
      within(old).getByRole("button", { name: "Set credential for old GitLab" }),
    ).toBeInTheDocument();
    expect(
      within(old).getByRole("button", { name: "Test connection to old GitLab" }),
    ).toBeInTheDocument();
    expect(within(old).getByRole("button", { name: "Enable old GitLab" })).toBeInTheDocument();
    expect(within(old).getByRole("button", { name: "Delete old GitLab" })).toBeInTheDocument();

    const broken = rowOf("broken");
    expect(broken).toHaveTextContent(
      "The stored credential cannot be decrypted. Set the key that sealed it, or enter a new credential.",
    );
    expect(broken).not.toHaveTextContent("Last error:");
  });

  it("says how to begin after an upgrade when the list is empty", async () => {
    fakeServer([]);
    render(<TrackersPage />);
    expect(await screen.findByText(/No Trackers yet/)).toBeInTheDocument();
    expect(screen.getByText(/FLAKERADAR_ENCRYPTION_KEY/)).toBeInTheDocument();
    expect(screen.getByText(/https:\/\/github\.com/)).toBeInTheDocument();
    expect(screen.getByText(/set its credential to your GitHub token/)).toBeInTheDocument();
    expect(screen.getByText(/Your first Tracker becomes the default Tracker/)).toBeInTheDocument();
  });

  it("shows a no-default notice and chooses an existing Tracker as the default", async () => {
    const user = userEvent.setup();
    const server = fakeServer([
      aTracker({ id: 1, name: "one", is_default: false }),
      aTracker({ id: 2, name: "two", is_default: false }),
    ]);
    render(<TrackersPage />);
    await screen.findByText("one");
    expect(screen.getByRole("status")).toHaveTextContent(
      "No default Tracker. Repos that use the default file no issues.",
    );
    await user.click(screen.getByRole("button", { name: "Choose default Tracker" }));
    const dialog = screen.getByRole("dialog", { name: "Choose default Tracker" });
    await user.selectOptions(within(dialog).getByLabelText("Tracker"), "2");
    await user.click(within(dialog).getByRole("button", { name: "Make default" }));
    await vi.waitFor(() =>
      expect(server.calls.filter((c) => c.init?.method === "PATCH")).toHaveLength(1),
    );
    const patch = server.calls.find((c) => c.init?.method === "PATCH")!;
    expect(patch.url).toBe("/api/admin/trackers/2");
    expect(JSON.parse(String(patch.init?.body))).toEqual({ is_default: true });
    await vi.waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(screen.queryByText(/No default Tracker/)).toBeNull();
  });

  it("shows a refusal in the choose-default dialog", async () => {
    const user = userEvent.setup();
    fakeServer([aTracker({ is_default: false })], [], (method, _url, path) => {
      if (method === "PATCH" && path === "/api/admin/trackers/1") {
        return jsonResponse(409, { detail: "cannot choose this default" });
      }
      return undefined;
    });
    render(<TrackersPage />);
    await screen.findByText("github.com");
    await user.click(screen.getByRole("button", { name: "Choose default Tracker" }));
    const dialog = screen.getByRole("dialog", { name: "Choose default Tracker" });
    await user.click(within(dialog).getByRole("button", { name: "Make default" }));
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(
      "cannot choose this default",
    );
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("shows the load failure detail in the banner", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(() => Promise.resolve(jsonResponse(500, { detail: "database is down" }))),
    );
    render(<TrackersPage />);
    expect(await screen.findByRole("alert")).toHaveTextContent("database is down");
    cleanup();
    vi.stubGlobal(
      "fetch",
      vi.fn(() => Promise.reject(new Error("offline"))),
    );
    render(<TrackersPage />);
    expect(await screen.findByRole("alert")).toHaveTextContent("offline");
  });

  it("starts a new Tracker off as default before the list has loaded", async () => {
    const user = userEvent.setup();
    let resolveFetch!: (response: Response) => void;
    vi.stubGlobal(
      "fetch",
      vi.fn(
        () =>
          new Promise<Response>((resolve) => {
            resolveFetch = resolve;
          }),
      ),
    );
    render(<TrackersPage />);
    await user.click(screen.getByRole("button", { name: "Create Tracker" }));
    const dialog = screen.getByRole("dialog", { name: "Create Tracker" });
    expect(within(dialog).getByLabelText("Default Tracker")).not.toBeChecked();
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
    resolveFetch(jsonResponse(200, { items: [], total: 0 }));
    expect(await screen.findByText(/No Trackers yet/)).toBeInTheDocument();
  });

  it("starts a new Tracker off as default when another Tracker is already default", async () => {
    const user = userEvent.setup();
    fakeServer([aTracker({ is_default: true })]);
    render(<TrackersPage />);
    await screen.findByText("github.com");
    await user.click(screen.getByRole("button", { name: "Create Tracker" }));
    const dialog = screen.getByRole("dialog", { name: "Create Tracker" });
    expect(within(dialog).getByLabelText("Default Tracker")).not.toBeChecked();
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("creates a Tracker with defaults, labels and the default toggle", async () => {
    const user = userEvent.setup();
    const server = fakeServer([]);
    render(<TrackersPage />);
    await user.click(await screen.findByRole("button", { name: "Create Tracker" }));
    const dialog = screen.getByRole("dialog", { name: "Create Tracker" });
    expect(document.activeElement).toBe(dialog);
    const kind = within(dialog).getByLabelText("Kind");
    expect(kind).toHaveValue("github");
    expect(within(kind).getAllByRole("option")).toHaveLength(4);
    for (const label of ["GitHub", "GitLab", "Forgejo", "plugin"]) {
      expect(within(kind).getByRole("option", { name: label })).toBeInTheDocument();
    }
    fireEvent.change(kind, { target: { value: "github" } });
    expect(within(dialog).getByLabelText("Issue label")).toHaveValue("flakeradar");
    expect(within(dialog).getByLabelText("Declined label")).toHaveValue("wontfix");
    expect(within(dialog).getByLabelText("Default Destination")).toHaveValue("");
    // No default exists yet, so the first Tracker starts as the default.
    expect(within(dialog).getByLabelText("Default Tracker")).toBeChecked();
    const createButton = within(dialog).getByRole("button", { name: "Create Tracker" });
    expect(createButton).toBeDisabled();
    await user.type(within(dialog).getByLabelText("Name"), "gitlab.example");
    await user.type(within(dialog).getByLabelText("Address"), "https://gitlab.example/");
    await user.type(within(dialog).getByLabelText("Default Destination"), "group/triage");
    expect(createButton).toBeEnabled();
    await user.click(createButton);
    await vi.waitFor(() =>
      expect(server.calls.filter((c) => c.init?.method === "POST")).toHaveLength(1),
    );
    const post = server.calls.find((c) => c.init?.method === "POST")!;
    expect(post.url).toBe("/api/admin/trackers");
    expect(JSON.parse(String(post.init?.body))).toEqual({
      name: "gitlab.example",
      kind: "github",
      address: "https://gitlab.example/",
      issue_label: "flakeradar",
      declined_label: "wontfix",
      default_destination: "group/triage",
      enabled: true,
      is_default: true,
    });
    expect(await screen.findByText("gitlab.example")).toBeInTheDocument();
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("creates a plugin Tracker with the plugin hint", async () => {
    const user = userEvent.setup();
    const server = fakeServer([]);
    render(<TrackersPage />);
    await user.click(await screen.findByRole("button", { name: "Create Tracker" }));
    const dialog = screen.getByRole("dialog", { name: "Create Tracker" });
    const kind = within(dialog).getByLabelText("Kind");
    expect(
      within(dialog).queryByText(/shared Bearer token FlakeRadar sends to the plugin/),
    ).toBeNull();
    await user.selectOptions(kind, "plugin");
    expect(within(dialog).getByLabelText("Address")).toHaveValue("");
    expect(
      within(dialog).getByText(/shared Bearer token FlakeRadar sends to the plugin/),
    ).toBeInTheDocument();
    expect(
      within(dialog).getByText(/declined label is unused because the plugin reports declined/),
    ).toBeInTheDocument();
    await user.type(within(dialog).getByLabelText("Name"), "jira");
    await user.type(within(dialog).getByLabelText("Address"), "https://jira.example");
    await user.click(within(dialog).getByRole("button", { name: "Create Tracker" }));
    await vi.waitFor(() =>
      expect(server.calls.filter((c) => c.init?.method === "POST")).toHaveLength(1),
    );
    const post = server.calls.find((c) => c.init?.method === "POST")!;
    expect(JSON.parse(String(post.init?.body))).toMatchObject({
      name: "jira",
      kind: "plugin",
      address: "https://jira.example",
    });
    expect(await screen.findByText("jira")).toBeInTheDocument();
  });

  it("chooses GitLab and fills its default web address", async () => {
    const user = userEvent.setup();
    const server = fakeServer([]);
    render(<TrackersPage />);
    await user.click(await screen.findByRole("button", { name: "Create Tracker" }));
    const dialog = screen.getByRole("dialog", { name: "Create Tracker" });
    const kind = within(dialog).getByLabelText("Kind");
    await user.selectOptions(kind, "gitlab");
    expect(within(dialog).getByLabelText("Address")).toHaveValue("https://gitlab.com");
    await user.type(within(dialog).getByLabelText("Name"), "gitlab.com");
    await user.click(within(dialog).getByRole("button", { name: "Create Tracker" }));
    await vi.waitFor(() =>
      expect(server.calls.filter((c) => c.init?.method === "POST")).toHaveLength(1),
    );
    const post = server.calls.find((c) => c.init?.method === "POST")!;
    expect(JSON.parse(String(post.init?.body))).toMatchObject({
      name: "gitlab.com",
      kind: "gitlab",
      address: "https://gitlab.com",
    });
  });

  it("offers Forgejo with its Codeberg placeholder and default address", async () => {
    const user = userEvent.setup();
    fakeServer([]);
    render(<TrackersPage />);
    await user.click(await screen.findByRole("button", { name: "Create Tracker" }));
    const dialog = screen.getByRole("dialog", { name: "Create Tracker" });
    const kind = within(dialog).getByLabelText("Kind");
    await user.selectOptions(kind, "forgejo");
    const address = within(dialog).getByLabelText("Address");
    expect(address).toHaveValue("https://codeberg.org");
    expect(address).toHaveAttribute("placeholder", "https://codeberg.org");
  });

  it("keeps a custom address and covers the kind defaults both ways", async () => {
    const user = userEvent.setup();
    fakeServer([]);
    render(<TrackersPage />);
    await user.click(await screen.findByRole("button", { name: "Create Tracker" }));
    const dialog = screen.getByRole("dialog", { name: "Create Tracker" });
    const kind = within(dialog).getByLabelText("Kind");
    const address = within(dialog).getByLabelText("Address");
    await user.selectOptions(kind, "gitlab");
    expect(address).toHaveValue("https://gitlab.com");
    await user.selectOptions(kind, "github");
    expect(address).toHaveValue("https://github.com");
    await user.clear(address);
    await user.type(address, "https://example.com/gitlab");
    await user.selectOptions(kind, "gitlab");
    expect(address).toHaveValue("https://example.com/gitlab");
    fireEvent.change(kind, { target: { value: "forgejo" } });
    expect(address).toHaveValue("https://example.com/gitlab");
    expect(address).toHaveAttribute("placeholder", "https://codeberg.org");
  });

  it("shows a readable creation refusal and keeps the dialog open", async () => {
    const user = userEvent.setup();
    fakeServer([], [], (method, _url, path) => {
      if (method === "POST" && path === "/api/admin/trackers") {
        return jsonResponse(422, {
          detail: [
            {
              type: "value_error",
              loc: ["body", "address"],
              msg: "address must be an absolute http or https URL",
            },
          ],
        });
      }
      return undefined;
    });
    render(<TrackersPage />);
    await user.click(await screen.findByRole("button", { name: "Create Tracker" }));
    const dialog = screen.getByRole("dialog", { name: "Create Tracker" });
    await user.type(within(dialog).getByLabelText("Name"), "gh");
    await user.type(within(dialog).getByLabelText("Address"), "github.com");
    await user.click(within(dialog).getByRole("button", { name: "Create Tracker" }));
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(
      "body.address: address must be an absolute http or https URL",
    );
    expect(dialog).toBeInTheDocument();
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("edits only the fields that changed, including clearing the Destination and default", async () => {
    const user = userEvent.setup();
    const server = fakeServer([aTracker({ default_destination: "acme/triage", is_default: true })]);
    render(<TrackersPage />);
    await screen.findByText("github.com");
    await user.click(within(rowOf("github.com")).getByRole("button", { name: "Edit github.com" }));
    const dialog = screen.getByRole("dialog", { name: "Edit github.com" });
    const save = within(dialog).getByRole("button", { name: "Save" });
    expect(save).toBeDisabled();
    // A trailing slash is normalized away, so nothing changed.
    await user.type(within(dialog).getByLabelText("Address"), "/");
    expect(save).toBeDisabled();
    await user.clear(within(dialog).getByLabelText("Name"));
    await user.type(within(dialog).getByLabelText("Name"), "main GitHub");
    await user.clear(within(dialog).getByLabelText("Issue label"));
    await user.type(within(dialog).getByLabelText("Issue label"), "flake");
    await user.clear(within(dialog).getByLabelText("Declined label"));
    await user.type(within(dialog).getByLabelText("Declined label"), "ignored");
    await user.clear(within(dialog).getByLabelText("Default Destination"));
    await user.click(within(dialog).getByLabelText("Default Tracker"));
    await user.click(save);
    await vi.waitFor(() =>
      expect(server.calls.filter((c) => c.init?.method === "PATCH")).toHaveLength(1),
    );
    const patch = server.calls.find((c) => c.init?.method === "PATCH")!;
    expect(patch.url).toBe("/api/admin/trackers/1");
    expect(JSON.parse(String(patch.init?.body))).toEqual({
      name: "main GitHub",
      issue_label: "flake",
      declined_label: "ignored",
      default_destination: null,
      is_default: false,
    });
    expect(await screen.findByText("main GitHub")).toBeInTheDocument();
  });

  it("warns before saving a changed address or kind removes the credential", async () => {
    const user = userEvent.setup();
    const server = fakeServer([aTracker({ link_count: 2 })]);
    render(<TrackersPage />);
    await screen.findByText("github.com");
    await user.click(within(rowOf("github.com")).getByRole("button", { name: "Edit github.com" }));
    const dialog = screen.getByRole("dialog", { name: "Edit github.com" });
    expect(
      within(dialog).getByText(
        "Changing the address or the kind removes the credential. Enter it again.",
      ),
    ).toBeInTheDocument();
    expect(within(dialog).queryByRole("alert")).toBeNull();
    const address = within(dialog).getByLabelText("Address");
    await user.clear(address);
    await user.type(address, "https://github.example");
    expect(
      within(dialog).getByText(
        "Changing the address or the kind removes the credential. Enter it again.",
      ),
    ).toHaveAttribute("role", "alert");
    expect(
      within(dialog).getByLabelText(/Change the address while 2 live Issue links/),
    ).toBeInTheDocument();
    expect(dialog).toHaveTextContent(
      "Existing links are checked on the new address next; ones not found there are cleared.",
    );
    await user.click(within(dialog).getByLabelText(/Change the address while 2 live Issue links/));
    await user.click(within(dialog).getByRole("button", { name: "Save" }));
    await vi.waitFor(() =>
      expect(server.calls.filter((c) => c.init?.method === "PATCH")).toHaveLength(1),
    );
    const patch = server.calls.find((c) => c.init?.method === "PATCH")!;
    expect(patch.url).toBe("/api/admin/trackers/1?confirm=true");
    expect(JSON.parse(String(patch.init?.body))).toEqual({
      address: "https://github.example",
    });
  });

  it("uses the singular live-link wording when one link is kept", async () => {
    const user = userEvent.setup();
    fakeServer([aTracker({ link_count: 1 })]);
    render(<TrackersPage />);
    await screen.findByText("github.com");
    await user.click(within(rowOf("github.com")).getByRole("button", { name: "Edit github.com" }));
    const dialog = screen.getByRole("dialog", { name: "Edit github.com" });
    await user.clear(within(dialog).getByLabelText("Address"));
    await user.type(within(dialog).getByLabelText("Address"), "https://github.example");
    expect(
      within(dialog).getByLabelText(/Change the address while 1 live Issue link /),
    ).toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
  });

  it("does not warn about a credential when the Tracker has none, and shows a 409 refusal", async () => {
    const user = userEvent.setup();
    const server = fakeServer(
      [aTracker({ has_credential: false, credential_state: "none" })],
      [],
      (method, url, path) => {
        if (method === "PATCH" && path === "/api/admin/trackers/1") {
          return jsonResponse(409, { detail: `duplicate name at ${url}` });
        }
        return undefined;
      },
    );
    render(<TrackersPage />);
    await screen.findByText("github.com");
    await user.click(within(rowOf("github.com")).getByRole("button", { name: "Edit github.com" }));
    const dialog = screen.getByRole("dialog", { name: "Edit github.com" });
    expect(
      within(dialog).queryByText(
        "Changing the address or the kind removes the credential. Enter it again.",
      ),
    ).toBeNull();
    await user.clear(within(dialog).getByLabelText("Name"));
    await user.type(within(dialog).getByLabelText("Name"), "taken");
    await user.click(within(dialog).getByRole("button", { name: "Save" }));
    expect(await within(dialog).findByRole("alert")).toHaveTextContent("duplicate name");
    expect(server.calls.filter((c) => c.init?.method === "PATCH")).toHaveLength(1);
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    await user.click(within(rowOf("github.com")).getByRole("button", { name: "Edit github.com" }));
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("deletes without confirm when the caller does not ask to confirm", async () => {
    const calls: Array<{ url: string; init?: RequestInit }> = [];
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string, init?: RequestInit) => {
        calls.push({ url, init });
        return Promise.resolve(new Response(null, { status: 204 }));
      }),
    );
    await deleteTracker(5);
    expect(calls[0]?.url).toBe("/api/admin/trackers/5");
    await deleteTracker(5, true);
    expect(calls[1]?.url).toBe("/api/admin/trackers/5?confirm=true");
  });

  it("sets and replaces a credential without prefilling or showing it, and clears the field", async () => {
    const user = userEvent.setup();
    const server = fakeServer([aTracker({ has_credential: false, credential_state: "none" })]);
    render(<TrackersPage />);
    await screen.findByText("github.com");
    await user.click(
      within(rowOf("github.com")).getByRole("button", { name: "Set credential for github.com" }),
    );
    let dialog = screen.getByRole("dialog", { name: "Set credential for github.com" });
    let input = within(dialog).getByLabelText("Credential");
    expect(input).toHaveValue("");
    expect(input).toHaveAttribute("type", "password");
    expect(input).toHaveAttribute("autocomplete", "new-password");
    expect(input).toHaveAttribute("data-lpignore", "true");
    expect(input).toHaveAttribute("data-1p-ignore", "true");
    expect(input).toHaveAttribute("data-bwignore", "true");
    expect(within(dialog).getByRole("button", { name: "Save credential" })).toBeDisabled();
    await user.type(input, "ghp_secret_value");
    await user.click(within(dialog).getByRole("button", { name: "Save credential" }));
    await vi.waitFor(() =>
      expect(server.calls.filter((c) => c.init?.method === "PUT")).toHaveLength(1),
    );
    const put = server.calls.find((c) => c.init?.method === "PUT")!;
    expect(put.url).toBe("/api/admin/trackers/1/credential");
    expect(JSON.parse(String(put.init?.body))).toEqual({ credential: "ghp_secret_value" });
    await vi.waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(document.body.textContent).not.toContain("ghp_secret_value");
    expect(window.location.href).not.toContain("ghp_secret_value");
    expect(
      within(rowOf("github.com")).getByRole("button", {
        name: "Replace credential for github.com",
      }),
    ).toBeInTheDocument();

    await user.click(
      within(rowOf("github.com")).getByRole("button", {
        name: "Replace credential for github.com",
      }),
    );
    dialog = screen.getByRole("dialog", { name: "Replace credential for github.com" });
    input = within(dialog).getByLabelText("Credential");
    expect(input).toHaveValue("");
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("tests the connection after a credential save", async () => {
    const user = userEvent.setup();
    const server = fakeServer([aTracker()]);
    render(<TrackersPage />);
    await user.click(
      await screen.findByRole("button", { name: "Replace credential for github.com" }),
    );
    const dialog = screen.getByRole("dialog");
    await user.type(within(dialog).getByLabelText("Credential"), "ghp_new");
    await user.click(within(dialog).getByRole("button", { name: "Save credential" }));
    expect(await screen.findByText(/Test connection passed/)).toBeInTheDocument();
    expect(server.calls.filter((c) => c.url === "/api/admin/trackers/1/test")).toHaveLength(1);
  });

  it("does not show a test that fails after a save as a failed save", async () => {
    const user = userEvent.setup();
    fakeServer([aTracker()], [], (method, _url, path) =>
      method === "POST" && path === "/api/admin/trackers/1/test"
        ? jsonResponse(500, { detail: "the test did not run" })
        : undefined,
    );
    render(<TrackersPage />);
    await user.click(
      await screen.findByRole("button", { name: "Replace credential for github.com" }),
    );
    const dialog = screen.getByRole("dialog");
    await user.type(within(dialog).getByLabelText("Credential"), "ghp_new");
    await user.click(within(dialog).getByRole("button", { name: "Save credential" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "github.com: Test connection failed — the test did not run",
    );
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("shows the missing encryption key refusal on credential save", async () => {
    const user = userEvent.setup();
    fakeServer(
      [aTracker({ has_credential: false, credential_state: "none" })],
      [],
      (method, _url, path) => {
        if (method === "PUT" && path === "/api/admin/trackers/1/credential") {
          return jsonResponse(409, {
            detail: "FLAKERADAR_ENCRYPTION_KEY is not set; set it before saving a credential",
          });
        }
        return undefined;
      },
    );
    render(<TrackersPage />);
    await screen.findByText("github.com");
    await user.click(
      within(rowOf("github.com")).getByRole("button", { name: "Set credential for github.com" }),
    );
    const dialog = screen.getByRole("dialog", { name: "Set credential for github.com" });
    await user.type(within(dialog).getByLabelText("Credential"), "token");
    await user.click(within(dialog).getByRole("button", { name: "Save credential" }));
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(
      "FLAKERADAR_ENCRYPTION_KEY is not set",
    );
    expect(dialog).toBeInTheDocument();
  });

  it("tests the connection and shows pass, failure and refusal", async () => {
    const user = userEvent.setup();
    let testCalls = 0;
    const server = fakeServer([aTracker()], [], (method, _url, path) => {
      if (method === "POST" && path === "/api/admin/trackers/1/test") {
        testCalls++;
        if (testCalls === 1) return jsonResponse(200, { ok: true, detail: "Signed in as ada" });
        if (testCalls === 2) return jsonResponse(200, { ok: false, detail: "401 Bad credentials" });
        return jsonResponse(409, { detail: "the stored credential cannot be decrypted" });
      }
      return undefined;
    });
    render(<TrackersPage />);
    await screen.findByText("github.com");
    await user.click(
      within(rowOf("github.com")).getByRole("button", { name: "Test connection to github.com" }),
    );
    expect(await screen.findByRole("status")).toHaveTextContent(
      "github.com: Test connection passed — Signed in as ada",
    );
    expect(server.calls.filter((c) => c.url === "/api/admin/trackers/1/test")).toHaveLength(1);
    await user.click(
      within(rowOf("github.com")).getByRole("button", { name: "Test connection to github.com" }),
    );
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "github.com: Test connection failed — 401 Bad credentials",
    );
    await user.click(
      within(rowOf("github.com")).getByRole("button", { name: "Test connection to github.com" }),
    );
    await vi.waitFor(() =>
      expect(screen.getByRole("alert")).toHaveTextContent(
        "the stored credential cannot be decrypted",
      ),
    );
  });

  it("disables and enables a Tracker, and shows a refusal", async () => {
    const user = userEvent.setup();
    const server = fakeServer([aTracker()], [], (method, _url, path) => {
      if (method === "POST" && path === "/api/admin/trackers/1/disable") {
        return jsonResponse(409, { detail: "cannot disable the last Tracker" });
      }
      return undefined;
    });
    render(<TrackersPage />);
    await screen.findByText("github.com");
    await user.click(
      within(rowOf("github.com")).getByRole("button", { name: "Disable github.com" }),
    );
    expect(await screen.findByRole("alert")).toHaveTextContent("cannot disable the last Tracker");
    expect(server.calls.some((c) => c.url === "/api/admin/trackers/1/disable")).toBe(true);
    cleanup();

    fakeServer([aTracker()]);
    render(<TrackersPage />);
    await screen.findByText("github.com");
    await user.click(
      within(rowOf("github.com")).getByRole("button", { name: "Disable github.com" }),
    );
    await vi.waitFor(() => expect(rowOf("github.com")).toHaveTextContent("disabled"));
    await user.click(
      within(rowOf("github.com")).getByRole("button", { name: "Enable github.com" }),
    );
    await vi.waitFor(() => expect(rowOf("github.com")).toHaveTextContent("enabled"));
  });

  it("confirms a delete with live-link and assigned-Repo counts, then deletes", async () => {
    const user = userEvent.setup();
    const server = fakeServer([aTracker({ link_count: 3, assigned_repos: 2 })]);
    render(<TrackersPage />);
    await screen.findByText("github.com");
    await user.click(
      within(rowOf("github.com")).getByRole("button", { name: "Delete github.com" }),
    );
    const dialog = await screen.findByRole("dialog", { name: "Delete github.com" });
    expect(dialog).toHaveTextContent("3 live Issue links");
    expect(dialog).toHaveTextContent("2 assigned Repos");
    expect(dialog).toHaveTextContent("This is the default Tracker.");
    expect(dialog).toHaveTextContent(
      "Every Repo that uses the default (those with no choice of their own) has no Tracker after the delete and files nothing until you choose another default.",
    );
    expect(dialog).toHaveTextContent("This cannot be undone");
    const confirm = within(dialog).getByRole("button", { name: "Delete Tracker" });
    expect(confirm).toBeDisabled();
    await user.type(within(dialog).getByLabelText("Type github.com to confirm"), "github.com");
    await user.click(confirm);
    await vi.waitFor(() =>
      expect(server.calls.some((c) => c.init?.method === "DELETE")).toBe(true),
    );
    const del = server.calls.find((c) => c.init?.method === "DELETE")!;
    expect(del.url).toBe("/api/admin/trackers/1?confirm=true");
    await vi.waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(await screen.findByText(/No Trackers yet/)).toBeInTheDocument();
  });

  it("uses singular counts and shows a delete refusal", async () => {
    const user = userEvent.setup();
    fakeServer(
      [aTracker({ link_count: 1, assigned_repos: 1, is_default: false })],
      [],
      (method, _url, path) => {
        if (method === "DELETE" && path === "/api/admin/trackers/1") {
          return jsonResponse(409, {
            detail: "Tracker has 1 live links and 1 assigned Repos; pass confirm=true to delete it",
          });
        }
        return undefined;
      },
    );
    render(<TrackersPage />);
    await screen.findByText("github.com");
    await user.click(
      within(rowOf("github.com")).getByRole("button", { name: "Delete github.com" }),
    );
    const dialog = await screen.findByRole("dialog", { name: "Delete github.com" });
    expect(dialog).toHaveTextContent("1 live Issue link");
    expect(dialog).toHaveTextContent("1 assigned Repo");
    expect(dialog).not.toHaveTextContent("This is the default Tracker.");
    await user.type(within(dialog).getByLabelText("Type github.com to confirm"), "github.com");
    await user.click(within(dialog).getByRole("button", { name: "Delete Tracker" }));
    expect(await within(dialog).findByRole("alert")).toHaveTextContent("pass confirm=true");
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("dialog")).toBeNull();
  });
});
