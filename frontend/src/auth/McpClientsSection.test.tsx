// The Account page's MCP clients section: the grant table, the disconnect
// confirm, and the one-line unavailable state.
import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { McpClientsSection } from "./McpClientsSection";
import { jsonResponse, stubAuthFetch, unmatched } from "../test/authStub";
import type { McpClient } from "./api";

afterEach(() => vi.unstubAllGlobals());

/** Stubs the section's endpoints; any other request fails the test. */
function stubClients(reply: (url: string, init?: RequestInit) => Promise<Response>) {
  const fetch = vi.fn((url: string, init?: RequestInit) =>
    url.startsWith("/api/account/mcp-clients") ? reply(url, init) : unmatched(url),
  );
  vi.stubGlobal("fetch", fetch);
  return fetch;
}

function aClient(overrides: Partial<McpClient> = {}): McpClient {
  return {
    id: 1,
    client_name: "Cursor",
    read_only: true,
    created_at: "2026-07-20T08:00:00Z",
    last_used_at: "2026-07-21T09:00:00Z",
    ...overrides,
  };
}

describe("McpClientsSection", () => {
  it("lists grants with access, connection date and last use", async () => {
    stubAuthFetch([
      [
        "/api/account/mcp-clients",
        () =>
          jsonResponse(200, {
            items: [
              aClient(),
              aClient({ id: 2, client_name: "mcp-agent", read_only: false, last_used_at: null }),
            ],
          }),
      ],
    ]);
    render(<McpClientsSection />);
    expect(await screen.findByText("Cursor")).toBeInTheDocument();
    expect(screen.getByText("read-only")).toBeInTheDocument();
    expect(screen.getByText("read + write")).toBeInTheDocument();
    expect(screen.getByText("never")).toBeInTheDocument();
  });

  it("disconnects through its confirmation", async () => {
    const user = userEvent.setup();
    const deletes: string[] = [];
    let listed = 0;
    stubClients((url, init) => {
      if (init?.method === "DELETE") {
        deletes.push(url);
        return Promise.resolve(new Response(null, { status: 204 }));
      }
      listed++;
      return Promise.resolve(jsonResponse(200, { items: listed === 1 ? [aClient()] : [] }));
    });
    render(<McpClientsSection />);
    await screen.findByText("Cursor");
    await user.click(screen.getByRole("button", { name: "Disconnect Cursor" }));
    const dialog = screen.getByRole("dialog", { name: "Disconnect Cursor" });
    await user.click(within(dialog).getByRole("button", { name: "Disconnect" }));
    await vi.waitFor(() => expect(deletes).toEqual(["/api/account/mcp-clients/1"]));
    // The list reloads, now empty.
    await vi.waitFor(() => expect(screen.getByText("No connected clients.")).toBeInTheDocument());
  });

  it("keeps the client when the confirmation is cancelled", async () => {
    const user = userEvent.setup();
    const fetch = stubClients(() => Promise.resolve(jsonResponse(200, { items: [aClient()] })));
    render(<McpClientsSection />);
    await user.click(await screen.findByRole("button", { name: "Disconnect Cursor" }));
    await user.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(screen.getByText("Cursor")).toBeInTheDocument();
    expect(fetch).toHaveBeenCalledTimes(1);
  });

  it("announces a read that never reached the server", async () => {
    stubClients(() => Promise.reject("offline"));
    render(<McpClientsSection />);
    expect(await screen.findByRole("alert")).toHaveTextContent("offline");
  });

  it("says why MCP sign-in is unavailable when the endpoint answers 404", async () => {
    stubAuthFetch([["/api/account/mcp-clients", () => jsonResponse(404, {})]]);
    render(<McpClientsSection />);
    expect(
      await screen.findByText(
        /FLAKERADAR_PUBLIC_URL must be set to an https URL, or http on localhost/,
      ),
    ).toBeInTheDocument();
    expect(screen.queryByRole("table")).toBeNull();
  });

  it("announces a failed read that is not the unavailable case", async () => {
    stubAuthFetch([["/api/account/mcp-clients", () => jsonResponse(500, { detail: "db down" })]]);
    render(<McpClientsSection />);
    await vi.waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("db down"));
    expect(screen.queryByText(/PUBLIC_URL must be set/)).toBeNull();
  });
});
