// /admin/users (issue 430, stories 20, 24-27): the table, create, edit of
// access and Scope, disable/enable, the password reset, the 2FA reset, and
// delete with a typed confirmation. A refused change — the last active admin,
// mostly — announces the server's detail in place.
import { useCallback, useEffect, useRef, useState } from "react";
import { breakable } from "../../breakable";
import { Overlay } from "../../components/Overlay";
import { Pagination } from "../../components/Pagination";
import { formatExpiry, formatWhen } from "../../format";
import { useQueryState } from "../../urlState";
import { AdminNav } from "./AdminNav";
import { AccessPill, AdminError, AdminSection } from "./pieces";
import { scopeSentence } from "./scopeSentence";
import {
  adminResetTotp,
  adminSetPassword,
  cancelUserLink,
  createUser,
  createUserLink,
  disableUser,
  enableUser,
  deleteUser,
  fetchGroupMappings,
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
import { CopyButton } from "../CopyButton";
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
  const { me, provider } = useAuth();
  const [{ page: pageNumber }, setPageNumber] = useQueryState(parseListUrl, serializeListUrl);
  const [page, setPage] = useState<UserPage | null>(null);
  const [hasGroupMapping, setHasGroupMapping] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  const [editing, setEditing] = useState<AdminUser | null>(null);
  const [confirming, setConfirming] = useState<{
    kind: "delete" | "disable" | "enable" | "reset-totp";
    user: AdminUser;
  } | null>(null);
  const [resetting, setResetting] = useState<AdminUser | null>(null);
  const [linkDialog, setLinkDialog] = useState<{
    user: AdminUser;
    url: string;
    expires_at: string;
    replaced: boolean;
  } | null>(null);
  const [linkConfirm, setLinkConfirm] = useState<{
    user: AdminUser;
    lastLocalAdmin: "yes" | "no" | "unknown";
  } | null>(null);
  const [linkConfirmBusy, setLinkConfirmBusy] = useState(false);
  const [linkConfirmError, setLinkConfirmError] = useState<string | null>(null);
  const [linkingId, setLinkingId] = useState<number | null>(null);
  const [cancellingId, setCancellingId] = useState<number | null>(null);
  const linkTrigger = useRef<HTMLElement | null>(null);

  const reload = useCallback(async () => {
    try {
      const [users, mappings] = await Promise.all([
        fetchUsers(PAGE_SIZE, (pageNumber - 1) * PAGE_SIZE),
        fetchGroupMappings(),
      ]);
      setPage(users);
      setHasGroupMapping(mappings.rules.length > 0);
      setError(null);
    } catch (e) {
      setError(e instanceof ApiRequestError ? e.detail : String(e));
    }
  }, [pageNumber]);

  useEffect(() => {
    void reload();
  }, [reload]);

  const confirm = useConfirmAction(() => setConfirming(null));

  // The link button goes down while the request runs and loses focus; return
  // focus to the row button when the dialog closes.
  useEffect(() => {
    if (linkDialog !== null || linkTrigger.current === null) return;
    const trigger = linkTrigger.current;
    linkTrigger.current = null;
    if (trigger.isConnected) trigger.focus();
  }, [linkDialog]);

  const createLinkFor = async (user: AdminUser) => {
    setLinkingId(user.id);
    try {
      const created = await createUserLink(user.id);
      setNotice(null);
      await reload();
      setLinkDialog({
        user,
        url: created.url,
        expires_at: created.expires_at,
        replaced: user.link_expires_at != null,
      });
    } finally {
      setLinkingId(null);
    }
  };

  const requestLink = (user: AdminUser, trigger: HTMLElement | null) => {
    linkTrigger.current = trigger;
    let lastLocalAdmin: "yes" | "no" | "unknown" = "no";
    if (!isFederated(user) && !user.disabled_at && user.access_level === "admin") {
      const complete = page !== null && page.total <= PAGE_SIZE && page.items.length === page.total;
      if (!complete) {
        lastLocalAdmin = "unknown";
      } else {
        const activeLocalAdmins = page.items.filter(
          (item) => !item.disabled_at && item.access_level === "admin" && !isFederated(item),
        );
        lastLocalAdmin =
          activeLocalAdmins.length === 1 && activeLocalAdmins[0]?.id === user.id ? "yes" : "no";
      }
    }
    setLinkConfirmError(null);
    setLinkConfirm({ user, lastLocalAdmin });
  };

  const confirmLink = async (user: AdminUser) => {
    setLinkConfirmBusy(true);
    setLinkConfirmError(null);
    try {
      await createLinkFor(user);
      setLinkConfirm(null);
    } catch (e) {
      setLinkConfirmError(e instanceof ApiRequestError ? e.detail : String(e));
    } finally {
      setLinkConfirmBusy(false);
    }
  };

  const cancelLink = async (user: AdminUser) => {
    setCancellingId(user.id);
    setError(null);
    try {
      await cancelUserLink(user.id);
      setNotice(null);
      await reload();
    } catch (e) {
      setError(e instanceof ApiRequestError ? e.detail : String(e));
    } finally {
      setCancellingId(null);
    }
  };

  return (
    <div>
      <h1 className="mb-3 text-lg font-semibold tracking-tight">Users</h1>
      <AdminNav current="/admin/users" />
      <AdminError message={error} />
      {notice && (
        <p
          role="status"
          className="mb-3 rounded-md border border-line bg-surface-2 px-3 py-2 text-[13px]"
        >
          {notice}
        </p>
      )}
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
                    Login method
                  </th>
                  <th scope="col" className="px-4 py-1.5 font-medium">
                    Last provider login
                  </th>
                  <th scope="col" className="px-4 py-1.5 font-medium">
                    Groups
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
                {page.items.map((user) => {
                  const federated = isFederated(user);
                  return (
                    <tr key={user.id} className="border-b border-line/60 align-top">
                      <td className="px-4 py-1.5 font-medium">
                        {user.username}
                        <div className="text-[11px] font-normal text-muted">
                          by {createdBy(user) || "—"}, {formatWhen(user.created_at)}
                        </div>
                      </td>
                      <td className="px-4 py-1.5">
                        {federated ? "federated" : "local"}
                        {user.link_expires_at && (
                          <div className="text-[11px] text-signal">
                            link expires {formatExpiry(user.link_expires_at)}
                          </div>
                        )}
                      </td>
                      <td className="px-4 py-1.5 whitespace-nowrap">
                        {user.last_provider_login_at
                          ? formatWhen(user.last_provider_login_at)
                          : "never"}
                      </td>
                      <td className="max-w-56 px-4 py-1.5 text-xs">
                        {groupsText(user.provider_groups)}
                      </td>
                      <td className="px-4 py-1.5">
                        <AccessPill level={user.access_level} />
                        {federated && hasGroupMapping && (
                          <div className="mt-0.5 text-[11px]">
                            <a className="underline hover:text-text" href="/admin/group-mappings">
                              Set by Group mapping
                            </a>
                          </div>
                        )}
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
                        {federated ? (
                          "—"
                        ) : (
                          <>
                            {user.totp_enabled ? "on" : "—"}
                            {user.second_factor_blocked && (
                              <div className="text-[11px] text-critical">
                                codes blocked: too many wrong ones. Reset 2FA to lift it.
                              </div>
                            )}
                          </>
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
                          {provider !== null && (
                            <button
                              type="button"
                              className="btn"
                              disabled={linkingId === user.id}
                              onClick={(e) => requestLink(user, e.currentTarget)}
                            >
                              {linkingId === user.id
                                ? "Sending…"
                                : user.link_expires_at
                                  ? "Replace link"
                                  : "Send link"}
                            </button>
                          )}
                          {user.link_expires_at && (
                            <button
                              type="button"
                              className="btn"
                              disabled={cancellingId === user.id}
                              onClick={() => void cancelLink(user)}
                            >
                              {cancellingId === user.id ? "Cancelling…" : "Cancel link"}
                            </button>
                          )}
                          <button type="button" className="btn" onClick={() => setResetting(user)}>
                            Set password
                          </button>
                          {!federated && (user.totp_enabled || user.second_factor_blocked) && (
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
                  );
                })}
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
          hasRules={hasGroupMapping}
          onClose={() => setCreating(false)}
          onSaved={async (message) => {
            setNotice(message);
            setCreating(false);
            await reload();
          }}
        />
      )}
      {editing && (
        <UserFormDialog
          label={`Edit ${editing.username}`}
          user={editing}
          hasRules={hasGroupMapping}
          onClose={() => setEditing(null)}
          onSaved={async (message) => {
            setNotice(message);
            setEditing(null);
            await reload();
          }}
        />
      )}
      {resetting && (
        <ResetPasswordDialog
          user={resetting}
          onClose={() => setResetting(null)}
          onSaved={async (message) => {
            setNotice(message);
            await reload();
          }}
        />
      )}
      {linkDialog && (
        <LinkDialog
          user={linkDialog.user}
          url={linkDialog.url}
          expiresAt={linkDialog.expires_at}
          replaced={linkDialog.replaced}
          onClose={() => setLinkDialog(null)}
        />
      )}
      {linkConfirm && (
        <ConfirmDialog
          label={`${linkConfirm.user.link_expires_at ? "Replace link" : "Send link"} for ${linkConfirm.user.username}`}
          body={linkConfirmBody(linkConfirm)}
          confirmText="Create link"
          busy={linkConfirmBusy}
          error={linkConfirmError}
          onClose={() => setLinkConfirm(null)}
          onConfirm={() => void confirmLink(linkConfirm.user)}
        />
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
          body={confirmBody(confirming, provider !== null, hasGroupMapping)}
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
              setNotice(
                (kind === "disable" || kind === "reset-totp") && user.link_expires_at
                  ? linkCancelledMessage(user)
                  : null,
              );
              await reload();
            })
          }
        />
      )}
    </div>
  );
}

