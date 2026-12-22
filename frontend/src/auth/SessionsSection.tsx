// The Account page's sessions section (story 23): every active session of this
// user, the current one marked, each endable. Ending the current session is a
// sign-out; the refresh that follows answers no user and the shell routes to
// /login on its own.
import { useCallback, useEffect, useState } from "react";
import { formatWhen } from "../format";
import { ApiRequestError, endSession, fetchSessions, type SessionInfo } from "./api";
import { ConfirmDialog } from "./ConfirmDialog";
import { useConfirmAction } from "./useConfirmAction";

export function SessionsSection() {
  const [sessions, setSessions] = useState<SessionInfo[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [ending, setEnding] = useState<SessionInfo | null>(null);

  const reload = useCallback(async () => {
    try {
      setSessions((await fetchSessions()).items);
      setError(null);
    } catch (e) {
      setError(e instanceof ApiRequestError ? e.detail : String(e));
    }
  }, []);

  useEffect(() => {
    void reload();
  }, [reload]);

  const confirm = useConfirmAction(() => setEnding(null));

  return (
    <section className="rounded-xl border border-line bg-surface px-4 py-4" aria-label="Sessions">
      <h2 className="text-[15px] font-semibold">Sessions</h2>
      <p className="mt-1 text-xs text-muted">
        Browsers and agents signed in as you. Ending one signs it out. Connected MCP clients stay
        connected. Disconnect them under MCP clients below.
      </p>
      {error && (
        <p role="alert" className="mt-2 text-[13px] text-critical">
          {error}
        </p>
      )}
      {sessions && sessions.length === 0 && <p className="mt-2 text-sm text-muted">No sessions.</p>}
      {sessions && sessions.length > 0 && (
        <div className="mt-2 overflow-x-auto">
          <table className="w-full text-left text-[13px]">
            <thead>
              <tr className="border-b border-line text-xs text-muted">
                <th scope="col" className="py-1.5 pr-3 font-medium">
                  Signed in
                </th>
                <th scope="col" className="py-1.5 pr-3 font-medium">
                  Last seen
                </th>
                <th scope="col" className="py-1.5 pr-3 font-medium">
                  IP
                </th>
                <th scope="col" className="py-1.5 pr-3 font-medium">
                  User agent
                </th>
                <th scope="col" className="py-1.5 pr-3 font-medium text-right">
                  End
                </th>
              </tr>
            </thead>
            <tbody>
              {sessions.map((s) => (
                <tr key={s.id} className="border-b border-line/60 align-top">
                  <td className="py-1.5 pr-3 whitespace-nowrap">
                    {formatWhen(s.created_at)}
                    {s.current && (
                      <span className="ml-1.5 rounded border border-line bg-surface-2 px-1 py-0.5 text-[11px] text-text-2">
                        this session
                      </span>
                    )}
                  </td>
                  <td className="py-1.5 pr-3 whitespace-nowrap">{formatWhen(s.last_seen_at)}</td>
                  <td className="py-1.5 pr-3 font-mono text-xs">{s.ip ?? "—"}</td>
                  <td className="max-w-80 py-1.5 pr-3 text-xs text-muted [overflow-wrap:anywhere]">
                    {s.user_agent ?? "—"}
                  </td>
                  <td className="py-1.5 pr-0 text-right">
                    <button
                      type="button"
                      className="btn"
                      onClick={() => setEnding(s)}
                      aria-label={`End session signed in at ${formatWhen(s.created_at)}`}
                    >
                      End
                    </button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      {ending && (
        <ConfirmDialog
          label="End this session"
          body={
            <>
              The browser or agent signed in at {formatWhen(ending.created_at)} is signed out.
              {ending.current &&
                " This is the session you are using; you will land on the sign-in page."}
            </>
          }
          confirmText="End session"
          busy={confirm.busy}
          error={confirm.error}
          onClose={() => setEnding(null)}
          onConfirm={() =>
            void confirm.run(async () => {
              await endSession(ending.id);
              await reload();
            })
          }
        />
      )}
    </section>
  );
}
