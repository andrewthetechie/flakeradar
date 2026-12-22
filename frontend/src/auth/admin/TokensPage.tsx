// /admin/tokens (issue 430, token stories): create, edit, rotate with an
// overlap the admin chooses, revoke, and the status the server computes —
// active, expiring, expired, revoked. The secret answers {token, secret} once
// and is shown once with copy. The page also carries the Repos card: deleting
// a Repo or one of its Projects is an admin action with a typed confirmation
// (docs/api.md), and the Scope editor is where Repos are already being named.
import { useCallback, useEffect, useState } from "react";
import { breakable } from "../../breakable";
import { formatWhen, daysUntil } from "../../format";
import { fetchRepos, type RepoInfo } from "../../api";
import { AdminNav } from "./AdminNav";
import { AccessPill, AdminError, AdminSection, StatusBadge } from "./pieces";
import { scopeSentence } from "./scopeSentence";
import {
  createToken,
  deleteProject,
  deleteRepo,
  fetchTokens,
  revokeToken,
  rotateToken,
  updateToken,
  type ApiToken,
  type NewToken,
  type TokenIssued,
  type TokenPage,
} from "../adminApi";
import { ApiRequestError } from "../api";
import { ConfirmDialog } from "../ConfirmDialog";
import { useConfirmAction } from "../useConfirmAction";
import { Overlay } from "../../components/Overlay";
import { ScopeEditor } from "../ScopeEditor";
import { SecretOnce } from "../SecretOnce";

const OVERLAP_CHOICES = [
  { label: "No overlap", seconds: 0 },
  { label: "1 hour", seconds: 3600 },
  { label: "24 hours", seconds: 86400 },
  { label: "7 days", seconds: 604800 },
] as const;

/** Today plus one year, as the date input spells it. */
function oneYearOut(): string {
  const d = new Date();
  d.setFullYear(d.getFullYear() + 1);
  return d.toISOString().slice(0, 10);
}

