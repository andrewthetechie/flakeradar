// The Account page's own activity (story 44): this user's logins and MCP
// connections, from /api/account/activity, paged by limit/offset.
import { useCallback, useEffect, useState } from "react";
import { Pagination } from "../components/Pagination";
import { formatWhen } from "../format";
import { ApiRequestError, fetchActivity, type EventPage } from "./api";

const PAGE_SIZE = 20;

export function ActivitySection() {
  const [page, setPage] = useState<EventPage | null>(null);
  const [offset, setOffset] = useState(0);
  const [error, setError] = useState<string | null>(null);

  const reload = useCallback(async () => {
    try {
      setPage(await fetchActivity(PAGE_SIZE, offset));
      setError(null);
    } catch (e) {
      setError(e instanceof ApiRequestError ? e.detail : String(e));
    }
  }, [offset]);

  useEffect(() => {
    void reload();
  }, [reload]);

  return (
    <section className="rounded-xl border border-line bg-surface" aria-label="Your activity">
      <div className="border-b border-line px-4 py-3">
        <h2 className="text-[15px] font-semibold">Your activity</h2>
        <p className="mt-0.5 text-xs text-muted">Your sign-ins and MCP client connections.</p>
      </div>
      {error && (
        <p role="alert" className="px-4 py-3 text-[13px] text-critical">
          {error}
        </p>
      )}
      {page && page.items.length === 0 && (
        <p className="px-4 py-3 text-sm text-muted">Nothing recorded yet.</p>
      )}
      {page && page.items.length > 0 && (
        <div className="overflow-x-auto">
          <table className="w-full text-left text-[13px]">
            <thead>
              <tr className="border-b border-line text-xs text-muted">
                <th scope="col" className="px-4 py-1.5 font-medium">
                  When
                </th>
                <th scope="col" className="px-4 py-1.5 font-medium">
                  Action
                </th>
                <th scope="col" className="px-4 py-1.5 font-medium">
                  Client
                </th>
                <th scope="col" className="px-4 py-1.5 font-medium">
                  Outcome
                </th>
                <th scope="col" className="px-4 py-1.5 font-medium">
                  IP
                </th>
              </tr>
            </thead>
            <tbody>
              {page.items.map((event) => (
                <tr key={event.id} className="border-b border-line/60">
                  <td className="px-4 py-1.5 whitespace-nowrap">{formatWhen(event.at)}</td>
                  <td className="px-4 py-1.5 font-mono text-xs">{event.action}</td>
                  <td className="px-4 py-1.5 text-xs">{event.client_name ?? event.caller_name}</td>
                  <td className="px-4 py-1.5">
                    <OutcomeMark outcome={event.outcome} />
                  </td>
                  <td className="px-4 py-1.5 font-mono text-xs">{event.ip ?? "—"}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      {page && page.total > PAGE_SIZE && (
        <Pagination
          page={Math.floor(offset / PAGE_SIZE) + 1}
          pageSize={PAGE_SIZE}
          total={page.total}
          onPage={(p) => setOffset((p - 1) * PAGE_SIZE)}
        />
      )}
    </section>
  );
}

/** ok renders nothing (the ordinary case); denied and failed are marked. */
export function OutcomeMark({ outcome }: { outcome: string }) {
  if (outcome === "ok") return <span className="text-xs text-muted">ok</span>;
  return (
    <span className="rounded border border-critical/60 bg-critical/10 px-1 py-0.5 text-[11px] text-critical">
      {outcome}
    </span>
  );
}
