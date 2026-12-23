// /admin/users (issue 430, stories 20, 24-27): the table, create, edit of
// access and Scope, disable/enable, the password reset, the 2FA reset, and
// delete with a typed confirmation. A refused change — the last active admin,
// mostly — announces the server's detail in place.
import { useCallback, useEffect, useState } from "react";
import { Overlay } from "../../components/Overlay";
import { Pagination } from "../../components/Pagination";
import { formatWhen } from "../../format";
import { useQueryState } from "../../urlState";
import { AdminNav } from "./AdminNav";
import { AccessPill, AdminError, AdminSection } from "./pieces";
import { scopeSentence } from "./scopeSentence";
import {
  adminResetTotp,
  adminSetPassword,
  createUser,
  disableUser,
  enableUser,
  deleteUser,
  fetchUsers,
  updateUser,
  createdBy,
  type AdminUser,
  type UserPage,
} from "../adminApi";
import type { AccessLevel } from "../api";
import { ApiRequestError } from "../api";
import { useAuth } from "../AuthContext";
import { ConfirmDialog } from "../ConfirmDialog";
import { useConfirmAction } from "../useConfirmAction";
import { ScopeEditor } from "../ScopeEditor";

const LEVELS: readonly AccessLevel[] = ["read", "write", "admin"];
const PAGE_SIZE = 25;

/** The page number, kept in the URL as the audit page keeps its filters.
 *  The state is a one-field record: `useQueryState`'s patch merges objects. */
interface ListUrl {
  page: number;
}

function parseListUrl(search: string): ListUrl {
  const raw = new URLSearchParams(search).get("page");
  return { page: /^\d+$/.test(raw ?? "") && Number(raw) >= 1 ? Number(raw) : 1 };
}

function serializeListUrl(s: ListUrl): string {
  return s.page === 1 ? "" : `page=${s.page}`;
}

