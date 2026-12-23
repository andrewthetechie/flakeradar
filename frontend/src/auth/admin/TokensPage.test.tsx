// /admin/tokens: the table with statuses, create (secret shown once), the
// overlap choice on rotate, revoke, and the Repos card's typed deletions.
import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { TokensPage } from "./TokensPage";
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
  it("shows the ids the Audit log names and links a token to its entries", async () => {
    stubAuthFetch([["/api/admin/tokens", () => listReply([aToken()])]]);
    render(<TokensPage />);
    const row = (await screen.findByText("ci / acme-app")).closest("tr")!;
    expect(row).toHaveTextContent("token #7");
    expect(row).toHaveTextContent("secret #11");
    expect(within(row).getByRole("link", { name: "Audit log for ci / acme-app" })).toHaveAttribute(
      "href",
      "/admin/audit?caller_kind=api_token&caller_id=7",
    );
  });

  it("gives an expiry outside the current year its year", async () => {
    const nextYear = new Date().getFullYear() + 1;
    const secret = { ...aToken().secrets[0], valid_until: `${nextYear}-03-09T12:00:00Z` };
    stubAuthFetch([
      [
        "/api/admin/tokens",
        () => listReply([aToken({ expires_at: `${nextYear}-07-01T12:00:00Z`, secrets: [secret] })]),
      ],
    ]);
    render(<TokensPage />);
    const row = (await screen.findByText("ci / acme-app")).closest("tr")!;
    expect(row.textContent!.match(new RegExp(String(nextYear), "g"))).toHaveLength(2);
  });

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

  it("starts a new token as read with no Repo and keeps Create disabled until a Scope is chosen", async () => {
    const user = userEvent.setup();
    stubAuthFetch([["/api/admin/tokens", () => listReply([])]]);
    render(<TokensPage />);
    await user.click(await screen.findByRole("button", { name: "Create token" }));
    const dialog = screen.getByRole("dialog", { name: "Create token" });
    expect(within(dialog).getByRole("radio", { name: "read" })).toBeChecked();
    expect(within(dialog).getByRole("radio", { name: "write" })).not.toBeChecked();
    const allRepos = within(dialog).getByLabelText(/All repos/);
    expect(allRepos).not.toBeChecked();
    const create = within(dialog).getByRole("button", { name: "Create token" });
    expect(create).toBeDisabled();
    expect(within(dialog).getByText(/Choose all repos or add at least one repo/)).toBeVisible();
    await user.type(within(dialog).getByLabelText("Name"), "ci / new");
    expect(create).toBeDisabled();
    // All repos is an explicit choice...
    await user.click(allRepos);
    expect(create).toBeEnabled();
    await user.click(allRepos);
    expect(create).toBeDisabled();
    // ...or naming a Repo enables it.
    await user.type(
      within(dialog).getByLabelText("Repo name to add to the scope"),
      "acme/new{Enter}",
    );
    expect(create).toBeEnabled();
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
    await user.type(
      within(dialog).getByLabelText("Repo name to add to the scope"),
      "acme/new{Enter}",
    );
    // The expiry date starts a year out; send it as chosen.
    await user.click(within(dialog).getByRole("button", { name: "Create token" }));
    await vi.waitFor(() => expect(posted).not.toBeNull());
    expect(posted).toMatchObject({
      name: "ci / new",
      access_level: "read",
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

  it("pages the list like the audit page does, keeping the page in the URL", async () => {
    const user = userEvent.setup();
    const calls: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => {
        calls.push(url);
        return Promise.resolve(
          jsonResponse(200, {
            items: [aToken({ id: 99, name: "overflow" })],
            total: 30,
          }),
        );
      }),
    );
    render(<TokensPage />);
    await screen.findByText("overflow");
    expect(calls[0]).toContain("limit=25");
    expect(calls[0]).toContain("offset=0");
    await user.click(screen.getByRole("button", { name: "Next ›" }));
    await vi.waitFor(() => expect(window.location.search).toBe("?page=2"));
    expect(calls.at(-1)).toContain("offset=25");
  });

  it("an empty date on “On date” blocks saving", async () => {
    const user = userEvent.setup();
    const posts: unknown[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string, init?: RequestInit) => {
        void url;
        if (init?.method === "POST") posts.push(JSON.parse(String(init.body)));
        return Promise.resolve(jsonResponse(200, { items: [], total: 0 }));
      }),
    );
    render(<TokensPage />);
    await user.click(await screen.findByRole("button", { name: "Create token" }));
    const dialog = screen.getByRole("dialog", { name: "Create token" });
    await user.type(within(dialog).getByLabelText("Name"), "ci / dated");
    await user.type(
      within(dialog).getByLabelText("Repo name to add to the scope"),
      "acme/x{Enter}",
    );
    await within(dialog).getByRole("radio", { name: "On date" }).click();
    await user.clear(within(dialog).getByLabelText("Expiry date"));
    expect(within(dialog).getByText("Pick a date, or choose Never.")).toBeInTheDocument();
    await within(dialog).getByRole("button", { name: "Create token" }).click();
    expect(posts).toEqual([]); // nothing sent, so nothing becomes never-expiring
  });

  it("a rename-only edit sends only the name, never a new expiry", async () => {
    const user = userEvent.setup();
    let patched: unknown = null;
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string, init?: RequestInit) => {
        if (url === "/api/admin/tokens/7" && init?.method === "PATCH") {
          patched = JSON.parse(String(init.body));
          return Promise.resolve(jsonResponse(200, aToken()));
        }
        return Promise.resolve(jsonResponse(200, { items: [aToken()], total: 1 }));
      }),
    );
    render(<TokensPage />);
    await screen.findByText("ci / acme-app");
    const row = screen.getAllByRole("row").find((r) => r.textContent?.includes("ci / acme-app"));
    await user.click(within(row!).getByRole("button", { name: "Edit" }));
    const dialog = screen.getByRole("dialog", { name: "Edit ci / acme-app" });
    // Touch nothing but the name.
    await user.clear(within(dialog).getByLabelText("Name"));
    await user.type(within(dialog).getByLabelText("Name"), "ci / renamed");
    await user.click(within(dialog).getByRole("button", { name: "Save" }));
    await vi.waitFor(() => expect(patched).not.toBeNull());
    expect(patched).toEqual({ name: "ci / renamed" });
    expect(Object.keys(patched as object)).toEqual(["name"]);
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