function isFederated(user: AdminUser): boolean {
  return user.login_method === "federated";
}

function linkCancelledMessage(user: AdminUser): string {
  return `The unused sign-in link for ${user.username} was cancelled.`;
}

function normalizedRepos(repos: string[]): string[] {
  return [...new Set(repos.map((repo) => repo.trim().toLowerCase()))].sort();
}

function groupsText(groups: string[] | null | undefined): string {
  if (groups == null) return "unknown";
  if (groups.length === 0) return "none";
  return groups.join(", ");
}

function linkConfirmBody({
  user,
  lastLocalAdmin,
}: {
  user: AdminUser;
  lastLocalAdmin: "yes" | "no" | "unknown";
}) {
  return (
    <div className="flex flex-col gap-2">
      <p>
        Whoever completes the provider login with it signs in as <strong>{user.username}</strong>.
        Send it only to that person.
      </p>
      {isFederated(user) ? (
        <p>
          When this link is used, it replaces the provider identity of{" "}
          <strong>{user.username}</strong>.
        </p>
      ) : (
        <>
          <p>
            When this link is used, FlakeRadar converts <strong>{user.username}</strong> to a
            Federated User. Their password, 2FA and recovery codes are removed, and their sessions
            and MCP connections end.
          </p>
          {lastLocalAdmin === "yes" && (
            <p>
              <strong>{user.username}</strong> is the last active local admin. The server refuses
              this link when it is used. Make another local admin first.
            </p>
          )}
          {lastLocalAdmin === "unknown" && (
            <p>
              If <strong>{user.username}</strong> is the last active local admin, the server refuses
              the link when it is used.
            </p>
          )}
        </>
      )}
      <p>When rules exist, the Group mapping then sets their Access level and Scope.</p>
    </div>
  );
}

