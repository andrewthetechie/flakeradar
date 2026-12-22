// /admin/audit: the filters live in the URL, the reads tab swaps the endpoint,
// the CSV link carries the filters, and the tables render both shapes.
import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AuditPage } from "./AuditPage";
import { jsonResponse, stubAuthFetch } from "../../test/authStub";
import type { AuditReadCount } from "../adminApi";
import type { AuditEvent } from "../api";

afterEach(() => {
  vi.unstubAllGlobals();
  window.history.replaceState(null, "", "/admin/audit");
});

function anEvent(overrides: Partial<AuditEvent> = {}): AuditEvent {
  return {
    id: 1,
    at: "2026-07-21T09:30:00Z",
    caller_kind: "user",
    caller_id: 1,
    caller_name: "ada",
    client_name: null,
    secret_id: null,
    action: "login",
    repo: null,
    target: null,
    outcome: "ok",
    ip: "10.0.0.1",
    detail: null,
    ...overrides,
  };
}

function aRead(overrides: Partial<AuditReadCount> = {}): AuditReadCount {
  return {
    day: "2026-07-21",
    caller_kind: "api_token",
    caller_id: 5,
    caller_name: "ci",
    client_name: null,
    secret_id: 11,
    repo: "acme/app",
    action: "read.tests",
    count: 42,
    ...overrides,
  };
}

const eventsReply = (items: AuditEvent[], total = items.length) =>
  jsonResponse(200, { items, total });

describe("AuditPage", () => {
  it("lists events with caller, action, outcome and the secret hint", async () => {
    stubAuthFetch([
      [
        "/api/admin/audit?",
        () =>
          eventsReply([
            anEvent(),
            anEvent({
              id: 2,
              caller_kind: "api_token",
              caller_name: "ci",
              secret_id: 11,
              action: "report.upload",
              repo: "acme/app",
              target: "run 88",
              outcome: "denied",
            }),
            anEvent({ id: 3, action: "user.delete", detail: { kept: "audit" } }),
          ]),
      ],
    ]);
    render(<AuditPage />);
    await screen.findByText("login");
    expect(screen.getByText("ci")).toBeInTheDocument();
    expect(screen.getByText("secret #11")).toBeInTheDocument();
    expect(within(screen.getByRole("table")).getByText("denied")).toBeInTheDocument();
    expect(screen.getByText("run 88")).toBeInTheDocument();
    expect(screen.getByText('{"kept":"audit"}')).toBeInTheDocument();
    // The CSV link is on the events tab, carrying the (empty) filters.
    expect(screen.getByRole("link", { name: "Download CSV" })).toHaveAttribute(
      "href",
      "/api/admin/audit.csv",
    );
  });

  it("keeps the filters in the URL and resets the page on a change", async () => {
    const user = userEvent.setup();
    const calls: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => {
        calls.push(url);
        return Promise.resolve(eventsReply([anEvent({ id: Math.random() })]));
      }),
    );
    render(<AuditPage />);
    await screen.findByText("login");
    await user.selectOptions(screen.getByLabelText("Caller kind"), "user");
    await user.selectOptions(screen.getByLabelText("Outcome"), "denied");
    expect(window.location.search).toBe("?caller_kind=user&outcome=denied");
    expect(calls.at(-1)).toContain("caller_kind=user");
    expect(calls.at(-1)).toContain("outcome=denied");
    // A repo typed and applied on Enter lands in the URL.
    await user.type(screen.getByLabelText("Repo"), "acme/app{Enter}");
    expect(new URLSearchParams(window.location.search).get("repo")).toBe("acme/app");
    expect(window.location.search).toContain("outcome=denied");
    // Clearing it again (blur with empty input) removes it.
    await user.clear(screen.getByLabelText("Repo"));
    await user.click(screen.getByRole("heading", { name: "Audit log" })); // blur
    expect(window.location.search).toBe("?caller_kind=user&outcome=denied");
  });

  it("dates go into the URL and the query", async () => {
    const user = userEvent.setup();
    const calls: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => {
        calls.push(url);
        return Promise.resolve(eventsReply([]));
      }),
    );
    render(<AuditPage />);
    await user.type(screen.getByLabelText("From"), "2026-07-01");
    expect(window.location.search).toBe("?from=2026-07-01");
    await user.type(screen.getByLabelText("To"), "2026-07-21");
    expect(window.location.search).toBe("?from=2026-07-01&to=2026-07-21");
    expect(calls.at(-1)).toContain("to=2026-07-21");
    expect(screen.getByText("No entries for these filters.")).toBeInTheDocument();
  });

  it("the reads tab hits /reads, renders counts, and stays in the URL", async () => {
    const user = userEvent.setup();
    const calls: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => {
        calls.push(url);
        if (url.includes("/api/admin/audit/reads")) {
          return Promise.resolve(jsonResponse(200, { items: [aRead()], total: 1 }));
        }
        return Promise.resolve(eventsReply([anEvent()]));
      }),
    );
    render(<AuditPage />);
    await screen.findByText("login");
    await user.click(screen.getByRole("button", { name: "Reads" }));
    await screen.findByText("2026-07-21");
    expect(screen.getByText("read.tests")).toBeInTheDocument();
    expect(screen.getByText("42")).toBeInTheDocument();
    expect(window.location.search).toBe("?tab=reads");
    expect(calls.at(-1)).toContain("/api/admin/audit/reads");
    expect(screen.queryByRole("link", { name: "Download CSV" })).toBeNull();
    // Back to events restores the table.
    await user.click(screen.getByRole("button", { name: "Actions" }));
    await vi.waitFor(() => expect(screen.getByText("login")).toBeInTheDocument());
    expect(window.location.search).toBe("");
  });

  it("a caller id and the action filter reach the query", async () => {
    const user = userEvent.setup();
    const calls: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => {
        calls.push(url);
        return Promise.resolve(eventsReply([]));
      }),
    );
    render(<AuditPage />);
    await user.type(screen.getByLabelText("Caller id"), "7");
    await user.type(screen.getByLabelText("Action"), "login{Enter}");
    expect(window.location.search).toBe("?caller_id=7&action=login");
    expect(calls.at(-1)).toContain("caller_id=7");
    // A non-numeric caller id is no filter at all.
    await user.clear(screen.getByLabelText("Caller id"));
    await user.type(screen.getByLabelText("Caller id"), "abc");
    expect(window.location.search).toBe("?action=login");
  });

  it("pages through the events", async () => {
    const user = userEvent.setup();
    const calls: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => {
        calls.push(url);
        return Promise.resolve(eventsReply([anEvent()], 26));
      }),
    );
    render(<AuditPage />);
    await screen.findByText("login");
    await user.click(screen.getByRole("button", { name: "Next ›" }));
    await vi.waitFor(() => expect(window.location.search).toBe("?page=2"));
    expect(calls.at(-1)).toContain("offset=25");
    expect(screen.getByRole("navigation", { name: "Leaderboard pages" })).toHaveTextContent(
      "Page 2 of 2",
    );
  });

  it("a failed read announces the server's detail", async () => {
    stubAuthFetch([["/api/admin/audit?", () => jsonResponse(500, { detail: "db down" })]]);
    render(<AuditPage />);
    await vi.waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("db down"));
  });
});