export function UsersPage() {
  const { me } = useAuth();
  const [{ page: pageNumber }, setPageNumber] = useQueryState(parseListUrl, serializeListUrl);
  const [page, setPage] = useState<UserPage | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  const [editing, setEditing] = useState<AdminUser | null>(null);
  const [confirming, setConfirming] = useState<{
    kind: "delete" | "disable" | "enable" | "reset-totp";
    user: AdminUser;
  } | null>(null);
  const [resetting, setResetting] = useState<AdminUser | null>(null);

  const reload = useCallback(async () => {
    try {
      setPage(await fetchUsers(PAGE_SIZE, (pageNumber - 1) * PAGE_SIZE));
      setError(null);
    } catch (e) {
      setError(e instanceof ApiRequestError ? e.detail : String(e));
    }
  }, [pageNumber]);

  useEffect(() => {
    void reload();
  }, [reload]);

  const confirm = useConfirmAction(() => setConfirming(null));

  return (
    <div>
      <h1 className="mb-3 text-lg font-semibold tracking-tight">Users</h1>
      <AdminNav current="/admin/users" />
      <AdminError message={error} />
      <AdminSection
        title="All users"
        hint="Access level and Scope; the last active admin cannot be removed."
        actions={
          <button type="button" className="btn py-1.5 text-sm" onClick={() => setCreating(true)}>
            Create user
          </button>
        }
      >
        {page && page.items.length === 0 && (
          <p className="px-4 py-3 text-sm text-muted">No users yet.</p>
        )}
        {page && page.items.length > 0 && (
          <div className="overflow-x-auto">
            <table className="w-full text-left text-[13px]">
              <thead>
                <tr className="border-b border-line text-xs text-muted">
                  <th scope="col" className="px-4 py-1.5 font-medium">
                    Username
                  </th>
                  <th scope="col" className="px-4 py-1.5 font-medium">
                    Access
                  </th>
                  <th scope="col" className="px-4 py-1.5 font-medium">
                    Scope
                  </th>
                  <th scope="col" className="px-4 py-1.5 font-medium">
                    Status
                  </th>
                  <th scope="col" className="px-4 py-1.5 font-medium">
                    2FA
                  </th>
                  <th scope="col" className="px-4 py-1.5 font-medium">
                    Last login
                  </th>
                  <th scope="col" className="px-4 py-1.5 font-medium text-right">
                    Actions
                  </th>
                </tr>
              </thead>
              <tbody>
                {page.items.map((user) => (
                  <tr key={user.id} className="border-b border-line/60 align-top">
                    <td className="px-4 py-1.5 font-medium">
                      {user.username}
                      <div className="text-[11px] font-normal text-muted">
                        by {createdBy(user) || "—"}, {formatWhen(user.created_at)}
                      </div>
                    </td>
                    <td className="px-4 py-1.5">
                      <AccessPill level={user.access_level} />
                    </td>
                    <td className="max-w-72 px-4 py-1.5">
                      {scopeSentence(user.all_repos, user.repos)}
                    </td>
                    <td className="px-4 py-1.5">
                      {user.disabled_at ? (
                        <span className="text-critical">disabled</span>
                      ) : (
                        <span className="text-muted">active</span>
                      )}
                    </td>
                    <td className="px-4 py-1.5">
                      {user.totp_enabled ? "on" : "—"}
                      {user.second_factor_blocked && (
                        <div className="text-[11px] text-critical">
                          codes blocked: too many wrong ones. Reset 2FA to lift it.
                        </div>
                      )}
                    </td>
                    <td className="px-4 py-1.5 whitespace-nowrap">
                      {user.last_login_at ? formatWhen(user.last_login_at) : "never"}
                    </td>
                    <td className="px-4 py-1.5">
                      <div className="flex flex-wrap justify-end gap-1">
                        <button type="button" className="btn" onClick={() => setEditing(user)}>
                          Edit
                        </button>
                        {user.disabled_at ? (
                          <button
                            type="button"
                            className="btn"
                            onClick={() => setConfirming({ kind: "enable", user })}
                          >
                            Enable
                          </button>
                        ) : (
                          user.id !== me.id && (
                            <button
                              type="button"
                              className="btn"
                              onClick={() => setConfirming({ kind: "disable", user })}
                            >
                              Disable
                            </button>
                          )
                        )}
                        <button type="button" className="btn" onClick={() => setResetting(user)}>
                          Set password
                        </button>
                        {(user.totp_enabled || user.second_factor_blocked) && (
                          <button
                            type="button"
                            className="btn"
                            onClick={() => setConfirming({ kind: "reset-totp", user })}
                          >
                            Reset 2FA
                          </button>
                        )}
                        <button
                          type="button"
                          className="btn border-critical/60 text-critical"
                          onClick={() => setConfirming({ kind: "delete", user })}
                        >
                          Delete
                        </button>
                      </div>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
        {page && page.total > PAGE_SIZE && (
          <Pagination
            page={pageNumber}
            pageSize={PAGE_SIZE}
            total={page.total}
            onPage={(p) => setPageNumber({ page: p })}
          />
        )}
      </AdminSection>

      {creating && (
        <UserFormDialog
          label="Create user"
          onClose={() => setCreating(false)}
          onSaved={async () => {
            setCreating(false);
            await reload();
          }}
        />
      )}
      {editing && (
        <UserFormDialog
          label={`Edit ${editing.username}`}
          user={editing}
          onClose={() => setEditing(null)}
          onSaved={async () => {
            setEditing(null);
            await reload();
          }}
        />
      )}
      {resetting && (
        <ResetPasswordDialog user={resetting} onClose={() => setResetting(null)} onSaved={reload} />
      )}
      {confirming && (
        <ConfirmDialog
          label={
            confirming.kind === "delete"
              ? `Delete ${confirming.user.username}`
              : confirming.kind === "disable"
                ? `Disable ${confirming.user.username}`
                : confirming.kind === "enable"
                  ? `Enable ${confirming.user.username}`
                  : `Reset 2FA for ${confirming.user.username}`
          }
          body={confirmBody(confirming)}
          confirmText={
            confirming.kind === "delete"
              ? "Delete user"
              : confirming.kind === "disable"
                ? "Disable"
                : confirming.kind === "enable"
                  ? "Enable"
                  : "Reset 2FA"
          }
          typeToConfirm={confirming.kind === "delete" ? confirming.user.username : undefined}
          busy={confirm.busy}
          error={confirm.error}
          onClose={() => setConfirming(null)}
          onConfirm={() =>
            void confirm.run(async () => {
              const { kind, user } = confirming;
              if (kind === "delete") await deleteUser(user.id);
              else if (kind === "disable") await disableUser(user.id);
              else if (kind === "enable") await enableUser(user.id);
              else await adminResetTotp(user.id);
              await reload();
            })
          }
        />
      )}
    </div>
  );
}

function confirmBody({ kind, user }: { kind: string; user: AdminUser }) {
  if (kind === "delete")
    return (
      <>
        The sign-in of <strong>{user.username}</strong> is removed, with their sessions, 2FA and MCP
        connections. Their audit history stays readable. This cannot be undone.
      </>
    );
  if (kind === "disable")
    return (
      <>
        <strong>{user.username}</strong> can no longer sign in; their sessions end now. Enable
        brings the account back.
      </>
    );
  if (kind === "enable")
    return (
      <>
        <strong>{user.username}</strong> can sign in again.
      </>
    );
  return (
    <>
      The authenticator secret of <strong>{user.username}</strong> is deleted; they can set up 2FA
      again from their account page.
    </>
  );
}

/** The create/edit dialog: username and password on create; access level and
 *  Scope editable in both. An admin always has all repos, so the editor hides
 *  for admins on both sides (the contract fixes that field for them). */
function UserFormDialog({
  label,
  user,
  onClose,
  onSaved,
}: {
  label: string;
  user?: AdminUser;
  onClose: () => void;
  onSaved: () => Promise<void>;
}) {
  const [username, setUsername] = useState(user?.username ?? "");
  const [password, setPassword] = useState("");
  const [accessLevel, setAccessLevel] = useState<AccessLevel>(user?.access_level ?? "read");
  const [allRepos, setAllRepos] = useState(user?.all_repos ?? false);
  const [repos, setRepos] = useState<string[]>(user?.repos ?? []);
  const [error, setError] = useState<string | null>(null);
  const [working, setWorking] = useState(false);
  const admin = accessLevel === "admin";
  const effectiveAll = admin ? true : allRepos;
  const scopeReady = effectiveAll || repos.length > 0;
  const ready = username.trim() !== "" && (user != null || password.length > 0) && scopeReady;

  const save = async () => {
    setWorking(true);
    setError(null);
    try {
      if (user == null) {
        await createUser({
          username: username.trim(),
          password,
          access_level: accessLevel,
          all_repos: effectiveAll,
          repos: effectiveAll ? [] : repos,
        });
      } else {
        await updateUser(user.id, {
          access_level: accessLevel,
          all_repos: effectiveAll,
          repos: effectiveAll ? [] : repos,
        });
      }
      await onSaved();
    } catch (e) {
      setError(e instanceof ApiRequestError ? e.detail : String(e));
    } finally {
      setWorking(false);
    }
  };

  return (
    <Overlay variant="modal" label={label} onClose={onClose}>
      <h2 className="mb-3 text-base font-semibold">{label}</h2>
      {error && <AdminError message={error} />}
      <div className="flex flex-col gap-3">
        {user == null ? (
          <>
            <label className="block text-xs text-text-2">
              Username
              <input
                className="control mt-1 w-full font-mono"
                value={username}
                spellCheck={false}
                autoComplete="off"
                onChange={(e) => setUsername(e.target.value)}
              />
            </label>
            <label className="block text-xs text-text-2">
              Initial password
              <input
                className="control mt-1 w-full"
                type="password"
                autoComplete="new-password"
                value={password}
                onChange={(e) => setPassword(e.target.value)}
              />
              <span className="mt-1 block text-[11px] text-muted">
                The user must replace it at first sign-in. 12+ characters, a letter, a digit and a
                special character.
              </span>
            </label>
          </>
        ) : (
          <p className="text-sm text-text-2">
            Editing <strong>{user.username}</strong>. The username never changes. An admin can be
            demoted here, unless they are the last active one.
          </p>
        )}
        <fieldset>
          <legend className="mb-1 text-xs text-text-2">Access level</legend>
          <div className="flex gap-3 text-xs text-text-2">
            {LEVELS.map((level) => (
              <label key={level} className="flex cursor-pointer items-center gap-1.5">
                <input
                  type="radio"
                  name="access-level"
                  className="size-3.5 accent-(--signal)"
                  checked={accessLevel === level}
                  onChange={() => {
                    if (accessLevel === "admin" && level !== "admin") {
                      setAllRepos(false);
                    }
                    setAccessLevel(level);
                  }}
                />
                {level}
              </label>
            ))}
          </div>
        </fieldset>
        {!admin && (
          <fieldset>
            <legend className="mb-1 text-xs text-text-2">Scope</legend>
            <ScopeEditor
              scope={repos}
              onChange={setRepos}
              allRepos={effectiveAll}
              onAllReposChange={setAllRepos}
            />
            {!scopeReady && (
              <p id="user-scope-reason" className="mt-1 text-[11px] text-critical">
                Choose all repos or add at least one repo to the scope.
              </p>
            )}
          </fieldset>
        )}
        {admin && <p className="text-xs text-muted">An admin always has all repos.</p>}
        <div className="mt-1 flex justify-end gap-2">
          <button type="button" className="btn" onClick={onClose} disabled={working}>
            Cancel
          </button>
          <button
            type="button"
            className="btn"
            disabled={!ready || working}
            aria-describedby={!scopeReady ? "user-scope-reason" : undefined}
            onClick={() => void save()}
          >
            {working ? "Saving…" : "Save"}
          </button>
        </div>
      </div>
    </Overlay>
  );
}

function ResetPasswordDialog({
  user,
  onClose,
  onSaved,
}: {
  user: AdminUser;
  onClose: () => void;
  onSaved: () => Promise<void>;
}) {
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [working, setWorking] = useState(false);
  return (
    <Overlay variant="modal" label={`Set a new password for ${user.username}`} onClose={onClose}>
      <h2 className="mb-3 text-base font-semibold">Set a new password for {user.username}</h2>
      {error && <AdminError message={error} />}
      <div className="flex flex-col gap-3">
        <label className="block text-xs text-text-2">
          New password
          <input
            className="control mt-1 w-full"
            type="password"
            autoComplete="new-password"
            value={password}
            onChange={(e) => setPassword(e.target.value)}
          />
          <span className="mt-1 block text-[11px] text-muted">
            The user must replace it at next sign-in. 12+ characters, a letter, a digit and a
            special character.
          </span>
        </label>
        <div className="flex justify-end gap-2">
          <button type="button" className="btn" onClick={onClose} disabled={working}>
            Cancel
          </button>
          <button
            type="button"
            className="btn"
            disabled={password.length === 0 || working}
            onClick={async () => {
              setWorking(true);
              setError(null);
              try {
                await adminSetPassword(user.id, password);
                await onSaved();
                onClose();
              } catch (e) {
                setError(e instanceof ApiRequestError ? e.detail : String(e));
              } finally {
                setWorking(false);
              }
            }}
          >
            {working ? "Saving…" : "Set password"}
          </button>
        </div>
      </div>
    </Overlay>
  );
}