function confirmBody(
  { kind, user }: { kind: string; user: AdminUser },
  providerConfigured: boolean,
  hasRules: boolean,
) {
  if (kind === "delete")
    return (
      <div className="flex flex-col gap-2">
        <p>
          The sign-in of <strong>{user.username}</strong> is removed, with their sessions, 2FA and
          MCP connections. Their audit history stays readable. This cannot be undone.
        </p>
        {isFederated(user) && providerConfigured && hasRules && (
          <p>
            A deleted federated User is created again, with a new User ID, at their next login if
            the Group mapping allows it. Disable the User instead to keep the User ID.
          </p>
        )}
      </div>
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
  hasRules,
  onClose,
  onSaved,
}: {
  label: string;
  user?: AdminUser;
  hasRules: boolean;
  onClose: () => void;
  onSaved: (message: string | null) => Promise<void>;
}) {
  const [username, setUsername] = useState(user?.username ?? "");
  const [password, setPassword] = useState("");
  const [loginMethod, setLoginMethod] = useState<"local" | "federated">("local");
  const [accessLevel, setAccessLevel] = useState<AccessLevel>(user?.access_level ?? "read");
  const [allRepos, setAllRepos] = useState(user?.all_repos ?? false);
  const [repos, setRepos] = useState<string[]>(user?.repos ?? []);
  const [error, setError] = useState<string | null>(null);
  const [working, setWorking] = useState(false);
  const admin = accessLevel === "admin";
  const federated = user != null ? isFederated(user) : loginMethod === "federated";
  const lockedByMapping = user != null && federated && hasRules;
  const createLocked = user == null && federated && hasRules;
  const mappingHidesAccess = lockedByMapping || createLocked;
  const effectiveAll = admin ? true : allRepos;
  const scopeReady = mappingHidesAccess || effectiveAll || repos.length > 0;
  const ready =
    username.trim() !== "" && (user != null || federated || password.length > 0) && scopeReady;

  const save = async () => {
    setWorking(true);
    setError(null);
    try {
      if (user == null) {
        await createUser({
          username: username.trim(),
          ...(federated ? {} : { password }),
          access_level: createLocked ? "read" : accessLevel,
          all_repos: createLocked ? false : effectiveAll,
          repos: createLocked || effectiveAll ? [] : repos,
        });
      } else {
        await updateUser(user.id, {
          access_level: accessLevel,
          all_repos: effectiveAll,
          repos: effectiveAll ? [] : repos,
        });
      }
      const scopeChanged =
        user != null &&
        (accessLevel !== user.access_level ||
          effectiveAll !== user.all_repos ||
          normalizedRepos(repos).join("\n") !== normalizedRepos(user.repos).join("\n"));
      await onSaved(user?.link_expires_at && scopeChanged ? linkCancelledMessage(user) : null);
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
            <fieldset>
              <legend className="mb-1 text-xs text-text-2">Login method</legend>
              <div className="flex gap-3 text-xs text-text-2">
                <label className="flex cursor-pointer items-center gap-1.5">
                  <input
                    type="radio"
                    name="login-method"
                    className="size-3.5 accent-(--signal)"
                    checked={loginMethod === "local"}
                    onChange={() => setLoginMethod("local")}
                  />
                  Local User
                </label>
                <label className="flex cursor-pointer items-center gap-1.5">
                  <input
                    type="radio"
                    name="login-method"
                    className="size-3.5 accent-(--signal)"
                    checked={loginMethod === "federated"}
                    onChange={() => setLoginMethod("federated")}
                  />
                  Federated User
                </label>
              </div>
              <p className="mt-1 text-[11px] text-muted">
                {federated
                  ? "A Federated User signs in only through the identity provider. Send a single-use link after you create the User."
                  : "A Local User signs in with a FlakeRadar password."}
              </p>
            </fieldset>
            {!federated && (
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
            )}
          </>
        ) : (
          <p className="text-sm text-text-2">
            Editing <strong>{user.username}</strong>. The username never changes. An admin can be
            demoted here, unless they are the last active one.
          </p>
        )}
        {lockedByMapping ? (
          <>
            <fieldset>
              <legend className="mb-1 text-xs text-text-2">Access level</legend>
              <div className="flex flex-wrap items-center gap-2 text-xs text-text-2">
                <AccessPill level={user.access_level} />
                <a className="underline hover:text-text" href="/admin/group-mappings">
                  Set by Group mapping
                </a>
              </div>
            </fieldset>
            <fieldset>
              <legend className="mb-1 text-xs text-text-2">Scope</legend>
              <p className="text-xs text-text-2">{scopeSentence(user.all_repos, user.repos)}</p>
            </fieldset>
          </>
        ) : createLocked ? (
          <p className="text-[13px] text-text-2">
            With Group mapping rules, the Group mapping sets a Federated User&apos;s Access level
            and Scope at first login. The User starts at read with no Repos until then.{" "}
            <a className="underline hover:text-text" href="/admin/group-mappings">
              Set by Group mapping
            </a>
          </p>
        ) : (
          <>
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
          </>
        )}
        <div className="mt-1 flex justify-end gap-2">
          <button type="button" className="btn" onClick={onClose} disabled={working}>
            Cancel
          </button>
          {!lockedByMapping && (
            <button
              type="button"
              className="btn"
              disabled={!ready || working}
              aria-describedby={!scopeReady ? "user-scope-reason" : undefined}
              onClick={() => void save()}
            >
              {working ? "Saving…" : "Save"}
            </button>
          )}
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
  onSaved: (message: string | null) => Promise<void>;
}) {
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [working, setWorking] = useState(false);
  return (
    <Overlay variant="modal" label={`Set a new password for ${user.username}`} onClose={onClose}>
      <h2 className="mb-3 text-base font-semibold">Set a new password for {user.username}</h2>
      {isFederated(user) && (
        <p className="mb-3 rounded-md border border-signal/60 bg-signal/10 px-3 py-2 text-[13px]">
          Setting a password turns <strong>{user.username}</strong> into a Local User. The User
          signs in with a password from now on, and their provider identity, sessions and MCP
          connections end.
        </p>
      )}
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
                await onSaved(user.link_expires_at ? linkCancelledMessage(user) : null);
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

function LinkDialog({
  user,
  url,
  expiresAt,
  replaced,
  onClose,
}: {
  user: AdminUser;
  url: string;
  expiresAt: string;
  replaced: boolean;
  onClose: () => void;
}) {
  const label = `Single-use link for ${user.username}`;
  return (
    <Overlay variant="modal" label={label} onClose={onClose}>
      <h2 className="mb-2 text-base font-semibold">{label}</h2>
      <p className="mb-2 text-sm text-text-2">
        Send this link to {user.username}. It works once and expires {formatExpiry(expiresAt)}.
        {replaced && " This link replaces the previous link."}
      </p>
      <p className="mb-2 text-sm text-text-2">
        Whoever completes the provider login with it signs in as <strong>{user.username}</strong>.
        Send it only to that person.
      </p>
      {isFederated(user) && (
        <p className="mb-2 text-sm text-text-2">
          When this link is used, it replaces the provider identity of{" "}
          <strong>{user.username}</strong>.
        </p>
      )}
      <p className="mb-2 text-sm text-text-2">
        When rules exist, the Group mapping then sets their Access level and Scope.
      </p>
      <p className="mb-2 text-xs text-muted">This URL is shown once. Copy it now.</p>
      <pre className="mb-3 overflow-x-auto rounded-md border border-line bg-surface px-3 py-2 font-mono text-xs leading-relaxed">
        {breakable(url)}
      </pre>
      <div className="flex justify-end gap-2">
        <CopyButton text={url} label="Copy link" />
        <button type="button" className="btn" onClick={onClose}>
          Done
        </button>
      </div>
    </Overlay>
  );
}
