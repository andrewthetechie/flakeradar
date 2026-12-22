// /admin/tokens: the table with statuses, create (secret shown once), the
// overlap choice on rotate, revoke, and the Repos card's typed deletions.
import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ReposCard, TokensPage } from "./TokensPage";
import { jsonResponse, stubAuthFetch } from "../../test/authStub";
import type { ApiToken } from "../adminApi";

afterEach(() => vi.unstubAllGlobals());

function aToken(overrides: Partial<ApiToken> = {}): ApiToken {
  return {
    id: 7,
    name: "ci / acme-app",
    access_level: "write",
    all_repos: false,
    repos: ["acme/app"],
    created_at: "2026-07-01T00:00:00Z",
    created_by: "ada",
    expires_at: "2027-07-01T00:00:00Z",
    revoked_at: null,
    status: "active",
    secrets: [
      {
        id: 11,
        hint: "9f2a",
        created_at: "2026-07-01T00:00:00Z",
        valid_until: null,
        last_used_at: "2026-07-21T06:00:00Z",
      },
    ],
    ...overrides,
  };
}

const listReply = (tokens: ApiToken[]) =>
  jsonResponse(200, { items: tokens, total: tokens.length });

/** An ISO timestamp N days from now, so expiry assertions survive the clock. */
const inDays = (n: number) => new Date(Date.now() + n * 86_400_000).toISOString();

describe("TokensPage", () => {
  it("lists tokens with status, scope, expiry and secret hints", async () => {
    stubAuthFetch([
      [
        "/api/admin/tokens",
        () =>
          listReply([
            aToken(),
            aToken({
              id: 8,
              name: "ro",
              access_level: "read",
              all_repos: true,
              repos: [],
              status: "expiring",
              expires_at: inDays(10),
            }),
            aToken({
              id: 9,
              name: "gone",
              status: "revoked",
              revoked_at: "2026-07-10T00:00:00Z",
              secrets: [],
            }),
            aToken({ id: 10, name: "old", status: "expired" }),
          ]),
      ],
    ]);
    render(<TokensPage />);
    await screen.findByText("ci / acme-app");
    expect(screen.getByText("active")).toBeInTheDocument();
    expect(screen.getByText("expiring")).toBeInTheDocument();
    expect(screen.getByText("revoked")).toBeInTheDocument();
    expect(screen.getByText("expired")).toBeInTheDocument();
    expect(screen.getAllByText("…9f2a").length).toBeGreaterThanOrEqual(1);
    expect(screen.getByText("All repos")).toBeInTheDocument();
    // A revoked token offers no actions.
    const goneRow = screen.getAllByRole("row").find((r) => r.textContent?.includes("gone"));
    expect(within(goneRow!).queryByRole("button", { name: "Rotate" })).toBeNull();
    // An expiring one shows the countdown.
    expect(screen.getByText(/in \d+ days/)).toBeInTheDocument();
  });

  it("creates a token and shows the secret exactly once", async () => {
    const user = userEvent.setup();
    let posted: unknown = null;
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string, init?: RequestInit) => {
        if (url === "/api/admin/tokens" && init?.method === "POST") {
          posted = JSON.parse(String(init.body));
          return Promise.resolve(
            jsonResponse(200, {
              token: { ...aToken(), name: "ci / new" },
              secret: "flkr_secret_shown_once",
            }),
          );
        }
        if (url.startsWith("/api/admin/tokens")) return Promise.resolve(listReply([]));
        return Promise.resolve(jsonResponse(200, []));
      }),
    );
    render(<TokensPage />);
    await user.click(await screen.findByRole("button", { name: "Create token" }));
    const dialog = screen.getByRole("dialog", { name: "Create token" });
    await user.type(within(dialog).getByLabelText("Name"), "ci / new");
    await user.click(within(dialog).getByLabelText(/All repos/));
    await user.type(
      within(dialog).getByLabelText("Repo name to add to the scope"),
      "acme/new{Enter}",
    );
    // The expiry date starts a year out; send it as chosen.
    await user.click(within(dialog).getByRole("button", { name: "Create token" }));
    await vi.waitFor(() => expect(posted).not.toBeNull());
    expect(posted).toMatchObject({
      name: "ci / new",
      access_level: "write",
      all_repos: false,
      repos: ["acme/new"],
    });
    expect(String((posted as { expires_at: string }).expires_at)).toMatch(
      /^\d{4}-\d{2}-\d{2}T00:00:00Z$/,
    );
    const reveal = await screen.findByText(/Secret for .*ci \/ new/);
    expect(reveal).toBeInTheDocument();
    expect(screen.getByText("flkr_secret_shown_once")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "I stored the secret" }));
    await vi.waitFor(() => expect(screen.queryByText(/Secret for/)).toBeNull());
  });

  it("rotates with the chosen overlap and shows the new secret once", async () => {
    const user = userEvent.setup();
    let rotated: unknown = null;
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string, init?: RequestInit) => {
        if (url === "/api/admin/tokens/7/rotate" && init?.method === "POST") {
          rotated = JSON.parse(String(init.body));
          return Promise.resolve(jsonResponse(200, { token: aToken(), secret: "flkr_rotated" }));
        }
        return Promise.resolve(listReply([aToken()]));
      }),
    );
    render(<TokensPage />);
    await screen.findByText("ci / acme-app");
    await user.click(screen.getByRole("button", { name: "Rotate" }));
    const dialog = screen.getByRole("dialog", { name: "Rotate ci / acme-app" });
    await user.click(within(dialog).getByRole("radio", { name: "No overlap" }));
    await user.click(within(dialog).getByRole("button", { name: "Rotate" }));
    await vi.waitFor(() => expect(rotated).toEqual({ overlap_seconds: 0 }));
    expect(await screen.findByText("flkr_rotated")).toBeInTheDocument();
  });

  it("revoke goes through its confirm and announces a refusal", async () => {
    const user = userEvent.setup();
    stubAuthFetch([
      ["/api/admin/tokens/7/revoke", () => jsonResponse(409, { detail: "already revoked" })],
      ["/api/admin/tokens", () => listReply([aToken()])],
    ]);
    render(<TokensPage />);
    await screen.findByText("ci / acme-app");
    await user.click(screen.getByRole("button", { name: "Revoke" }));
    const dialog = screen.getByRole("dialog", { name: "Revoke ci / acme-app" });
    expect(dialog).toHaveTextContent("Revocation is permanent");
    await user.click(within(dialog).getByRole("button", { name: "Revoke token" }));
    await vi.waitFor(() =>
      expect(within(dialog).getByRole("alert")).toHaveTextContent("already revoked"),
    );
    expect(dialog).toBeInTheDocument();
  });
});

