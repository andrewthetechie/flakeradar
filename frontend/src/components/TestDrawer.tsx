import type { History, TestCase } from "../api";
import { breakable } from "../breakable";
import { daysUntil } from "../format";
import { safeHttpUrl } from "../safeUrl";
import { IssueLink } from "./IssueLink";
import { Overlay } from "./Overlay";
import { BrokenPill, isAcknowledged } from "./resultCells";
import { TestDetail } from "./TestDetail";

/** Slide-over panel for one Test. The leaderboard keeps the full width. */
export function TestDrawer({
  testId,
  history,
  onClose,
  onToggleQuarantine,
  onToggleAcknowledge,
  onOpenJob,
  onOpenCiRun,
  canWrite = true,
}: {
  testId: number;
  history: History | null;
  onClose: () => void;
  onToggleQuarantine: (t: TestCase) => void;
  onToggleAcknowledge: (t: TestCase) => void;
  onOpenJob: (jobId: number) => void;
  onOpenCiRun: (repo: string, ciRun: string, attempt: number | null) => void;
  /** False for a read-only User: the Quarantine and Acknowledge buttons are
   *  hidden, not disabled (issue 430, story 27). Only the dashboard passes
   *  this; the default keeps today's controls for a bare test render. */
  canWrite?: boolean;
}) {
  const loaded = history != null && history.test.id === testId;
  const loc = history?.location;
  const locUrl = safeHttpUrl(loc?.url);
  return (
    <Overlay
      variant="drawer"
      label="Test detail"
      onClose={onClose}
      breadcrumb={loaded ? breakable(`${history.test.repo} / ${history.test.project}`) : "Loading…"}
    >
      {loaded && (
        <>
          <h2 className="text-lg font-semibold leading-snug [overflow-wrap:anywhere]">
            {history.test.broken && <BrokenPill />}
            {breakable(history.test.name)}
          </h2>
          <div className="mb-3 text-xs text-muted [overflow-wrap:anywhere]">
            {breakable(history.test.classname || history.test.suite)}
            {history.test.github_issue_number != null && (
              <>
                {" "}
                ·{" "}
                <IssueLink
                  number={history.test.github_issue_number}
                  url={history.test.github_issue_url}
                  closed={history.test.github_issue_closed}
                  className="text-link underline-offset-2 hover:underline"
                >
                  issue #{history.test.github_issue_number}
                </IssueLink>
              </>
            )}
          </div>
          <div className="mb-4 flex flex-wrap items-center justify-between gap-3">
            <div className="min-w-0 font-mono text-xs [overflow-wrap:anywhere]">
              {loc == null ? (
                <span className="font-sans text-muted">
                  Location not reported by the test runner
                </span>
              ) : locUrl ? (
                <a
                  className="text-link underline-offset-2 hover:underline"
                  href={locUrl}
                  target="_blank"
                  rel="noreferrer"
                >
                  {breakable(loc.path)}
                  {loc.line != null && `:${loc.line}`}
                </a>
              ) : (
                <span>
                  {breakable(loc.path)}
                  {loc.line != null && `:${loc.line}`}
                </span>
              )}
            </div>
            <div className="flex gap-2">
              {canWrite && (
                <button
                  type="button"
                  className="btn"
                  onClick={() => onToggleQuarantine(history.test)}
                >
                  {history.test.quarantined ? "Un-quarantine" : "Quarantine"}
                </button>
              )}
              {canWrite && (
                <button
                  type="button"
                  className="btn"
                  onClick={() => onToggleAcknowledge(history.test)}
                >
                  {isAcknowledged(history.test.acknowledged_until)
                    ? "Clear acknowledgement"
                    : "Acknowledge"}
                </button>
              )}
            </div>
          </div>
          {history.test.quarantined && (
            <div className="-mt-2 mb-4 text-xs text-muted [overflow-wrap:anywhere]">
              {history.test.quarantine_reason != null && (
                <div>Reason: {breakable(history.test.quarantine_reason)}</div>
              )}
              {history.test.quarantine_expires_at != null && (
                <div>expires in {daysUntil(history.test.quarantine_expires_at)} days</div>
              )}
            </div>
          )}
          {isAcknowledged(history.test.acknowledged_until) && (
            <div className="-mt-2 mb-4 text-xs text-muted [overflow-wrap:anywhere]">
              {history.test.acknowledge_reason != null && (
                <div>Reason: {breakable(history.test.acknowledge_reason)}</div>
              )}
              {history.test.acknowledged_until != null && (
                <div>acknowledged until {history.test.acknowledged_until}</div>
              )}
            </div>
          )}
          <TestDetail history={history} onOpenJob={onOpenJob} onOpenCiRun={onOpenCiRun} />
        </>
      )}
    </Overlay>
  );
}
