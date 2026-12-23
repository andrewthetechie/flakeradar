// /admin/tokens (issue 430, token stories): create, edit, rotate with an
// overlap the admin chooses, revoke, and the status the server computes —
// active, expiring, expired, revoked. The secret answers {token, secret} once
// and is shown once with copy. Repo and Project deletion lives on
// /admin/repos (ReposPage.tsx).
import { useCallback, useEffect, useMemo, useState } from "react";
import { breakable } from "../../breakable";
import { formatWhen, formatExpiry, daysUntil } from "../../format";
import { Pagination } from "../../components/Pagination";
import { useQueryState } from "../../urlState";
import { AdminNav } from "./AdminNav";
import { AccessPill, AdminError, AdminSection, StatusBadge } from "./pieces";
import { scopeSentence } from "./scopeSentence";
import {
  createToken,
  fetchTokens,
  revokeToken,
  rotateToken,
  updateToken,
  type ApiToken,
  type NewToken,
  type TokenPatch,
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

export function TokensPage() {
  const [{ page: pageNumber }, setPageNumber] = useQueryState(parseListUrl, serializeListUrl);
  const [page, setPage] = useState<TokenPage | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  const [editing, setEditing] = useState<ApiToken | null>(null);
  const [rotating, setRotating] = useState<ApiToken | null>(null);
  const [revoking, setRevoking] = useState<ApiToken | null>(null);
  const [issued, setIssued] = useState<TokenIssued>();

  const reload = useCallback(async () => {
    try {
      setPage(await fetchTokens(PAGE_SIZE, (pageNumber - 1) * PAGE_SIZE));
      setError(null);
    } catch (e) {
      setError(e instanceof ApiRequestError ? e.detail : String(e));
    }
  }, [pageNumber]);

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
            onDismiss={() => setIssued(undefined)}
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
                      <div className="text-[11px] font-normal text-muted">
                        token #{token.id} ·{" "}
                        <a
                          className="underline hover:text-text"
                          href={`/admin/audit?caller_kind=api_token&caller_id=${token.id}`}
                          aria-label={`Audit log for ${token.name}`}
                        >
                          Audit log
                        </a>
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
                      {token.expires_at == null ? "never" : formatExpiry(token.expires_at)}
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
                            <span className="font-mono">…{secret.hint}</span> · secret #{secret.id}
                            {secret.valid_until && (
                              <> · valid until {formatExpiry(secret.valid_until)}</>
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
        <TokenFormDialog
          label="Create token"
          onClose={() => setCreating(false)}
          onSaved={async (result) => {
            setCreating(false);
            setIssued(result);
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
  const [accessLevel, setAccessLevel] = useState<"read" | "write">(token?.access_level ?? "read");
  const [allRepos, setAllRepos] = useState(token?.all_repos ?? false);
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

  // Create: every field is new. An empty date on "On date" blocks saving —
  // it must not become expires_at: null, which means never-expiring.
  const initial = useMemo(() => {
    const never = token ? token.expires_at == null : false;
    return {
      name: token?.name ?? "",
      accessLevel: token?.access_level ?? "read",
      allRepos: token?.all_repos ?? false,
      repos: token?.repos ?? [],
      never,
      date: token?.expires_at != null ? token.expires_at.slice(0, 10) : "",
    };
  }, [token]);

  const expiryDateChanged =
    expiresNever !== initial.never || (!expiresNever && expiresAt !== initial.date);
  const changed =
    token != null &&
    (name.trim() !== initial.name ||
      accessLevel !== initial.accessLevel ||
      allRepos !== initial.allRepos ||
      repos.join(",") !== initial.repos.join(",") ||
      expiryDateChanged);
  const scopeReady = allRepos || repos.length > 0;
  const ready =
    name.trim() !== "" &&
    scopeReady &&
    (token == null ? true : changed) &&
    (expiresNever || expiresAt !== "");

  const save = async () => {
    setWorking(true);
    setError(null);
    // Saving is off while a date is asked for and none is picked.
    const expiry = expiresNever ? null : `${expiresAt}T00:00:00Z`;
    try {
      if (token == null) {
        const created: NewToken = {
          name: name.trim(),
          access_level: accessLevel,
          all_repos: allRepos,
          repos: allRepos ? [] : repos,
          expires_at: expiry,
        };
        onSaved(await createToken(created));
      } else {
        // Only what moved: a rename must not shorten the token's life by
        // rewriting its expiry, and an untouched field must not be sent.
        const patch: TokenPatch = {};
        if (name.trim() !== initial.name) patch.name = name.trim();
        if (accessLevel !== initial.accessLevel) patch.access_level = accessLevel;
        if (allRepos !== initial.allRepos) patch.all_repos = allRepos;
        if (repos.join(",") !== initial.repos.join(",")) patch.repos = allRepos ? [] : repos;
        if (expiryDateChanged) patch.expires_at = expiry;
        await updateToken(token.id, patch);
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
          {!scopeReady && (
            <p id="token-scope-reason" className="mt-1 text-[11px] text-critical">
              Choose all repos or add at least one repo to the scope.
            </p>
          )}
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
          {!expiresNever && expiresAt === "" && (
            <p className="mt-1 text-[11px] text-critical">Pick a date, or choose Never.</p>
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
            aria-describedby={scopeReady ? undefined : "token-scope-reason"}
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
