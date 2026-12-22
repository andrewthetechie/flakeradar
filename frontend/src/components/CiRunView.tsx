import type { CiRunFailedJob, CiRunTestFailure } from "../api";
import type { CiRunLoad } from "../viewData";
import { breakable } from "../breakable";
import { safeHttpUrl } from "../safeUrl";
import { StatusMark } from "./StatusMark";
import { SummaryBadge } from "./SummaryBadge";
import {
  FlakinessCell,
  InfraSuspectPill,
  IssuePill,
  ProvenCell,
  QuarantinedPill,
} from "./resultCells";

const plural = (n: number, word: string) => `${n} ${word}${n === 1 ? "" : "s"}`;

/** The failing Tests of one CI run attempt. */
function FailuresTable({
  failures,
  total,
  truncated,
  onOpenTest,
}: {
  failures: CiRunTestFailure[];
  total: number;
  truncated: boolean;
  onOpenTest: (testId: number) => void;
}) {
  if (failures.length === 0) {
    return <div className="px-4 py-10 text-center text-text-2">No test failures yet.</div>;
  }
  const th = "px-4 py-2 text-left text-xs font-medium text-muted";
  return (
    <div className="overflow-x-auto">
      <table className="leaderboard w-full border-collapse">
        <thead>
          <tr className="border-b border-line">
            <th className={th}>Test</th>
            <th className={th}>Project</th>
            <th className={`col-status ${th}`}>Status</th>
            <th className={th}>Flakiness</th>
            <th className={`col-proof ${th}`}>Proof</th>
            <th className={th}>Clean streak</th>
            <th className={`col-actions ${th} text-right`}>Issue</th>
          </tr>
        </thead>
        <tbody>
          {failures.map((f) => {
            // A Test that failed and then passed in the same Run is a retry,
            // which is the flakiness signal the developer is looking for.
            const retried = f.status === "passed" && f.failed_attempts > 0;
            return (
              <tr key={f.test_id} className="border-b border-line last:border-b-0">
                <td className="px-4 py-2.5 align-top">
                  <div className="font-semibold [overflow-wrap:anywhere]">
                    {f.quarantined && <QuarantinedPill />}
                    {f.infra_suspect && <InfraSuspectPill />}
                    <button
                      type="button"
                      className="cursor-pointer text-left text-link hover:underline"
                      onClick={() => onOpenTest(f.test_id)}
                      title="Open this Test"
                    >
                      {breakable(f.name)}
                    </button>
                  </div>
                  <div className="text-xs text-muted [overflow-wrap:anywhere]">
                    {f.classname || f.suite}
                  </div>
                </td>
                <td className="px-4 py-2.5 align-top text-xs whitespace-nowrap text-text-2">
                  {f.project}
                </td>
                <td className="col-status px-4 py-2.5 align-top">
                  <span
                    className="inline-flex items-center gap-1.5 text-xs whitespace-nowrap text-text-2"
                    title={retried ? `Failed ${f.failed_attempts}× before passing` : undefined}
                  >
                    <StatusMark status={f.status} />
                    {retried ? "passed on retry" : f.status}
                  </span>
                  {f.failure_category && (
                    <span
                      className="ml-2 inline-block rounded border border-line px-1 text-[11px] text-text-2"
                      title="Likely cause, from failure messages"
                    >
                      likely: {f.failure_category}
                    </span>
                  )}
                </td>
                <td className="px-4 py-2.5 align-top">
                  <div>
                    <FlakinessCell score={f.flakiness_score} tier={f.tier} />
                  </div>
                </td>
                <ProvenCell count={f.confirmed_flake_count} />
                <td className="px-4 py-2.5 align-top text-xs tabular-nums text-text-2">
                  {f.clean_streak}
                </td>
                <td className="col-actions px-4 py-2.5 text-right align-top">
                  <IssuePill
                    number={f.github_issue_number}
                    url={f.github_issue_url}
                    closed={f.github_issue_closed}
                    className="text-xs"
                  />
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
      {truncated && (
        <div className="border-t border-line px-4 py-2 text-xs text-muted">
          {`Showing ${failures.length} of ${total}`}
          <span> failing tests — the endpoint caps the list.</span>
        </div>
      )}
    </div>
  );
}

/** The failed Jobs of one CI run attempt. */
function FailedJobsTable({
  jobs,
  onOpenJob,
}: {
  jobs: CiRunFailedJob[];
  onOpenJob: (jobId: number) => void;
}) {
  if (jobs.length === 0) {
    return <div className="px-4 py-10 text-center text-text-2">No failed jobs.</div>;
  }
  const th = "px-4 py-2 text-left text-xs font-medium text-muted";
  return (
    <div className="overflow-x-auto">
      <table className="leaderboard w-full border-collapse">
        <thead>
          <tr className="border-b border-line">
            <th className={th}>Pipeline / Job</th>
            <th className={`col-status ${th}`}>Outcome</th>
            <th className={th}>Flakiness</th>
            <th className={`col-actions ${th} text-right`}>CI job</th>
          </tr>
        </thead>
        <tbody>
          {jobs.map((j) => {
            const jobUrl = safeHttpUrl(j.url);
            return (
              <tr key={j.job_id} className="border-b border-line last:border-b-0">
                <td className="px-4 py-2.5 align-top">
                  <div className="text-xs text-muted [overflow-wrap:anywhere]">
                    {breakable(j.pipeline)}
                  </div>
                  <button
                    type="button"
                    className="cursor-pointer text-left font-semibold text-link hover:underline [overflow-wrap:anywhere]"
                    onClick={() => onOpenJob(j.job_id)}
                    title="Open this Job"
                  >
                    {breakable(j.name)}
                  </button>
                  {j.summary && <SummaryBadge className="ml-1.5" />}
                </td>
                <td className="col-status px-4 py-2.5 align-top">
                  <span className="inline-flex items-center gap-1.5 text-xs whitespace-nowrap text-text-2">
                    <StatusMark status="failed" size={9} />
                    {j.outcome}
                  </span>
                </td>
                <td className="px-4 py-2.5 align-top">
                  <div>
                    <FlakinessCell score={j.flakiness_score} tier={j.tier} />
                  </div>
                </td>
                <td className="col-actions px-4 py-2.5 text-right align-top">
                  {jobUrl ? (
                    <a
                      className="text-xs text-link underline-offset-2 hover:underline"
                      href={jobUrl}
                      target="_blank"
                      rel="noreferrer"
                      title="This Job execution in the CI provider"
                    >
                      CI job
                    </a>
                  ) : (
                    <span className="text-xs text-muted">—</span>
                  )}
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}

/** The endpoint answers one attempt at a time, so the picker is a number input. */
function AttemptPicker({
  attempt,
  loadedAttempt,
  onAttempt,
}: {
  attempt: number | null;
  loadedAttempt: number | null;
  onAttempt: (attempt: number | null) => void;
}) {
  return (
    <label className="flex items-center gap-2 text-xs text-text-2">
      Attempt
      <input
        type="number"
        min={1}
        className="control w-20 py-0.5 text-xs"
        value={attempt ?? loadedAttempt ?? ""}
        onChange={(e) => onAttempt(e.target.value === "" ? null : Number(e.target.value))}
      />
    </label>
  );
}

/**
 * One CI run attempt: its report counts, failing Tests and failed Jobs
 * (issue #26), rendered from the `run` arm of the App's one load bundle. The
 * view owns no load: a non-404 failure surfaces in the App's banner while the
 * last answered run stays on screen, because the shared load applies no answer
 * it did not receive.
 */
export function CiRunView({
  ciRun,
  attempt,
  run,
  onAttempt,
  onOpenTest,
  onOpenJob,
}: {
  repo: string;
  ciRun: string;
  attempt: number | null;
  run: CiRunLoad | null;
  onAttempt: (attempt: number | null) => void;
  onOpenTest: (testId: number) => void;
  onOpenJob: (jobId: number) => void;
}) {
  const failures = run?.state === "data" ? run.failures : null;

  const header = (title: string) => (
    <div className="flex flex-wrap items-center justify-between gap-3 border-b border-line px-4 py-3">
      <h2 className="text-[15px] font-semibold">{title}</h2>
      <AttemptPicker
        attempt={attempt}
        loadedAttempt={failures?.ci_run_attempt ?? null}
        onAttempt={onAttempt}
      />
    </div>
  );

  if (run?.state === "missing") {
    return (
      <section className="rounded-xl border border-line bg-surface">
        {header(`CI run ${ciRun}`)}
        <div className="px-4 py-10 text-center text-text-2">
          FlakeRadar has no reports for this CI run
          {attempt != null && <span className="text-muted"> (attempt {attempt}).</span>}
        </div>
      </section>
    );
  }

  // No answer yet, or the arm a no-run bundle answers: either way the bundle's
  // load is still open, and a failed one leaves this last answer standing while
  // the App's banner names the error.
  if (failures == null) {
    return (
      <section className="rounded-xl border border-line bg-surface">
        {header(`CI run ${ciRun}`)}
        <div className="px-4 py-10 text-center text-text-2">Loading…</div>
      </section>
    );
  }

  const { reports } = failures;
  return (
    <div className="flex flex-col gap-4">
      <section className="rounded-xl border border-line bg-surface">
        {header(`CI run ${failures.ci_run_id}`)}
        <div className="flex flex-wrap items-center gap-x-4 gap-y-1.5 border-b border-line px-4 py-2 text-xs">
          <span className="text-text-2">{plural(reports.processed, "report")} processed</span>
          {reports.pending > 0 && (
            <span role="status" className="text-signal">
              {`Still processing ${reports.pending} reports`}
            </span>
          )}
          {reports.failed > 0 && (
            <span role="alert" className="text-critical">
              {`${plural(reports.failed, "report")} failed to process`}
            </span>
          )}
        </div>
        <FailuresTable
          failures={failures.failures}
          total={failures.total_failures}
          truncated={failures.truncated}
          onOpenTest={onOpenTest}
        />
      </section>

      <section className="rounded-xl border border-line bg-surface">
        <div className="border-b border-line px-4 py-3">
          <h2 className="text-[15px] font-semibold">Failed jobs</h2>
        </div>
        <FailedJobsTable jobs={failures.failed_jobs} onOpenJob={onOpenJob} />
      </section>
    </div>
  );
}
