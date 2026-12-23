import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { CiRunFailedJob, CiRunFailures, CiRunTestFailure } from "../api";
import type { CiRunLoad } from "../viewData";
import { CiRunView } from "./CiRunView";

function failure(over: Partial<CiRunTestFailure> = {}): CiRunTestFailure {
  return {
    test_id: 1,
    project: "backend",
    suite: "",
    classname: "tests.test_login",
    name: "test_login",
    run_id: 11,
    ci_job_id: "9.1",
    infra_suspect: false,
    status: "failed",
    failed_attempts: 1,
    failure_category: "network",
    message: "Connection refused",
    tier: "flaky",
    flakiness_score: 0.6,
    confirmed_flake_count: 2,
    clean_streak: 0,
    fail_streak: 0,
    broken: false,
    quarantined: false,
    github_issue_number: 12,
    github_issue_url: "https://github.com/a/b/issues/12",
    github_issue_closed: false,
    /** Whether the Test was first seen within the new-test window. */
    new: false,
    ...over,
  };
}

function failedJob(over: Partial<CiRunFailedJob> = {}): CiRunFailedJob {
  return {
    job_id: 5,
    pipeline: ".github/workflows/ci.yml",
    name: "test (ubuntu)",
    ci_job_id: "9.1",
    url: "https://github.com/a/b/actions/runs/99/job/5",
    outcome: "unexplained",
    summary: false,
    tier: "suspect",
    flakiness_score: 0.4,
    confirmed_flake_count: 1,
    clean_streak: 0,
    github_issue_number: null,
    github_issue_url: null,
    github_issue_closed: false,
    ...over,
  };
}

function body(over: Partial<CiRunFailures> = {}): CiRunFailures {
  return {
    repo: "a/b",
    ci_run_id: "99",
    ci_run_attempt: 2,
    flake_threshold: 0.3,
    reports: { pending: 0, processed: 2, failed: 0 },
    total_failures: 1,
    truncated: false,
    failures: [failure()],
    failed_jobs: [failedJob()],
    ...over,
  };
}

/** The arm the App's bundle answers for a run it found. */
const data = (over: Partial<CiRunFailures> = {}): CiRunLoad => ({
  state: "data",
  failures: body(over),
});

/**
 * The view is a pure renderer of the arm it is handed, so a fixture is all a
 * case needs. No HTTP call is stubbed anywhere in this suite; the load-level
 * behaviours live at the levels that own them (viewData, App).
 */
function View({
  run,
  attempt = null,
  onAttempt = () => {},
  onOpenTest = () => {},
  onOpenJob = () => {},
}: {
  run: CiRunLoad | null;
  attempt?: number | null;
  onAttempt?: (attempt: number | null) => void;
  onOpenTest?: (testId: number) => void;
  onOpenJob?: (jobId: number) => void;
}) {
  return (
    <CiRunView
      repo="a/b"
      ciRun="99"
      attempt={attempt}
      run={run}
      onAttempt={onAttempt}
      onOpenTest={onOpenTest}
      onOpenJob={onOpenJob}
    />
  );
}

