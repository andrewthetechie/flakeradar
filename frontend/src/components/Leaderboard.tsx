import type { Scope, TestCase } from "../api";
import { breakable } from "../breakable";
import {
  FlakinessCell,
  ProvenCell,
  ImpactCell,
  BrokenPill,
  QuarantinedPill,
  AcknowledgedPill,
  StatusIssueCell,
} from "./resultCells";

/** Where a row lives, shown only when the view spans more than that. */
export function scopeLabel(t: TestCase, scope: Scope): string | null {
  if (!scope.repo) return `${t.repo} · ${t.project}`;
  if (!scope.project) return t.project;
  return null;
}

export function Leaderboard({
  tests,
  scope,
  showStable,
  search = "",
  narrowed = false,
  selectedId,
  onSelect,
  onToggleQuarantine,
  canWrite = true,
}: {
  tests: TestCase[];
  scope: Scope;
  showStable: boolean;
  search?: string;
  /** True when a URL filter other than the search box emptied the list. */
  narrowed?: boolean;
  selectedId: number | null;
  onSelect: (id: number) => void;
  onToggleQuarantine: (t: TestCase) => void;
  /** False for a read-only User: the Quarantine column and its buttons are
   *  hidden, not disabled (issue 430, story 27). Only the dashboard passes
   *  this; the default keeps today's controls for a bare test render. */
  canWrite?: boolean;
}) {
  if (tests.length === 0) {
    return (
      <div className="px-4 py-10 text-center text-text-2">
        {search || narrowed ? (
          <>No tests match.</>
        ) : showStable ? (
          <>
            No test data yet. POST a JUnit XML report to{" "}
            <code className="font-mono text-text">/api/ingest</code> — see the README for the
            one-line CI snippet.
          </>
        ) : (
          <>No flaky or suspect tests in this view. Tick “Show stable tests” to list every test.</>
        )}
      </div>
    );
  }
  const th = "px-4 py-2 text-left text-xs font-medium text-muted";
  return (
    <table className="leaderboard w-full border-collapse">
      <thead>
        <tr className="border-b border-line">
          <th className={th}>Test</th>
          <th className={th}>Flakiness</th>
          <th className={`col-proof ${th}`}>Proof</th>
          <th className={`col-impact ${th}`}>Impact</th>
          <th className={`col-status ${th}`}>Last status</th>
          {canWrite && <th className={`col-actions ${th} text-right`}>Quarantine</th>}
        </tr>
      </thead>
      <tbody>
        {tests.map((t) => {
          const label = scopeLabel(t, scope);
          const selected = t.id === selectedId;
          return (
            <tr
              key={t.id}
              className={`cursor-pointer border-b border-line last:border-b-0 hover:bg-surface-2 ${
                selected ? "bg-surface-2 shadow-[inset_3px_0_0_var(--signal)]" : ""
              }`}
              onClick={() => onSelect(t.id)}
            >
              <td className="px-4 py-2.5 align-top">
                {label && <div className="text-xs text-link [overflow-wrap:anywhere]">{label}</div>}
                <div className="font-semibold [overflow-wrap:anywhere]">
                  {t.broken && <BrokenPill />}
                  {t.quarantined && <QuarantinedPill />}
                  <AcknowledgedPill until={t.acknowledged_until} />
                  {breakable(t.name)}
                </div>
                <div className="text-xs text-muted [overflow-wrap:anywhere]">
                  {t.classname || t.suite}
                </div>
              </td>
              <td className="px-4 py-2.5 align-top">
                <FlakinessCell
                  score={t.flakiness_score}
                  tier={t.tier}
                  trend={t.trend}
                  category={t.failure_category}
                />
              </td>
              <ProvenCell count={t.confirmed_flake_count} />
              <ImpactCell
                runs={t.impacted_runs}
                branches={t.impacted_branches}
                seconds={t.time_lost_seconds}
              />
              <StatusIssueCell
                status={t.last_status}
                issueNumber={t.github_issue_number}
                issueUrl={t.github_issue_url}
                issueClosed={t.github_issue_closed}
              />
              {canWrite && (
                <td className="col-actions px-4 py-2.5 text-right align-top">
                  <button
                    type="button"
                    className="btn whitespace-nowrap"
                    onClick={(e) => {
                      e.stopPropagation();
                      onToggleQuarantine(t);
                    }}
                  >
                    {t.quarantined ? "Un-quarantine" : "Quarantine"}
                  </button>
                </td>
              )}
            </tr>
          );
        })}
      </tbody>
    </table>
  );
}