export function TokensPage() {
  const [page, setPage] = useState<TokenPage | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  const [editing, setEditing] = useState<ApiToken | null>(null);
  const [rotating, setRotating] = useState<ApiToken | null>(null);
  const [revoking, setRevoking] = useState<ApiToken | null>(null);
  const [issued, setIssued] = useState<TokenIssued | null>(null);

  const reload = useCallback(async () => {
    try {
      setPage(await fetchTokens());
      setError(null);
    } catch (e) {
      setError(e instanceof ApiRequestError ? e.detail : String(e));
    }
  }, []);

  useEffect(() => {
    void reload();
  }, [reload]);

  const revoke = useConfirmAction(() => setRevoking(null));

  return (
    <div>
      <h1 className="mb-3 text-lg font-semibold tracking-tight">API tokens</h1>
      <AdminNav current="/admin/tokens" />
      <AdminError message={error} />
      {issued && (
        <div className="mb-4">
          <SecretOnce
            title={`Secret for “${issued.token.name}”`}
            lines={[issued.secret]}
            dismissLabel="I stored the secret"
            onDismiss={() => setIssued(null)}
          />
        </div>
      )}
      <AdminSection
        title="All tokens"
        hint="One per CI system; a secret is stored only as a hash and shown once."
        actions={
          <button type="button" className="btn py-1.5 text-sm" onClick={() => setCreating(true)}>
            Create token
          </button>
        }
      >
        {page && page.items.length === 0 && (
          <p className="px-4 py-3 text-sm text-muted">No tokens yet.</p>
        )}
        {page && page.items.length > 0 && (
          <div className="overflow-x-auto">
            <table className="w-full text-left text-[13px]">
              <thead>
                <tr className="border-b border-line text-xs text-muted">
                  <th scope="col" className="px-4 py-1.5 font-medium">
                    Name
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
                    Expires
                  </th>
                  <th scope="col" className="px-4 py-1.5 font-medium">
                    Secrets
                  </th>
                  <th scope="col" className="px-4 py-1.5 font-medium text-right">
                    Actions
                  </th>
                </tr>
              </thead>
              <tbody>
                {page.items.map((token) => (
                  <tr key={token.id} className="border-b border-line/60 align-top">
                    <td className="px-4 py-1.5 font-medium">
                      {token.name}
                      <div className="text-[11px] font-normal text-muted">
                        by {token.created_by}, {formatWhen(token.created_at)}
                      </div>
                    </td>
                    <td className="px-4 py-1.5">
                      <AccessPill level={token.access_level} />
                    </td>
                    <td className="max-w-72 px-4 py-1.5">
                      {scopeSentence(token.all_repos, token.repos)}
                    </td>
                    <td className="px-4 py-1.5">
                      <StatusBadge status={token.status} />
                    </td>
                    <td className="px-4 py-1.5 whitespace-nowrap">
                      {token.expires_at == null ? "never" : formatWhen(token.expires_at)}
                      {token.status === "expiring" && token.expires_at != null && (
                        <div className="text-[11px] text-signal">
                          in {daysUntil(token.expires_at)} days
                        </div>
                      )}
                    </td>
                    <td className="px-4 py-1.5">
                      <ul className="text-[11px] text-muted">
                        {token.secrets.map((secret) => (
                          <li key={secret.id}>
                            <span className="font-mono">…{secret.hint}</span>
                            {secret.valid_until && (
                              <> · valid until {formatWhen(secret.valid_until)}</>
                            )}
                            {secret.last_used_at && <> · used {formatWhen(secret.last_used_at)}</>}
                          </li>
                        ))}
                      </ul>
                    </td>
                    <td className="px-4 py-1.5">
                      <div className="flex flex-wrap justify-end gap-1">
                        {token.status !== "revoked" && (
                          <>
                            <button type="button" className="btn" onClick={() => setEditing(token)}>
                              Edit
                            </button>
                            <button
                              type="button"
                              className="btn"
                              onClick={() => setRotating(token)}
                            >
                              Rotate
                            </button>
                            <button
                              type="button"
                              className="btn border-critical/60 text-critical"
                              onClick={() => setRevoking(token)}
                            >
                              Revoke
                            </button>
                          </>
                        )}
                      </div>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </AdminSection>
      <div className="mt-4">
        <ReposCard />
      </div>

      {creating && (
        <TokenFormDialog
          label="Create token"
          onClose={() => setCreating(false)}
          onSaved={async (result) => {
            setCreating(false);
            setIssued(result ?? null);
            await reload();
          }}
        />
      )}
      {editing && (
        <TokenFormDialog
          label={`Edit ${editing.name}`}
          token={editing}
          onClose={() => setEditing(null)}
          onSaved={async () => {
            setEditing(null);
            await reload();
          }}
        />
      )}
      {rotating && (
        <RotateDialog
          token={rotating}
          onClose={() => setRotating(null)}
          onRotated={async (result) => {
            setRotating(null);
            setIssued(result);
            await reload();
          }}
        />
      )}
      {revoking && (
        <ConfirmDialog
          label={`Revoke ${revoking.name}`}
          body={
            <>
              Reports using this token are refused at once. Revocation is permanent — create a new
              token to replace it.
            </>
          }
          confirmText="Revoke token"
          busy={revoke.busy}
          error={revoke.error}
          onClose={() => setRevoking(null)}
          onConfirm={() =>
            void revoke.run(async () => {
              await revokeToken(revoking.id);
              await reload();
            })
          }
        />
      )}
    </div>
  );
}

/** Create or edit a token: name, access, Scope, expiry. Edit keeps the same
 *  fields the PATCH route takes. */
function TokenFormDialog({
  label,
  token,
  onClose,
  onSaved,
}: {
  label: string;
  token?: ApiToken;
  onClose: () => void;
  /** Create answers {token, secret}; edit answers the updated token. */
  onSaved: (issued: TokenIssued | undefined) => Promise<void>;
}) {
  const [name, setName] = useState(token?.name ?? "");
  const [accessLevel, setAccessLevel] = useState<"read" | "write">(token?.access_level ?? "write");
  const [allRepos, setAllRepos] = useState(token?.all_repos ?? true);
  const [repos, setRepos] = useState<string[]>(token?.repos ?? []);
  // Expiry: "never" or a date; on create the date starts one year out, the
  // usual default (the contract's null expires_at means never, so "the server
  // default" has to be spelled as a date the admin can move).
  const [expiresNever, setExpiresNever] = useState(token ? token.expires_at == null : false);
  const [expiresAt, setExpiresAt] = useState(
    token?.expires_at != null ? token.expires_at.slice(0, 10) : token ? "" : oneYearOut(),
  );
  const [error, setError] = useState<string | null>(null);
  const [working, setWorking] = useState(false);
  const ready = name.trim() !== "" && (allRepos || repos.length > 0);

  const save = async () => {
    setWorking(true);
    setError(null);
    const iso = expiresNever ? null : expiresAt === "" ? null : `${expiresAt}T00:00:00Z`;
    try {
      if (token == null) {
        const created: NewToken = {
          name: name.trim(),
          access_level: accessLevel,
          all_repos: allRepos,
          repos: allRepos ? [] : repos,
          expires_at: expiresNever ? null : expiresAt === "" ? null : iso,
        };
        onSaved(await createToken(created));
      } else {
        await updateToken(token.id, {
          name: name.trim(),
          access_level: accessLevel,
          all_repos: allRepos,
          repos: allRepos ? [] : repos,
          expires_at: expiresNever ? null : expiresAt === "" ? null : iso,
        });
        await onSaved(undefined);
      }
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
        <label className="block text-xs text-text-2">
          Name
          <input
            className="control mt-1 w-full"
            value={name}
            placeholder="ci / repo-name"
            onChange={(e) => setName(e.target.value)}
          />
        </label>
        <fieldset>
          <legend className="mb-1 text-xs text-text-2">Access level</legend>
          <div className="flex gap-3 text-xs text-text-2">
            {(["read", "write"] as const).map((level) => (
              <label key={level} className="flex cursor-pointer items-center gap-1.5">
                <input
                  type="radio"
                  name="token-access"
                  className="size-3.5 accent-(--signal)"
                  checked={accessLevel === level}
                  onChange={() => setAccessLevel(level)}
                />
                {level}
              </label>
            ))}
          </div>
        </fieldset>
        <fieldset>
          <legend className="mb-1 text-xs text-text-2">Scope</legend>
          <ScopeEditor
            scope={repos}
            onChange={setRepos}
            allRepos={allRepos}
            onAllReposChange={setAllRepos}
          />
        </fieldset>
        <fieldset>
          <legend className="mb-1 text-xs text-text-2">Expires</legend>
          <div className="flex flex-wrap items-center gap-3 text-xs text-text-2">
            <label className="flex cursor-pointer items-center gap-1.5">
              <input
                type="radio"
                name="token-expiry"
                className="size-3.5 accent-(--signal)"
                checked={expiresNever}
                onChange={() => setExpiresNever(true)}
              />
              Never
            </label>
            <label className="flex cursor-pointer items-center gap-1.5">
              <input
                type="radio"
                name="token-expiry"
                className="size-3.5 accent-(--signal)"
                checked={!expiresNever}
                onChange={() => setExpiresNever(false)}
              />
              On date
            </label>
            {!expiresNever && (
              <input
                type="date"
                className="control font-mono text-xs"
                aria-label="Expiry date"
                value={expiresAt}
                onChange={(e) => setExpiresAt(e.target.value)}
              />
            )}
          </div>
          {token == null && !expiresNever && (
            <p className="mt-1 text-[11px] text-muted">A year out unless you move it.</p>
          )}
        </fieldset>
        <div className="mt-1 flex justify-end gap-2">
          <button type="button" className="btn" onClick={onClose} disabled={working}>
            Cancel
          </button>
          <button
            type="button"
            className="btn"
            disabled={!ready || working}
            onClick={() => void save()}
          >
            {working ? "Saving…" : token == null ? "Create token" : "Save"}
          </button>
        </div>
      </div>
    </Overlay>
  );
}

/** Rotation: add a secret, give the old one an end time the admin picks, show
 *  the new secret once. */
function RotateDialog({
  token,
  onClose,
  onRotated,
}: {
  token: ApiToken;
  onClose: () => void;
  onRotated: (issued: TokenIssued) => Promise<void>;
}) {
  const [overlap, setOverlap] = useState<number>(86400);
  const [error, setError] = useState<string | null>(null);
  const [working, setWorking] = useState(false);
  return (
    <Overlay variant="modal" label={`Rotate ${token.name}`} onClose={onClose}>
      <h2 className="mb-1 text-base font-semibold">Rotate {breakable(token.name)}</h2>
      <p className="mb-3 text-xs text-text-2">
        A second secret is added and shown once; the current secret keeps working for the overlap
        you choose, so CI can switch over without a gap.
      </p>
      {error && <AdminError message={error} />}
      <fieldset className="mb-3">
        <legend className="mb-1 text-xs text-text-2">Old secret stays valid for</legend>
        <div className="flex flex-wrap gap-x-4 gap-y-2 text-xs text-text-2">
          {OVERLAP_CHOICES.map((choice) => (
            <label key={choice.seconds} className="flex cursor-pointer items-center gap-1.5">
              <input
                type="radio"
                name="rotate-overlap"
                className="size-3.5 accent-(--signal)"
                checked={overlap === choice.seconds}
                onChange={() => setOverlap(choice.seconds)}
              />
              {choice.label}
            </label>
          ))}
        </div>
      </fieldset>
      <div className="flex justify-end gap-2">
        <button type="button" className="btn" onClick={onClose} disabled={working}>
          Cancel
        </button>
        <button
          type="button"
          className="btn"
          disabled={working}
          onClick={async () => {
            setWorking(true);
            setError(null);
            try {
              await onRotated(await rotateToken(token.id, overlap));
            } catch (e) {
              setError(e instanceof ApiRequestError ? e.detail : String(e));
            } finally {
              setWorking(false);
            }
          }}
        >
          {working ? "Rotating…" : "Rotate"}
        </button>
      </div>
    </Overlay>
  );
}

/** The Repos card: every Repo and its Projects, each deletable with a typed
 *  confirmation. FlakeRadar creates a Repo on its first report; deleting one
 *  removes all its data (docs/api.md). */
export function ReposCard() {
  const [repos, setRepos] = useState<RepoInfo[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [target, setTarget] = useState<
    { kind: "repo"; name: string } | { kind: "project"; repo: string; project: string } | null
  >(null);

  const reload = useCallback(async () => {
    try {
      setRepos(await fetchRepos());
      setError(null);
    } catch (e) {
      setError(e instanceof ApiRequestError ? e.detail : String(e));
    }
  }, []);

  useEffect(() => {
    void reload();
  }, [reload]);

  const confirm = useConfirmAction(() => setTarget(null));

  return (
    <AdminSection
      title="Repos"
      hint="A Repo is created by its first report; deleting one removes all its data."
    >
      <div className="px-4 py-3">
        <AdminError message={error} />
        {repos && repos.length === 0 && <p className="text-sm text-muted">No repos yet.</p>}
        {repos != null && repos.length > 0 && (
          <ul className="flex flex-col gap-2">
            {repos.map((repo) => (
              <li key={repo.name} className="flex flex-wrap items-center gap-2 text-[13px]">
                <span className="font-mono [overflow-wrap:anywhere]">{breakable(repo.name)}</span>
                <button
                  type="button"
                  className="btn border-critical/60 text-critical"
                  onClick={() => setTarget({ kind: "repo", name: repo.name })}
                >
                  Delete repo
                </button>
                <ul className="flex flex-wrap items-center gap-2">
                  {repo.projects.map((project) => (
                    <li key={project.name} className="flex items-center gap-1.5 text-xs text-muted">
                      <span className="font-mono">{project.name}</span>
                      <button
                        type="button"
                        className="btn px-1.5 py-0.5 text-[11px]"
                        onClick={() =>
                          setTarget({ kind: "project", repo: repo.name, project: project.name })
                        }
                      >
                        Delete project
                      </button>
                    </li>
                  ))}
                </ul>
              </li>
            ))}
          </ul>
        )}
      </div>
      {target && (
        <ConfirmDialog
          label={
            target.kind === "repo"
              ? `Delete repo ${target.name}`
              : `Delete project ${target.repo} / ${target.project}`
          }
          body={
            target.kind === "repo"
              ? "Every project, test, run, execution, job and report of this repo is deleted in one transaction, and the GitHub issues FlakeRadar filed are closed. This cannot be undone."
              : "The tests, runs, executions and reports of this project are deleted. The repo and its other projects stay. This cannot be undone."
          }
          confirmText="Delete"
          typeToConfirm={target.kind === "repo" ? target.name : `${target.repo}/${target.project}`}
          inputLabel={
            target.kind === "repo"
              ? `Type ${target.name} to confirm`
              : `Type ${target.repo}/${target.project} to confirm`
          }
          busy={confirm.busy}
          error={confirm.error}
          onClose={() => setTarget(null)}
          onConfirm={() =>
            void confirm.run(async () => {
              if (target.kind === "repo") await deleteRepo(target.name);
              else await deleteProject(target.repo, target.project);
              await reload();
            })
          }
        />
      )}
    </AdminSection>
  );
}