describe("CiRunView", () => {
  it("never renders a non-http failed job URL as a link", () => {
    render(
      <View
        run={data({
          failures: [],
          failed_jobs: [failedJob({ url: "javascript:alert(1)" })],
        })}
      />,
    );
    expect(screen.queryByRole("link", { name: "CI job" })).toBeNull();
  });

  it("never renders a data: failed job URL as a link", () => {
    render(
      <View
        run={data({
          failures: [],
          failed_jobs: [failedJob({ url: "data:text/html,<script>x</script>" })],
        })}
      />,
    );
    expect(screen.queryByRole("link", { name: "CI job" })).toBeNull();
  });

  it("warns when a report of the CI run failed to process", () => {
    render(<View run={data({ reports: { pending: 0, processed: 1, failed: 1 } })} />);
    expect(screen.getByText(/1 report failed to process/)).toBeInTheDocument();
  });

  // e5: the counts render from the arm alone, and nothing else happens over
  // time: the view owns no clock and issues no request, so advancing the timers
  // re-renders nothing (there is nothing to stub — no fetch global is touched).
  it("shows the pending and failed Report counts from the bundle's run", async () => {
    vi.useFakeTimers();
    try {
      render(<View run={data({ reports: { pending: 2, processed: 1, failed: 1 } })} />);
      expect(screen.getByRole("status")).toHaveTextContent("Still processing 2 reports");
      expect(screen.getByRole("alert")).toHaveTextContent("1 report failed to process");
      expect(screen.getByText("1 report processed")).toBeInTheDocument();
      await vi.advanceTimersByTimeAsync(60_000);
      expect(screen.getByRole("status")).toHaveTextContent("Still processing 2 reports");
    } finally {
      vi.useRealTimers();
    }
  });

  it("labels the failure issue pill when the issue was closed as not planned", () => {
    render(<View run={data({ failures: [failure({ github_issue_closed: true })] })} />);
    expect(screen.getByRole("link", { name: "#12 (closed as not planned)" })).toHaveAttribute(
      "href",
      "https://github.com/a/b/issues/12",
    );
  });

  it("badges a failure from a suspected-infrastructure run", () => {
    render(<View run={data({ failures: [failure({ infra_suspect: true })] })} />);
    expect(screen.getByText("⚠ infrastructure?")).toBeInTheDocument();
  });

  it("shows no infrastructure badge on an ordinary failure", () => {
    render(<View run={data()} />);
    expect(screen.getByText("test_login")).toBeInTheDocument();
    expect(screen.queryByText("⚠ infrastructure?")).toBeNull();
  });

  it("lists the failing tests and the failed jobs of a complete run", () => {
    const onOpenTest = vi.fn();
    const onOpenJob = vi.fn();
    render(
      <View
        run={data({
          total_failures: 2,
          failures: [
            failure({ status: "passed", failed_attempts: 2 }),
            failure({
              test_id: 2,
              name: "test_upload",
              classname: "tests.test_upload",
              status: "failed",
              failure_category: null,
              tier: "stable",
              flakiness_score: 0.05,
              confirmed_flake_count: 0,
              quarantined: true,
              github_issue_number: null,
              github_issue_url: null,
            }),
          ],
          failed_jobs: [failedJob({ summary: true })],
        })}
        onOpenTest={onOpenTest}
        onOpenJob={onOpenJob}
      />,
    );

    expect(screen.getByText("passed on retry")).toBeInTheDocument();
    expect(screen.getByText("tests.test_login")).toBeInTheDocument();
    expect(screen.getByText("likely: network")).toBeInTheDocument();
    expect(screen.getByText("0.60")).toBeInTheDocument();
    expect(screen.getByText("flaky")).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "#12" })).toHaveAttribute(
      "href",
      "https://github.com/a/b/issues/12",
    );
    // The second row is still failing, and quarantined; only a retry is renamed.
    expect(screen.getByRole("button", { name: "test_upload" })).toBeInTheDocument();
    expect(screen.getByText("failed")).toBeInTheDocument();
    expect(screen.getByText("⏻ quarantined")).toBeInTheDocument();
    expect(screen.getAllByText("backend")).toHaveLength(2);

    expect(screen.getByText("summary")).toBeInTheDocument();
    expect(screen.getByText("unexplained")).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "CI job" })).toHaveAttribute(
      "href",
      "https://github.com/a/b/actions/runs/99/job/5",
    );

    fireEvent.click(screen.getByRole("button", { name: /test_login/ }));
    expect(onOpenTest).toHaveBeenCalledWith(1);
    fireEvent.click(screen.getByRole("button", { name: /test \(ubuntu\)/ }));
    expect(onOpenJob).toHaveBeenCalledWith(5);
  });

  // 500 rows render synchronously; under the full suite's parallel load the
  // default 5s test timeout has flaked, so this one gets a roomier ceiling.
  it("says how many failures are shown when the response is truncated", { timeout: 20_000 }, () => {
    render(
      <View
        run={data({
          truncated: true,
          total_failures: 800,
          failures: Array.from({ length: 500 }, (_, i) => failure({ test_id: i + 1 })),
        })}
      />,
    );
    // The server's total, not the length of the capped list.
    expect(screen.getByText("Showing 500 of 800")).toBeInTheDocument();
  });

  it("renders a row whose flakiness score is zero", () => {
    render(<View run={data({ failures: [failure({ flakiness_score: 0, tier: "stable" })] })} />);
    expect(screen.getByText("0.00")).toBeInTheDocument();
  });

  it("falls back to the suite when a failure has no classname", () => {
    render(<View run={data({ failures: [failure({ classname: "", suite: "unit-suite" })] })} />);
    expect(screen.getByText("unit-suite")).toBeInTheDocument();
  });

  // e3: the bundle's 404 arm, named to the view as `missing`, renders the
  // no-reports message — with the attempt suffix only when the URL carries one.
  it("says so when FlakeRadar has no reports for the CI run", () => {
    render(<View run={{ state: "missing" }} attempt={3} />);
    expect(screen.getByText("FlakeRadar has no reports for this CI run")).toBeInTheDocument();
    expect(screen.getByText("(attempt 3).")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "test_login" })).not.toBeInTheDocument();
  });

  it("omits the attempt suffix when the no-reports arm answers for the latest attempt", () => {
    render(<View run={{ state: "missing" }} attempt={null} />);
    expect(screen.getByText("FlakeRadar has no reports for this CI run")).toBeInTheDocument();
    expect(screen.queryByText(/\(attempt/)).not.toBeInTheDocument();
  });

  // e1/e2: no answer yet, or the no-run arm left over from picking a run, both
  // render the loading state — never an error line, which the App's banner owns.
  it("renders Loading… when the bundle has not answered yet", () => {
    render(<View run={null} />);
    expect(screen.getByRole("heading", { name: "CI run 99" })).toBeInTheDocument();
    expect(screen.getByText("Loading…")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "test_login" })).not.toBeInTheDocument();
    expect(screen.queryByText(/Could not read/)).not.toBeInTheDocument();
  });

  it("renders Loading… for the stale no-run arm while a run load is open", () => {
    render(<View run={{ state: "no-run" }} />);
    expect(screen.getByText("Loading…")).toBeInTheDocument();
    expect(screen.queryByText(/has no reports/)).not.toBeInTheDocument();
  });

  // e4: with the URL carrying no attempt, the picker shows the attempt the
  // bundle answered.
  it("shows the attempt the bundle answered when the URL carries none", () => {
    render(<View run={data()} attempt={null} />);
    expect(screen.getByLabelText("Attempt")).toHaveValue(2);
  });

  it("keeps the URL's attempt in the picker over the answered one", () => {
    render(<View run={data()} attempt={5} />);
    expect(screen.getByLabelText("Attempt")).toHaveValue(5);
  });

  // The picker is how the URL attempt changes; the view only reports, the App
  // re-reads. Both arms of the input's mapping: a number, and the clear.
  it("reports the picked attempt, or null when the input is cleared", () => {
    const onAttempt = vi.fn();
    render(<View run={data()} attempt={null} onAttempt={onAttempt} />);
    fireEvent.change(screen.getByLabelText("Attempt"), { target: { value: "3" } });
    expect(onAttempt).toHaveBeenCalledWith(3);
    fireEvent.change(screen.getByLabelText("Attempt"), { target: { value: "" } });
    expect(onAttempt).toHaveBeenCalledWith(null);
  });
});
