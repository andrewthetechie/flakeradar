// Read-only Users see no quarantine, acknowledge or issue write controls in
// the dashboard (issue 430, story 27): hidden, not disabled. Rendered through
// the same provider the shell uses, so the gating is the real one.
import { render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import App from "./App";
import { AuthContext } from "./auth/AuthContext";
import type { AuthInfo } from "./auth/AuthContext";
import { History, TestCase, TestPage } from "./api";
import { aTest } from "./test/fixtures";
import { aMe, unmatched } from "./test/authStub";

function renderAs(access_level: "read" | "write") {
  const info: AuthInfo = {
    me: aMe({ access_level }),
    totpAvailable: true,
    captchaAvailable: true,
    provider: null,
    warnings: [],
    refresh: vi.fn(async () => {}),
    signOut: vi.fn(async () => {}),
  };
  render(
    <AuthContext.Provider value={info}>
      <App />
    </AuthContext.Provider>,
  );
}

function testRow(): TestCase {
  return aTest({
    id: 9,
    repo: "x/y",
    project: "default",
    fingerprint: "f",
    classname: "c",
    name: "renders",
    flakiness_score: 0.5,
    tier: "flaky",
    last_status: "failed",
    quarantined: true,
    acknowledged_until: "2027-01-01T00:00:00Z",
    last_seen_at: "2026-09-25T00:00:00Z",
  });
}

const page = (items: TestCase[]): TestPage => ({ items, total: 1, page: 1, page_size: 50 });

const summary = {
  total_tests: 1,
  flaky_tests: 1,
  suspect_tests: 0,
  confirmed_flaky_tests: 0,
  new_flaky_7d: 0,
  total_runs: 1,
  executions_30d: 1,
  failures_30d: 0,
  flake_threshold: 0.3,
  category_counts: { network: 0, environment: 0, timing: 0, assertion: 0, other: 0 },
};

const history = (t: TestCase): History => ({
  test: t,
  location: null,
  last_failing_sha: null,
  last_failing_branch: null,
  jobs: [],
  executions: [],
  score_history: [],
});

/** Stubs the reads a signed-in Tests view makes. */
function stubReads(h: History) {
  vi.stubGlobal(
    "fetch",
    vi.fn((url: string) => {
      const body = url.startsWith("/api/repos")
        ? [{ name: "x/y", projects: [{ name: "default", root: "." }] }]
        : url.startsWith("/api/summary")
          ? summary
          : url.startsWith("/api/tests/9/history")
            ? h
            : url.startsWith("/api/tests")
              ? page([testRow()])
              : url.startsWith("/api/reports/summary")
                ? { pending: 0, failed: 0 }
                : undefined;
      if (body === undefined) return unmatched(url);
      return Promise.resolve(new Response(JSON.stringify(body), { status: 200 }));
    }),
  );
}

afterEach(() => vi.unstubAllGlobals());

describe("read-only dashboard", () => {
  it("hides the Quarantine column and buttons; the drawer hides its decisions", async () => {
    const h = history(testRow());
    stubReads(h);
    // A deep link with the drawer open covers both surfaces in one render.
    window.history.replaceState(null, "", "/?repo=x/y&test=9");
    renderAs("read");
    expect((await screen.findAllByText("renders")).length).toBeGreaterThanOrEqual(1);
    expect(screen.queryByRole("button", { name: /Un-quarantine|Quarantine/ })).toBeNull();
    expect(screen.queryByRole("columnheader", { name: "Quarantine" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Acknowledge" })).toBeNull();
    // Pills stay: the state itself is information, not a control.
    expect(screen.getAllByText(/quarantined/).length).toBeGreaterThanOrEqual(1);
    expect(screen.getAllByText(/acknowledged/).length).toBeGreaterThanOrEqual(1);
    // The user menu renders in the header.
    expect(screen.getByRole("button", { name: /ada/ })).toBeInTheDocument();
  });

  it("hides write controls when App renders without the shell's provider", async () => {
    const h = history(testRow());
    stubReads(h);
    window.history.replaceState(null, "", "/?repo=x/y");
    render(<App />);
    expect((await screen.findAllByText("renders")).length).toBeGreaterThanOrEqual(1);
    expect(screen.queryByRole("columnheader", { name: "Quarantine" })).toBeNull();
    expect(screen.queryByRole("button", { name: /Un-quarantine|Quarantine/ })).toBeNull();
  });

  it("a write user keeps the controls", async () => {
    const h = history(testRow());
    stubReads(h);
    window.history.replaceState(null, "", "/?repo=x/y&test=9");
    renderAs("write");
    const row = (await screen.findAllByRole("row")).find((r) => r.textContent?.includes("renders"));
    expect(within(row!).getByRole("button", { name: "Un-quarantine" })).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: /Clear acknowledgement|Acknowledge/ }),
    ).toBeInTheDocument();
    expect(screen.getByRole("columnheader", { name: "Quarantine" })).toBeInTheDocument();
  });
});
