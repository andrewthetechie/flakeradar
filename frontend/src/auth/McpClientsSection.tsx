// The Account page's MCP clients section (PR 3): one grant per row, with its
// access, when it was connected and last used, and a disconnect behind a
// confirmation. When MCP sign-in is unavailable (no usable PUBLIC_URL), the
// endpoints answer 404 and the section is one line saying why.
import { useCallback, useEffect, useState } from "react";
import { formatWhen } from "../format";
import { ApiRequestError, disconnectMcpClient, fetchMcpClients, type McpClient } from "./api";
import { ConfirmDialog } from "./ConfirmDialog";
import { useConfirmAction } from "./useConfirmAction";

export function McpClientsSection() {
  const [clients, setClients] = useState<McpClient[] | null>(null);
  const [unavailable, setUnavailable] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [ending, setEnding] = useState<McpClient | null>(null);

  const reload = useCallback(async () => {
    try {
      setClients((await fetchMcpClients()).items);
      setUnavailable(false);
      setError(null);
    } catch (e) {
      if (e instanceof ApiRequestError && e.status === 404) {
        // No usable PUBLIC_URL: the MCP endpoints do not exist.
        setUnavailable(true);
        setClients(null);
        setError(null);
        return;
      }
      setError(e instanceof ApiRequestError ? e.detail : String(e));
    }
  }, []);

  useEffect(() => {
    void reload();
  }, [reload]);

  const confirm = useConfirmAction(() => setEnding(null));

  return (
    <section
      className="rounded-xl border border-line bg-surface px-4 py-4"
      aria-label="MCP clients"
    >
      <h2 className="text-[15px] font-semibold">MCP clients</h2>
      {unavailable ? (
        <p className="mt-1 text-sm text-text-2">
          MCP sign-in is unavailable: FLAKERADAR_PUBLIC_URL must be set to an https URL, or http on
          localhost.
        </p>
      ) : (
        <>
          <p className="mt-1 text-xs text-muted">
            Agents signed in through MCP. Disconnecting ends their access at once.
          </p>
          {error && (
            <p role="alert" className="mt-2 text-[13px] text-critical">
              {error}
            </p>
          )}
          {clients && clients.length === 0 && (
            <p className="mt-2 text-sm text-muted">No connected clients.</p>
          )}
          {clients && clients.length > 0 && (
            <div className="mt-2 overflow-x-auto">
              <table className="w-full text-left text-[13px]">
                <thead>
                  <tr className="border-b border-line text-xs text-muted">
                    <th scope="col" className="py-1.5 pr-3 font-medium">
                      Client
                    </th>
                    <th scope="col" className="py-1.5 pr-3 font-medium">
                      Access
                    </th>
                    <th scope="col" className="py-1.5 pr-3 font-medium">
                      Connected
                    </th>
                    <th scope="col" className="py-1.5 pr-3 font-medium">
                      Last used
                    </th>
                    <th scope="col" className="py-1.5 pr-0 font-medium text-right">
                      Disconnect
                    </th>
                  </tr>
                </thead>
                <tbody>
                  {clients.map((client) => (
                    <tr key={client.id} className="border-b border-line/60 align-top">
                      <td className="max-w-64 py-1.5 pr-3 font-medium [overflow-wrap:anywhere]">
                        {client.client_name}
                      </td>
                      <td className="py-1.5 pr-3">
                        {client.read_only ? "read-only" : "read + write"}
                      </td>
                      <td className="py-1.5 pr-3 whitespace-nowrap">
                        {formatWhen(client.created_at)}
                      </td>
                      <td className="py-1.5 pr-3 whitespace-nowrap">
                        {client.last_used_at ? formatWhen(client.last_used_at) : "never"}
                      </td>
                      <td className="py-1.5 pr-0 text-right">
                        <button
                          type="button"
                          className="btn"
                          onClick={() => setEnding(client)}
                          aria-label={`Disconnect ${client.client_name}`}
                        >
                          Disconnect
                        </button>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </>
      )}
      {ending && (
        <ConfirmDialog
          label={`Disconnect ${ending.client_name}`}
          body="The client's access ends at once. It can sign in again only when you approve it there."
          confirmText="Disconnect"
          busy={confirm.busy}
          error={confirm.error}
          onClose={() => setEnding(null)}
          onConfirm={() =>
            void confirm.run(async () => {
              await disconnectMcpClient(ending.id);
              await reload();
            })
          }
        />
      )}
    </section>
  );
}