describe("ReposCard", () => {
  it("lists repos and projects, and deletes them only after typing the name", async () => {
    const user = userEvent.setup();
    const deletes: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string, init?: RequestInit) => {
        if (init?.method === "DELETE") {
          deletes.push(url);
          return Promise.resolve(jsonResponse(200, { repo: "acme/app", deleted: {} }));
        }
        if (url.startsWith("/api/repos")) {
          return Promise.resolve(
            jsonResponse(200, [
              {
                name: "acme/app",
                projects: [
                  { name: "web", root: "web" },
                  { name: "api", root: "api" },
                ],
              },
              { name: "demo/shop", projects: [{ name: "default", root: "." }] },
            ]),
          );
        }
        return Promise.resolve(jsonResponse(200, { items: [], total: 0 }));
      }),
    );
    render(<ReposCard />);
    await screen.findByText("acme/app");
    expect(screen.getByText("demo/shop")).toBeInTheDocument();

    // Project delete: type owner/name/project.
    await user.click(
      within(screen.getByText("web").closest("li")!).getByRole("button", {
        name: "Delete project",
      }),
    );
    let dialog = screen.getByRole("dialog", { name: "Delete project acme/app / web" });
    const confirm = within(dialog).getByRole("button", { name: "Delete" });
    expect(confirm).toBeDisabled();
    await user.type(within(dialog).getByLabelText("Type acme/app/web to confirm"), "acme/app/web");
    await user.click(confirm);
    await vi.waitFor(() => expect(deletes).toEqual(["/api/repos/acme/app/projects/web"]));

    // Repo delete: type owner/name.
    const shopRow = screen
      .getAllByRole("listitem")
      .find((li) => li.textContent?.startsWith("demo/shop"));
    await user.click(within(shopRow!).getByRole("button", { name: "Delete repo" }));
    dialog = screen.getByRole("dialog", { name: "Delete repo demo/shop" });
    expect(dialog).toHaveTextContent("This cannot be undone");
    await user.type(within(dialog).getByLabelText("Type demo/shop to confirm"), "demo/shop");
    await user.click(within(dialog).getByRole("button", { name: "Delete" }));
    await vi.waitFor(() =>
      expect(deletes).toEqual(["/api/repos/acme/app/projects/web", "/api/repos/demo/shop"]),
    );
  });
});
