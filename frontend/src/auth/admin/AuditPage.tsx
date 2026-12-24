// /admin/audit (issue 430, audit stories): every Caller's recorded actions,
// filterable by caller kind and id, Repo, action, outcome and date — with the
// filters kept in the URL so an investigation is linkable — plus the reads tab
// (the per-day read counts) and the CSV export.
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Pagination } from "../../components/Pagination";
import { formatWhen } from "../../format";
import { useQueryState } from "../../urlState";
import { AdminNav } from "./AdminNav";
import { AdminError, AdminSection } from "./pieces";
import {
  auditCsvUrl,
  fetchAudit,
  fetchAuditReads,
  type AuditQuery,
  type AuditReadCount,
} from "../adminApi";
import { ApiRequestError, type AuditEvent } from "../api";
import { OutcomeMark } from "../ActivitySection";

const PAGE_SIZE = 25;

const CALLER_KINDS = ["user", "api_token", "cli", "system", "anonymous"] as const;
const OUTCOMES = ["ok", "denied", "failed"] as const;

// --- URL spelling ----------------------------------------------------------
//
// ?caller_kind=user&caller_id=7&repo=group/subgroup/name&action=login&outcome=denied
// &from=2026-07-01&to=2026-07-21&tab=reads&page=2
//
// Every field defaults to "any" (""), page 1, the events tab; a field at its
// default is left out of the query string, exactly as the dashboard's
// serializeViewState omits defaults.

interface AuditUrlState extends AuditQuery {
  tab: "events" | "reads";
  page: number;
}

function parseAuditSearch(search: string): AuditUrlState {
  const p = new URLSearchParams(search);
  const kind = p.get("caller_kind");
  const id = /^\d+$/.test(p.get("caller_id") ?? "") ? Number(p.get("caller_id")) : null;
  const outcome = p.get("outcome");
  const tab = p.get("tab");
  const page = /^\d+$/.test(p.get("page") ?? "") ? Math.max(1, Number(p.get("page"))) : 1;
  return {
    caller_kind: kind != null && (CALLER_KINDS as readonly string[]).includes(kind) ? kind : null,
    caller_id: id,
    repo: p.get("repo") || null,
    action: p.get("action") || null,
    outcome: outcome != null && (OUTCOMES as readonly string[]).includes(outcome) ? outcome : null,
    from: /^\d{4}-\d{2}-\d{2}$/.test(p.get("from") ?? "") ? p.get("from") : null,
    to: /^\d{4}-\d{2}-\d{2}$/.test(p.get("to") ?? "") ? p.get("to") : null,
    tab: tab === "reads" ? "reads" : "events",
    page,
  };
}

function serializeAuditState(s: AuditUrlState): string {
  const p = new URLSearchParams();
  if (s.caller_kind) p.set("caller_kind", s.caller_kind);
  if (s.caller_id != null) p.set("caller_id", String(s.caller_id));
  if (s.repo) p.set("repo", s.repo);
  if (s.action) p.set("action", s.action);
  if (s.outcome) p.set("outcome", s.outcome);
  if (s.from) p.set("from", s.from);
  if (s.to) p.set("to", s.to);
  if (s.tab !== "events") p.set("tab", s.tab);
  if (s.page !== 1) p.set("page", String(s.page));
  return p.toString();
}

