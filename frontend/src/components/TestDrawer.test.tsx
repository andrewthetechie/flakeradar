import { cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import type { History } from "../api";
import { aTest, anIssue } from "../test/fixtures";
import { retryLabel } from "./TestDetail";
import { TestDrawer } from "./TestDrawer";

const history: History = {
  test: aTest({
    id: 7,
    repo: "andrewthetechie/writers-app",
    project: "frontend",
    fingerprint: "f",
    suite: "unit",
    classname: "src/app.test.ts",
    name: "renders",
    file: "src/app.test.ts",
    line: 12,
    flakiness_score: 0.6,
    tier: "flaky",
    confirmed_flake_count: 1,
    failure_category: "assertion",
    clean_streak: 3,
    trend: "steady",
    last_status: "passed",
    last_seen_at: "2026-09-25T00:00:00Z",
  }),
  location: {
    path: "frontend/src/app.test.ts",
    line: 12,
    url: "https://github.com/andrewthetechie/writers-app/blob/aaa111/frontend/src/app.test.ts#L12",
  },
  last_failing_sha: "aaa111",
  last_failing_branch: "main",
  jobs: [],
  executions: [
    {
      id: 3,
      status: "failed",
      duration: 5.1,
      message: "expected 3",
      details: "Traceback\n  at src/app.test.ts:14",
      created_at: "2026-09-25T02:00:00Z",
      commit_sha: "bbb222",
      branch: "feat",
      ci_run_id: "2",
      attempt: 1,
      failure_category: "assertion",
    },
    {
      id: 2,
      status: "passed",
      duration: 0.1,
      message: "",
      details: "",
      created_at: "2026-09-25T01:00:00Z",
      commit_sha: "bbb222",
      branch: "feat",
      ci_run_id: "2",
      attempt: 0,
      failure_category: null,
    },
    {
      id: 1,
      status: "failed",
      duration: 0.1,
      message: "expected 3",
      details: "Traceback\n  at src/app.test.ts:14",
      created_at: "2026-09-25T00:00:00Z",
      commit_sha: "aaa111",
      branch: "main",
      ci_run_id: "1",
      attempt: 0,
      failure_category: "assertion",
    },
  ],
  score_history: [
    {
      day: "2026-09-20",
      flakiness_score: 0.6,
      confirmed_flake_count: 1,
      executions: 2,
      failures: 1,
    },
  ],
};

function renderDrawer(
  overrides: Partial<History> = {},
  onClose = vi.fn(),
  onQ = vi.fn(),
  onAck = vi.fn(),
  canWrite = true,
) {
  const onOpenJob = vi.fn();
  const onOpenCiRun = vi.fn();
  render(
    <TestDrawer
      testId={7}
      history={{ ...history, ...overrides }}
      onClose={onClose}
      onToggleQuarantine={onQ}
      onToggleAcknowledge={onAck}
      onOpenJob={onOpenJob}
      onOpenCiRun={onOpenCiRun}
      canWrite={canWrite}
    />,
  );
  return { onClose, onQ, onAck, onOpenJob, onOpenCiRun };
}

describe("TestDrawer", () => {
  it("hides the decision buttons when canWrite is omitted", () => {
    render(
      <TestDrawer
        testId={7}
        history={history}
        onClose={() => {}}
        onToggleQuarantine={() => {}}
        onToggleAcknowledge={() => {}}
        onOpenJob={() => {}}
        onOpenCiRun={() => {}}
      />,
    );
    expect(screen.queryByRole("button", { name: /Quarantine/ })).toBeNull();
    expect(screen.queryByRole("button", { name: /Acknowledge/ })).toBeNull();
  });

  it("marks retries in the execution table", () => {
    renderDrawer();
    expect(screen.getByText(/failed · retry 1/)).toBeInTheDocument();
  });

  it("renders a retry label for a retry and nothing for a first try", () => {
    expect(retryLabel(0)).toBe("");
    expect(retryLabel(2)).toBe(" · retry 2");
  });

  it("shows the likely cause and a Cause column", () => {
    renderDrawer();
    expect(screen.getByText("Likely cause")).toBeInTheDocument();
    expect(screen.getAllByText("assertion").length).toBeGreaterThan(0);
  });

  it("shows the clean streak and a score sparkline", () => {
    renderDrawer();
    expect(screen.getByText("Clean streak")).toBeInTheDocument();
    expect(screen.getByRole("img", { name: /^Flakiness score,/ })).toBeInTheDocument();
  });

  it("shows breadcrumb, permalink and the latest failure details", () => {
    renderDrawer();
    expect(screen.getByRole("dialog", { name: "Test detail" })).toBeInTheDocument();
    expect(screen.getByText(/andrewthetechie\/writers-app \/ frontend/)).toBeInTheDocument();
    const link = screen.getByRole("link");
    expect(link).toHaveAttribute("href", history.location!.url);
    expect(link).toHaveTextContent("frontend/src/app.test.ts:12");
    expect(screen.getByText(/Traceback/)).toHaveTextContent("Traceback at src/app.test.ts:14");
  });

  it("shows the location as plain text when no source Forge is known", () => {
    renderDrawer({ location: { ...history.location!, url: null } });
    expect(screen.queryByRole("link")).toBeNull();
    expect(screen.getByText("frontend/src/app.test.ts:12")).toBeInTheDocument();
  });

  it("says when the runner reported no location", () => {
    renderDrawer({ location: null });
    expect(screen.getByText("Location not reported by the test runner")).toBeInTheDocument();
    expect(screen.queryByRole("link")).toBeNull();
  });

  it("falls back to the suite when the runner gave no classname", () => {
    renderDrawer({ test: { ...history.test, classname: "" } });
    // classname || suite -> the suite name is shown instead of a blank.
    expect(screen.getByText("unit")).toBeInTheDocument();
  });

  it("falls back to the suite when the runner reports no classname", () => {
    renderDrawer({ test: { ...history.test, classname: "" } });
    expect(screen.getByText("unit")).toBeInTheDocument();
  });

  it("links the filed issue next to the breadcrumb", () => {
    renderDrawer({
      test: {
        ...history.test,
        issue: anIssue({
          key: "5",
          url: "https://github.com/andrewthetechie/writers-app/issues/5",
        }),
      },
    });
    expect(screen.getByRole("link", { name: "issue #5" })).toHaveAttribute(
      "href",
      "https://github.com/andrewthetechie/writers-app/issues/5",
    );
  });

  it("labels the linked issue declined", () => {
    renderDrawer({
      test: {
        ...history.test,
        issue: anIssue({
          key: "5",
          url: "https://github.com/andrewthetechie/writers-app/issues/5",
          state: "declined",
        }),
      },
    });
    expect(screen.getByRole("link", { name: "issue #5 (declined)" })).toBeInTheDocument();
  });

  it("never renders a non-http location URL as a link", () => {
    for (const unsafe of ["javascript:alert(1)", "data:text/html,<script>x</script>"]) {
      renderDrawer({
        location: { path: "frontend/src/app.test.ts", line: 12, url: unsafe },
      });
      expect(screen.queryByRole("link")).toBeNull();
      expect(screen.getByText("frontend/src/app.test.ts:12")).toBeInTheDocument();
      cleanup();
    }
  });

  it("shows a location the runner gave no URL for as text", () => {
    renderDrawer({ location: { path: "frontend/src/app.test.ts", line: 12, url: null } });
    expect(screen.getByText("frontend/src/app.test.ts:12")).toBeInTheDocument();
    expect(screen.queryByRole("link")).toBeNull();
  });

  it("omits the line number when the runner reports none", () => {
    renderDrawer({ location: { path: "x.ts", line: null, url: null } });
    const loc = screen.getByText("x.ts");
    expect(loc).toBeInTheDocument();
    expect(loc.tagName).toBe("SPAN");
    expect(loc.textContent).not.toContain(":");
  });

  it("omits the line number on a linked location", () => {
    renderDrawer({ location: { path: "x.ts", line: null, url: "https://example.com/x.ts" } });
    const link = screen.getByRole("link", { name: "x.ts" });
    expect(link).toHaveAttribute("href", "https://example.com/x.ts");
    expect(link.textContent).not.toContain(":");
  });

  it("toggles quarantine for the shown test", async () => {
    const { onQ } = renderDrawer();
    await userEvent.click(screen.getByRole("button", { name: "Quarantine" }));
    expect(onQ).toHaveBeenCalledWith(history.test);
  });

  it("shows the stored reason and the expiry of a quarantined test", () => {
    renderDrawer({
      test: {
        ...history.test,
        quarantined: true,
        quarantine_reason: "flaky on windows",
        quarantine_expires_at: new Date(Date.now() + 10 * 86_400_000).toISOString(),
      },
    });
    expect(screen.getByText(/flaky on windows/)).toBeInTheDocument();
    expect(screen.getByText(/expires in 10 days/)).toBeInTheDocument();
  });

  it("shows no expiry line for a quarantine that never expires", () => {
    renderDrawer({
      test: { ...history.test, quarantined: true, quarantine_expires_at: null },
    });
    expect(screen.queryByText(/expires in/)).not.toBeInTheDocument();
  });

  it("shows neither the reason nor the expiry for an unquarantined test", () => {
    renderDrawer({
      test: {
        ...history.test,
        quarantined: false,
        quarantine_reason: "stale note",
        quarantine_expires_at: new Date(Date.now() + 10 * 86_400_000).toISOString(),
      },
    });
    expect(screen.queryByText(/stale note/)).not.toBeInTheDocument();
    expect(screen.queryByText(/expires in/)).not.toBeInTheDocument();
  });

  it("offers Acknowledge for a test with none", () => {
    renderDrawer();
    expect(screen.getByRole("button", { name: "Acknowledge" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Clear acknowledgement" })).not.toBeInTheDocument();
    expect(screen.queryByText(/acknowledged until/)).not.toBeInTheDocument();
  });

  it("toggles acknowledge for the shown test", async () => {
    const { onAck } = renderDrawer();
    await userEvent.click(screen.getByRole("button", { name: "Acknowledge" }));
    expect(onAck).toHaveBeenCalledWith(history.test);
  });

  it("shows Clear acknowledgement and the reason of an acknowledged test", () => {
    renderDrawer({
      test: {
        ...history.test,
        acknowledged_until: "2999-01-01T00:00:00Z",
        acknowledge_reason: "known flake",
      },
    });
    expect(screen.getByRole("button", { name: "Clear acknowledgement" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Acknowledge" })).not.toBeInTheDocument();
    expect(screen.getByText(/known flake/)).toBeInTheDocument();
    expect(screen.getByText(/acknowledged until 2999-01-01T00:00:00Z/)).toBeInTheDocument();
  });

  it("offers Acknowledge, not Clear, for a lapsed acknowledgement", () => {
    renderDrawer({
      test: {
        ...history.test,
        acknowledged_until: "2000-01-01T00:00:00Z",
        acknowledge_reason: "stale note",
      },
    });
    expect(screen.getByRole("button", { name: "Acknowledge" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Clear acknowledgement" })).not.toBeInTheDocument();
    expect(screen.queryByText(/stale note/)).not.toBeInTheDocument();
    expect(screen.queryByText(/acknowledged until/)).not.toBeInTheDocument();
  });

  it("shows a loading state until the right test's history arrives", () => {
    render(
      <TestDrawer
        testId={99}
        history={history}
        onClose={() => {}}
        onToggleQuarantine={() => {}}
        onToggleAcknowledge={() => {}}
        onOpenJob={() => {}}
        onOpenCiRun={() => {}}
      />,
    );
    expect(screen.getByText("Loading…")).toBeInTheDocument();
  });

  it("lists seen-in-Jobs and navigates to a Job", async () => {
    const { onOpenJob } = renderDrawer({ jobs: [{ job_id: 3, pipeline: "ci.yml", name: "test" }] });
    expect(await screen.findByText("Seen in Jobs:")).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "ci.yml · test" }));
    expect(onOpenJob).toHaveBeenCalledWith(3);
  });

  it("opens the CI run view from an execution row", async () => {
    const { onOpenCiRun } = renderDrawer();
    // Executions carry no CI run attempt, so the view opens the latest one.
    await userEvent.click(screen.getByRole("button", { name: "1" }));
    expect(onOpenCiRun).toHaveBeenCalledWith("andrewthetechie/writers-app", "1", null);
  });

  it("marks a Test that is broken on the default branch, and only those", () => {
    // The pill is distinct from the drawer's "Broken on default branch" stat tile.
    const pill = () => screen.queryByTitle(/Broken — failing on the default branch/i);
    renderDrawer();
    expect(pill()).not.toBeInTheDocument();
    cleanup();
    renderDrawer({ test: { ...history.test, broken: true } });
    expect(pill()).toHaveTextContent(/broken on default branch/i);
  });
});