export function AuditPage() {
  const [url, patchUrl] = useQueryState(parseAuditSearch, serializeAuditState);
  const [events, setEvents] = useState<AuditEvent[] | null>(null);
  const [reads, setReads] = useState<AuditReadCount[] | null>(null);
  const [total, setTotal] = useState(0);
  const [error, setError] = useState<string | null>(null);
  // The two text filters apply on Enter or blur, not per keystroke.
  const [repoDraft, setRepoDraft] = useState(url.repo ?? "");
  const [actionDraft, setActionDraft] = useState(url.action ?? "");
  // Newest request wins: the caller id field fetches per keystroke, and an
  // older reply must never overwrite a newer filter's results.
  const run = useRef(0);

  const query = useMemo<AuditQuery>(
    () => ({
      caller_kind: url.caller_kind,
      caller_id: url.caller_id,
      repo: url.repo,
      action: url.action,
      outcome: url.outcome,
      from: url.from,
      to: url.to,
    }),
    [url.caller_kind, url.caller_id, url.repo, url.action, url.outcome, url.from, url.to],
  );

  const reload = useCallback(async () => {
    const token = ++run.current;
    const offset = (url.page - 1) * PAGE_SIZE;
    try {
      if (url.tab === "reads") {
        const page = await fetchAuditReads(query, PAGE_SIZE, offset);
        if (token !== run.current) return;
        setReads(page.items);
        setTotal(page.total);
        setEvents(null);
      } else {
        const page = await fetchAudit(query, PAGE_SIZE, offset);
        if (token !== run.current) return;
        setEvents(page.items);
        setTotal(page.total);
        setReads(null);
      }
      setError(null);
    } catch (e) {
      if (token !== run.current) return;
      setError(e instanceof ApiRequestError ? e.detail : String(e));
    }
  }, [query, url.page, url.tab]);

  useEffect(() => {
    void reload();
  }, [reload]);

  useEffect(() => {
    setRepoDraft(url.repo ?? "");
    setActionDraft(url.action ?? "");
  }, [url.repo, url.action]);

  // A filter change resets the page: the patch carries page: 1 beside the
  // changed field, so the URL never holds page=1.
  const setFilter = (patch: Partial<AuditUrlState>) => patchUrl({ ...patch, page: 1 });

  /** Applies a draft only when it differs from the filter in the URL, so a
   *  plain focus-and-blur neither pushes history nor resets the page. */
  const applyDraft = (field: "repo" | "action", draft: string) => {
    const value = draft.trim() || null;
    if ((url[field] ?? "") === (value ?? "")) return;
    setFilter({ [field]: value } as Partial<AuditUrlState>);
  };

  return (
    <div>
      <h1 className="mb-3 text-lg font-semibold tracking-tight">Audit log</h1>
      <AdminNav current="/admin/audit" />
      <AdminSection
        title={url.tab === "reads" ? "Reads" : "Actions"}
        hint={
          url.tab === "reads"
            ? "Read API calls, counted per day, Caller and action."
            : "Every write, login, refusal and admin change, with its Caller."
        }
        actions={
          <div className="flex items-center gap-2">
            <TabLink
              active={url.tab === "events"}
              onClick={() => setFilter({ tab: "events" })}
              label="Actions"
            />
            <TabLink
              active={url.tab === "reads"}
              onClick={() => setFilter({ tab: "reads" })}
              label="Reads"
            />
            {url.tab === "events" && (
              <a className="btn py-1.5 text-sm" href={auditCsvUrl(query)}>
                Download CSV
              </a>
            )}
          </div>
        }
      >
        <form
          className="flex flex-wrap items-end gap-x-3 gap-y-2 border-b border-line px-4 py-3 text-xs text-text-2"
          onSubmit={(e) => e.preventDefault()}
        >
          <label className="block">
            Caller kind
            <select
              className="control mt-1 text-xs"
              value={url.caller_kind ?? ""}
              onChange={(e) => setFilter({ caller_kind: e.target.value || null })}
            >
              <option value="">any</option>
              {CALLER_KINDS.map((kind) => (
                <option key={kind} value={kind}>
                  {kind}
                </option>
              ))}
            </select>
          </label>
          <label className="block">
            Caller id
            <input
              className="control mt-1 w-20 font-mono text-xs"
              inputMode="numeric"
              value={url.caller_id ?? ""}
              onChange={(e) => {
                const raw = e.target.value.trim();
                setFilter({ caller_id: /^\d+$/.test(raw) ? Number(raw) : null });
              }}
            />
          </label>
          <label className="block">
            Repo
            <input
              className="control mt-1 w-40 font-mono text-xs"
              value={repoDraft}
              spellCheck={false}
              placeholder="owner/name or group/subgroup/name"
              onChange={(e) => setRepoDraft(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") {
                  e.preventDefault();
                  applyDraft("repo", repoDraft);
                }
              }}
              onBlur={() => applyDraft("repo", repoDraft)}
            />
          </label>
          <label className="block">
            Action
            <input
              className="control mt-1 w-36 font-mono text-xs"
              value={actionDraft}
              spellCheck={false}
              placeholder="login"
              list="audit-actions"
              onChange={(e) => setActionDraft(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") {
                  e.preventDefault();
                  applyDraft("action", actionDraft);
                }
              }}
              onBlur={() => applyDraft("action", actionDraft)}
            />
            <datalist id="audit-actions">
              {COMMON_ACTIONS.map((action) => (
                <option key={action} value={action} />
              ))}
            </datalist>
          </label>
          <label className="block">
            Outcome
            <select
              className="control mt-1 text-xs"
              value={url.outcome ?? ""}
              onChange={(e) => setFilter({ outcome: e.target.value || null })}
            >
              <option value="">any</option>
              {OUTCOMES.map((outcome) => (
                <option key={outcome} value={outcome}>
                  {outcome}
                </option>
              ))}
            </select>
          </label>
          <label className="block">
            From
            <input
              type="date"
              className="control mt-1 font-mono text-xs"
              value={url.from ?? ""}
              onChange={(e) => setFilter({ from: e.target.value || null })}
            />
          </label>
          <label className="block">
            To
            <input
              type="date"
              className="control mt-1 font-mono text-xs"
              value={url.to ?? ""}
              onChange={(e) => setFilter({ to: e.target.value || null })}
            />
          </label>
        </form>
        <AdminError message={error} />
        {error == null && events != null && events.length === 0 && (
          <p className="px-4 py-3 text-sm text-muted">No entries for these filters.</p>
        )}
        {error == null && reads != null && reads.length === 0 && (
          <p className="px-4 py-3 text-sm text-muted">No reads for these filters.</p>
        )}
        {events != null && events.length > 0 && (
          <div className="overflow-x-auto">
            <table className="w-full text-left text-[13px]">
              <thead>
                <tr className="border-b border-line text-xs text-muted">
                  <th scope="col" className="px-4 py-1.5 font-medium">
                    When
                  </th>
                  <th scope="col" className="px-4 py-1.5 font-medium">
                    Caller
                  </th>
                  <th scope="col" className="px-4 py-1.5 font-medium">
                    Action
                  </th>
                  <th scope="col" className="px-4 py-1.5 font-medium">
                    Repo
                  </th>
                  <th scope="col" className="px-4 py-1.5 font-medium">
                    Target
                  </th>
                  <th scope="col" className="px-4 py-1.5 font-medium">
                    Outcome
                  </th>
                  <th scope="col" className="px-4 py-1.5 font-medium">
                    Client
                  </th>
                  <th scope="col" className="px-4 py-1.5 font-medium">
                    IP
                  </th>
                </tr>
              </thead>
              <tbody>
                {events.map((event) => (
                  <EventRow key={event.id} event={event} />
                ))}
              </tbody>
            </table>
          </div>
        )}
        {reads != null && reads.length > 0 && (
          <div className="overflow-x-auto">
            <table className="w-full text-left text-[13px]">
              <thead>
                <tr className="border-b border-line text-xs text-muted">
                  <th scope="col" className="px-4 py-1.5 font-medium">
                    Day
                  </th>
                  <th scope="col" className="px-4 py-1.5 font-medium">
                    Caller
                  </th>
                  <th scope="col" className="px-4 py-1.5 font-medium">
                    Action
                  </th>
                  <th scope="col" className="px-4 py-1.5 font-medium">
                    Repo
                  </th>
                  <th scope="col" className="px-4 py-1.5 font-medium text-right">
                    Calls
                  </th>
                </tr>
              </thead>
              <tbody>
                {reads.map((read, i) => (
                  <tr key={i} className="border-b border-line/60">
                    <td className="px-4 py-1.5 whitespace-nowrap">{read.day}</td>
                    <td className="px-4 py-1.5">
                      {read.caller_name}
                      <span className="ml-1 text-[11px] text-muted">{read.caller_kind}</span>
                    </td>
                    <td className="px-4 py-1.5 font-mono text-xs">{read.action}</td>
                    <td className="px-4 py-1.5 font-mono text-xs">{read.repo ?? "—"}</td>
                    <td className="px-4 py-1.5 text-right tabular-nums">{read.count}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
        {total > PAGE_SIZE && (
          <Pagination
            page={url.page}
            pageSize={PAGE_SIZE}
            total={total}
            onPage={(p) => patchUrl({ page: p })}
          />
        )}
      </AdminSection>
    </div>
  );
}

/** The events tab's actions, offered as datalist hints (the contract's list). */
const COMMON_ACTIONS = [
  "login",
  "login.challenge_failed",
  "login.second_factor_required",
  "auth.refused",
  "logout",
  "password.change",
  "totp.enable",
  "totp.disable",
  "totp.recovery_used",
  "session.end",
  "user.create",
  "user.update",
  "user.disable",
  "user.enable",
  "user.delete",
  "token.create",
  "token.update",
  "token.rotate",
  "token.revoke",
  "report.upload",
  "report.delete",
  "test.quarantine",
  "test.unquarantine",
  "test.acknowledge",
  "job.acknowledge",
  "issue.link",
  "issue.unlink",
  "repo.delete",
  "project.delete",
  "tracker.create",
  "tracker.update",
  "tracker.credential",
  "tracker.disable",
  "tracker.enable",
  "tracker.delete",
  "repo.assign",
  "audit.export",
  "read.tests",
  "read.summary",
];

function TabLink({
  active,
  onClick,
  label,
}: {
  active: boolean;
  onClick: () => void;
  label: string;
}) {
  return (
    <button
      type="button"
      className={active ? "btn border-baseline text-text" : "btn"}
      aria-pressed={active}
      onClick={onClick}
    >
      {label}
    </button>
  );
}

/** One event row: the Caller spelled "name (kind)", the secret hint when the
 *  entry names a token secret, and the detail JSON folded into the target
 *  column when there is one. */
function EventRow({ event }: { event: AuditEvent }) {
  const detail = event.detail ? JSON.stringify(event.detail) : null;
  return (
    <tr className="border-b border-line/60 align-top">
      <td className="px-4 py-1.5 whitespace-nowrap">{formatWhen(event.at)}</td>
      <td className="px-4 py-1.5">
        {event.caller_name}
        <span className="ml-1 text-[11px] text-muted">{event.caller_kind}</span>
        {event.secret_id != null && (
          <span className="ml-1 text-[11px] text-muted">secret #{event.secret_id}</span>
        )}
      </td>
      <td className="px-4 py-1.5 font-mono text-xs">{event.action}</td>
      <td className="px-4 py-1.5 font-mono text-xs">{event.repo ?? "—"}</td>
      <td className="max-w-64 px-4 py-1.5 font-mono text-xs [overflow-wrap:anywhere]">
        {event.target ?? detail ?? "—"}
      </td>
      <td className="px-4 py-1.5">
        <OutcomeMark outcome={event.outcome} />
      </td>
      <td className="px-4 py-1.5 text-xs">{event.client_name ?? "—"}</td>
      <td className="px-4 py-1.5 font-mono text-xs">{event.ip ?? "—"}</td>
    </tr>
  );
}
