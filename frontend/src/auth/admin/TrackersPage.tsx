// /admin/trackers (issue 435, PR 1b): every Tracker with its health, the
// create/edit form, a separate credential save that never shows the stored
// value, connection tests, disable/enable, and a delete with live-link and
// assigned-Repo counts. Admins only.
import { useCallback, useEffect, useMemo, useState } from "react";
import { breakable } from "../../breakable";
import { formatWhen } from "../../format";
import { Overlay } from "../../components/Overlay";
import { AdminNav } from "./AdminNav";
import { AdminError, AdminSection } from "./pieces";
import { trackerKindLabel } from "./trackerKind";
import { ConfirmDialog } from "../ConfirmDialog";
import { useConfirmAction } from "../useConfirmAction";
import {
  createTracker,
  deleteTracker,
  fetchTrackers,
  replaceTrackerCredential,
  setTrackerEnabled,
  testTracker,
  updateTracker,
  type TrackerCreate,
  type TrackerInfo,
  type TrackerPatch,
} from "../adminApi";
import { ApiRequestError } from "../api";
import type { TrackerKind } from "../../api";

// The kinds the server accepts in this release are offered here.
const KINDS: readonly TrackerKind[] = ["github", "gitlab", "forgejo", "plugin"];

/** The web address a kind starts with when the form changes kind. */
const DEFAULT_ADDRESS: Record<TrackerKind, string> = {
  github: "https://github.com",
  gitlab: "https://gitlab.com",
  forgejo: "https://codeberg.org",
  plugin: "",
};

/** Server normalization: an address loses trailing slashes. */
const normalizeAddress = (value: string) => value.trim().replace(/\/+$/, "");

const errorDetail = (error: unknown): string =>
  error instanceof ApiRequestError ? error.detail : String(error);

export function TrackersPage() {
  const [trackers, setTrackers] = useState<TrackerInfo[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  const [editing, setEditing] = useState<TrackerInfo | null>(null);
  const [settingCredential, setSettingCredential] = useState<TrackerInfo | null>(null);
  const [choosingDefault, setChoosingDefault] = useState(false);
  const [deleting, setDeleting] = useState<TrackerInfo | null>(null);
  const [testing, setTesting] = useState<number | null>(null);
  const [acting, setActing] = useState<number | null>(null);
  const [testResult, setTestResult] = useState<{
    tracker: string;
    ok: boolean;
    detail: string;
  } | null>(null);

  const reload = useCallback(async () => {
    try {
      setTrackers((await fetchTrackers()).items);
      setError(null);
    } catch (e) {
      setError(errorDetail(e));
    }
  }, []);

  useEffect(() => {
    void reload();
  }, [reload]);

  const confirmDelete = useConfirmAction(() => setDeleting(null));

  // `saved` follows a credential save: a test that does not answer is then
  // reported as a failed test, so that it never reads as a failed save.
  const runTest = async (tracker: TrackerInfo, saved = false) => {
    setTesting(tracker.id);
    setTestResult(null);
    setError(null);
    try {
      const result = await testTracker(tracker.id);
      setTestResult({ tracker: tracker.name, ok: result.ok, detail: result.detail });
      await reload();
    } catch (e) {
      if (saved) {
        setTestResult({ tracker: tracker.name, ok: false, detail: errorDetail(e) });
        await reload();
      } else {
        setError(errorDetail(e));
      }
    } finally {
      setTesting(null);
    }
  };

  const toggleEnabled = async (tracker: TrackerInfo) => {
    setActing(tracker.id);
    setError(null);
    try {
      await setTrackerEnabled(tracker.id, !tracker.enabled);
      await reload();
    } catch (e) {
      setError(errorDetail(e));
    } finally {
      setActing(null);
    }
  };

  const openDelete = (tracker: TrackerInfo) => setDeleting(tracker);

  const hasDefault = trackers?.some((tracker) => tracker.is_default) ?? false;
  const showNoDefault = trackers != null && trackers.length > 0 && !hasDefault;

  return (
    <div>
      <h1 className="mb-3 text-lg font-semibold tracking-tight">Trackers</h1>
      <AdminNav current="/admin/trackers" />
      <AdminError message={error} />
      {showNoDefault && (
        <div
          role="status"
          className="mb-4 flex flex-wrap items-center justify-between gap-2 rounded-lg border border-signal/60 bg-signal/10 px-3.5 py-2.5 text-[13px]"
        >
          <p>No default Tracker. Repos that use the default file no issues.</p>
          <button type="button" className="btn" onClick={() => setChoosingDefault(true)}>
            Choose default Tracker
          </button>
        </div>
      )}
      {testResult && (
        <p
          role={testResult.ok ? "status" : "alert"}
          className={
            testResult.ok
              ? "mb-4 rounded-lg border border-good/60 bg-good/10 px-3.5 py-2.5 text-[13px]"
              : "mb-4 rounded-lg border border-critical/60 bg-critical/10 px-3.5 py-2.5 text-[13px]"
          }
        >
          <strong>{testResult.tracker}:</strong>{" "}
          {testResult.ok ? "Test connection passed" : "Test connection failed"} —{" "}
          {testResult.detail}
        </p>
      )}
      <AdminSection
        title="All Trackers"
        hint="Each Tracker holds its own address, credential, labels and health. At most one is the default."
        actions={
          <button type="button" className="btn py-1.5 text-sm" onClick={() => setCreating(true)}>
            Create Tracker
          </button>
        }
      >
        {trackers && trackers.length === 0 && (
          <div className="px-4 py-3 text-sm text-text-2">
            <p>No Trackers yet. FlakeRadar files no issues until you add one.</p>
            <p className="mt-1 text-xs text-muted">
              To begin after an upgrade: set{" "}
              <code className="font-mono">FLAKERADAR_ENCRYPTION_KEY</code>, create a GitHub Tracker
              for <code className="font-mono">https://github.com</code>, then set its credential to
              your GitHub token. Your first Tracker becomes the default Tracker.
            </p>
          </div>
        )}
        {trackers && trackers.length > 0 && (
          <ul className="divide-y divide-line">
            {trackers.map((tracker) => (
              <TrackerRow
                key={tracker.id}
                tracker={tracker}
                busy={acting === tracker.id || testing === tracker.id}
                testing={testing === tracker.id}
                onEdit={() => setEditing(tracker)}
                onCredential={() => setSettingCredential(tracker)}
                onTest={() => void runTest(tracker)}
                onToggleEnabled={() => void toggleEnabled(tracker)}
                onDelete={() => openDelete(tracker)}
              />
            ))}
          </ul>
        )}
      </AdminSection>

      {creating && (
        <TrackerFormDialog
          label="Create Tracker"
          hasDefault={trackers == null || hasDefault}
          onClose={() => setCreating(false)}
          onSaved={async () => {
            setCreating(false);
            await reload();
          }}
        />
      )}
      {editing && (
        <TrackerFormDialog
          label={`Edit ${editing.name}`}
          tracker={editing}
          onClose={() => setEditing(null)}
          onSaved={async () => {
            setEditing(null);
            await reload();
          }}
        />
      )}
      {settingCredential && (
        <CredentialDialog
          tracker={settingCredential}
          onClose={() => setSettingCredential(null)}
          onSaved={async () => {
            setSettingCredential(null);
            await reload();
            await runTest(settingCredential, true);
          }}
        />
      )}
      {choosingDefault && (
        <DefaultTrackerDialog
          trackers={trackers!}
          onClose={() => setChoosingDefault(false)}
          onSaved={async () => {
            setChoosingDefault(false);
            await reload();
          }}
        />
      )}
      {deleting && (
        <ConfirmDialog
          label={`Delete ${deleting.name}`}
          body={
            <>
              <p>
                Deleting <strong>{deleting.name}</strong> clears its{" "}
                <strong>{deleting.link_count}</strong> live Issue link
                {deleting.link_count === 1 ? "" : "s"} and its remembered closes. The issues stay in
                their Tracker; FlakeRadar stops following and reopening them.
              </p>
              <p className="mt-2">
                <strong>{deleting.assigned_repos}</strong> assigned Repo
                {deleting.assigned_repos === 1 ? "" : "s"} lose this Tracker and file nothing until
                assigned another.
              </p>
              {deleting.is_default && (
                <p className="mt-2">
                  This is the default Tracker. Every Repo that uses the default (those with no
                  choice of their own) has no Tracker after the delete and files nothing until you
                  choose another default.
                </p>
              )}
              <p className="mt-2">This cannot be undone.</p>
            </>
          }
          confirmText="Delete Tracker"
          typeToConfirm={deleting.name}
          busy={confirmDelete.busy}
          error={confirmDelete.error}
          onClose={() => setDeleting(null)}
          onConfirm={() =>
            void confirmDelete.run(async () => {
              await deleteTracker(deleting.id, true);
              await reload();
            })
          }
        />
      )}
    </div>
  );
}

function TrackerRow({
  tracker,
  busy,
  testing,
  onEdit,
  onCredential,
  onTest,
  onToggleEnabled,
  onDelete,
}: {
  tracker: TrackerInfo;
  busy: boolean;
  testing: boolean;
  onEdit: () => void;
  onCredential: () => void;
  onTest: () => void;
  onToggleEnabled: () => void;
  onDelete: () => void;
}) {
  const unreadable = tracker.credential_state === "unreadable";
  const noCredential = tracker.credential_state === "none";
  return (
    <li className="px-4 py-3 text-[13px]">
      <div className="flex flex-wrap items-start justify-between gap-2">
        <div className="min-w-0">
          <div className="flex flex-wrap items-center gap-1.5">
            <span className="font-medium [overflow-wrap:anywhere]">{breakable(tracker.name)}</span>
            <span className="rounded border border-line bg-surface-2 px-1.5 py-0.5 text-[11px]">
              {trackerKindLabel(tracker.kind)}
            </span>
            {tracker.is_default && (
              <span className="rounded border border-signal/60 px-1.5 py-0.5 text-[11px] text-signal">
                Default
              </span>
            )}
            <span
              className={
                tracker.enabled
                  ? "rounded border border-good/60 px-1.5 py-0.5 text-[11px] text-good"
                  : "rounded border border-critical/60 px-1.5 py-0.5 text-[11px] text-critical"
              }
            >
              {tracker.enabled ? "enabled" : "disabled"}
            </span>
          </div>
          <p className="mt-0.5 font-mono text-xs text-muted [overflow-wrap:anywhere]">
            {breakable(tracker.address)}
          </p>
          <p className="mt-1 text-xs text-text-2">
            Issue label <span className="font-mono">{breakable(tracker.issue_label)}</span> ·
            Declined label <span className="font-mono">{breakable(tracker.declined_label)}</span>
            {tracker.default_destination != null && (
              <>
                {" "}
                · Default Destination{" "}
                <span className="font-mono">{breakable(tracker.default_destination)}</span>
              </>
            )}
          </p>
          <dl className="mt-1 grid grid-cols-[auto_1fr] gap-x-2 gap-y-0.5 text-xs text-text-2">
            <dt>Live links</dt>
            <dd>{tracker.link_count}</dd>
            <dt>Credential</dt>
            <dd>{noCredential ? "none" : unreadable ? "unreadable" : "stored"}</dd>
            <dt>Last success</dt>
            <dd>
              {tracker.last_success_at == null ? "never" : formatWhen(tracker.last_success_at)}
            </dd>
            <dt>Last error</dt>
            <dd>{tracker.last_error_at == null ? "never" : formatWhen(tracker.last_error_at)}</dd>
          </dl>
          {noCredential && (
            <p className="mt-2 rounded-md border border-signal/60 bg-signal/10 px-2.5 py-1.5 text-xs">
              No credential is stored. Enter one so FlakeRadar can file and check issues.
            </p>
          )}
          {unreadable && (
            <p className="mt-2 rounded-md border border-critical/60 bg-critical/10 px-2.5 py-1.5 text-xs">
              The stored credential cannot be decrypted. Set the key that sealed it, or enter a new
              credential.
            </p>
          )}
          {tracker.last_error != null && !unreadable && (
            <p className="mt-2 rounded-md border border-critical/60 bg-critical/10 px-2.5 py-1.5 text-xs [overflow-wrap:anywhere]">
              Last error: {tracker.last_error}
            </p>
          )}
        </div>
        <div className="flex flex-wrap gap-1">
          <button
            type="button"
            className="btn"
            aria-label={`Edit ${tracker.name}`}
            onClick={onEdit}
          >
            Edit
          </button>
          <button
            type="button"
            className="btn"
            aria-label={`${tracker.has_credential ? "Replace" : "Set"} credential for ${tracker.name}`}
            onClick={onCredential}
          >
            {tracker.has_credential ? "Replace credential" : "Set credential"}
          </button>
          <button
            type="button"
            className="btn"
            aria-label={`Test connection to ${tracker.name}`}
            onClick={onTest}
            disabled={busy}
          >
            {testing ? "Testing…" : "Test connection"}
          </button>
          <button
            type="button"
            className="btn"
            aria-label={`${tracker.enabled ? "Disable" : "Enable"} ${tracker.name}`}
            onClick={onToggleEnabled}
            disabled={busy}
          >
            {tracker.enabled ? "Disable" : "Enable"}
          </button>
          <button
            type="button"
            className="btn border-critical/60 text-critical"
            aria-label={`Delete ${tracker.name}`}
            onClick={onDelete}
          >
            Delete
          </button>
        </div>
      </div>
    </li>
  );
}

/** Create or edit the Tracker's own fields. The credential is never part of
 *  this form: it has its own save, and changing the address or kind removes
 *  it, so the dialog says so before saving. */
/** Picks one existing Tracker to be the default when none is set. */
function DefaultTrackerDialog({
  trackers,
  onClose,
  onSaved,
}: {
  trackers: TrackerInfo[];
  onClose: () => void;
  onSaved: () => Promise<void>;
}) {
  const [choice, setChoice] = useState(() => String(trackers[0]!.id));
  const [error, setError] = useState<string | null>(null);
  const [working, setWorking] = useState(false);

  const save = async () => {
    setWorking(true);
    setError(null);
    try {
      await updateTracker(Number(choice), { is_default: true });
      await onSaved();
    } catch (e) {
      setError(errorDetail(e));
    } finally {
      setWorking(false);
    }
  };

  return (
    <Overlay variant="modal" label="Choose default Tracker" onClose={onClose}>
      <h2 className="mb-1 text-base font-semibold">Choose default Tracker</h2>
      <p className="mb-3 text-xs text-text-2">
        A Repo that uses the default Tracker files its issues on the default you choose here.
      </p>
      <AdminError message={error} />
      <div className="flex flex-col gap-3">
        <label className="block text-xs text-text-2">
          Tracker
          <select
            className="control mt-1 w-full text-xs"
            value={choice}
            onChange={(e) => setChoice(e.target.value)}
          >
            {trackers.map((tracker) => (
              <option key={tracker.id} value={tracker.id}>
                {tracker.name} ({trackerKindLabel(tracker.kind)})
              </option>
            ))}
          </select>
        </label>
        <div className="flex justify-end gap-2">
          <button type="button" className="btn" onClick={onClose} disabled={working}>
            Cancel
          </button>
          <button type="button" className="btn" disabled={working} onClick={() => void save()}>
            {working ? "Saving…" : "Make default"}
          </button>
        </div>
      </div>
    </Overlay>
  );
}

function TrackerFormDialog({
  label,
  tracker,
  hasDefault = true,
  onClose,
  onSaved,
}: {
  label: string;
  tracker?: TrackerInfo;
  /** Whether another Tracker is already the default; a new one starts on when none is. */
  hasDefault?: boolean;
  onClose: () => void;
  onSaved: () => Promise<void>;
}) {
  const initial = useMemo(
    () => ({
      name: tracker?.name ?? "",
      kind: tracker?.kind ?? ("github" as TrackerKind),
      address: tracker?.address ?? "",
      issueLabel: tracker?.issue_label ?? "flakeradar",
      declinedLabel: tracker?.declined_label ?? "wontfix",
      destination: tracker?.default_destination ?? "",
      isDefault: tracker?.is_default ?? !hasDefault,
    }),
    [tracker, hasDefault],
  );
  const [name, setName] = useState(initial.name);
  const [kind, setKind] = useState<TrackerKind>(initial.kind);
  const [address, setAddress] = useState(initial.address);
  const [issueLabel, setIssueLabel] = useState(initial.issueLabel);
  const [declinedLabel, setDeclinedLabel] = useState(initial.declinedLabel);
  const [destination, setDestination] = useState(initial.destination);
  const [isDefault, setIsDefault] = useState(initial.isDefault);
  const [confirmAddress, setConfirmAddress] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [working, setWorking] = useState(false);

  const addressChanged = tracker != null && normalizeAddress(address) !== tracker.address;
  const credentialCleared = tracker?.has_credential === true && addressChanged;
  const liveLinksAddressChange = addressChanged && tracker != null && tracker.link_count > 0;
  const changed =
    tracker != null &&
    (name.trim() !== tracker.name ||
      addressChanged ||
      issueLabel.trim() !== tracker.issue_label ||
      declinedLabel.trim() !== tracker.declined_label ||
      (destination.trim() || null) !== tracker.default_destination ||
      isDefault !== tracker.is_default);
  const ready =
    name.trim() !== "" &&
    address.trim() !== "" &&
    issueLabel.trim() !== "" &&
    declinedLabel.trim() !== "" &&
    (tracker == null || changed);

  const save = async () => {
    setWorking(true);
    setError(null);
    try {
      if (tracker == null) {
        const created: TrackerCreate = {
          name: name.trim(),
          kind,
          address: address.trim(),
          issue_label: issueLabel.trim(),
          declined_label: declinedLabel.trim(),
          default_destination: destination.trim() || null,
          enabled: true,
          is_default: isDefault,
        };
        await createTracker(created);
      } else {
        const patch: TrackerPatch = {};
        if (name.trim() !== tracker.name) patch.name = name.trim();
        if (addressChanged) patch.address = address.trim();
        if (issueLabel.trim() !== tracker.issue_label) patch.issue_label = issueLabel.trim();
        if (declinedLabel.trim() !== tracker.declined_label) {
          patch.declined_label = declinedLabel.trim();
        }
        const nextDestination = destination.trim() || null;
        if (nextDestination !== tracker.default_destination) {
          patch.default_destination = nextDestination;
        }
        if (isDefault !== tracker.is_default) patch.is_default = isDefault;
        await updateTracker(tracker.id, patch, confirmAddress);
      }
      await onSaved();
    } catch (e) {
      setError(errorDetail(e));
    } finally {
      setWorking(false);
    }
  };

  return (
    <Overlay variant="modal" label={label} onClose={onClose}>
      <h2 className="mb-3 text-base font-semibold">{label}</h2>
      <AdminError message={error} />
      <div className="flex flex-col gap-3">
        <label className="block text-xs text-text-2">
          Name
          <input
            className="control mt-1 w-full"
            value={name}
            placeholder="github.com"
            spellCheck={false}
            autoComplete="off"
            onChange={(e) => setName(e.target.value)}
          />
        </label>
        <label className="block text-xs text-text-2">
          Kind
          <select
            className="control mt-1 w-full"
            value={kind}
            onChange={(e) => {
              const next = e.target.value as TrackerKind;
              if (next === kind) return;
              const previousDefault = DEFAULT_ADDRESS[kind];
              const nextDefault = DEFAULT_ADDRESS[next];
              setKind(next);
              if (address.trim() === "" || normalizeAddress(address) === previousDefault) {
                setAddress(nextDefault);
              }
            }}
          >
            {KINDS.map((value) => (
              <option key={value} value={value}>
                {trackerKindLabel(value)}
              </option>
            ))}
          </select>
        </label>
        {kind === "plugin" && (
          <p className="text-[11px] text-muted">
            A plugin is an HTTP service that implements the Tracker plugin contract. Its credential
            is the shared Bearer token FlakeRadar sends to the plugin; the Jira or Linear token
            stays in the plugin. The declined label is unused because the plugin reports declined
            itself.
          </p>
        )}
        <div>
          <label className="block text-xs text-text-2">
            Address
            <input
              className="control mt-1 w-full font-mono text-xs"
              value={address}
              placeholder={DEFAULT_ADDRESS[kind]}
              spellCheck={false}
              autoComplete="off"
              inputMode="url"
              aria-describedby="tracker-address-hint"
              onChange={(e) => setAddress(e.target.value)}
            />
          </label>
          <span id="tracker-address-hint" className="mt-1 block text-[11px] text-muted">
            An absolute http or https address, including a subpath when the server has one.
          </span>
        </div>
        <div className="grid gap-3 sm:grid-cols-2">
          <label className="block text-xs text-text-2">
            Issue label
            <input
              className="control mt-1 w-full font-mono text-xs"
              value={issueLabel}
              spellCheck={false}
              autoComplete="off"
              onChange={(e) => setIssueLabel(e.target.value)}
            />
          </label>
          <label className="block text-xs text-text-2">
            Declined label
            <input
              className="control mt-1 w-full font-mono text-xs"
              value={declinedLabel}
              spellCheck={false}
              autoComplete="off"
              onChange={(e) => setDeclinedLabel(e.target.value)}
            />
          </label>
        </div>
        <div>
          <label className="block text-xs text-text-2">
            Default Destination
            <input
              className="control mt-1 w-full font-mono text-xs"
              value={destination}
              placeholder="optional"
              spellCheck={false}
              autoComplete="off"
              aria-describedby="tracker-destination-hint"
              onChange={(e) => setDestination(e.target.value)}
            />
          </label>
          <span id="tracker-destination-hint" className="mt-1 block text-[11px] text-muted">
            Used when a Repo names no Destination. On a Forge, a Repo with none uses its own name.
          </span>
        </div>
        <label className="flex items-center gap-2 text-xs text-text-2">
          <input
            type="checkbox"
            className="size-3.5 accent-(--signal)"
            checked={isDefault}
            onChange={(e) => setIsDefault(e.target.checked)}
          />
          Default Tracker
        </label>
        <p className="text-[11px] text-muted">
          A new Repo with no choice uses the default Tracker. Choosing this one clears the previous
          default.
        </p>
        {tracker != null && (
          <p className="text-xs text-text-2">
            Credential: {tracker.has_credential ? "stored (never shown)." : "none."}
          </p>
        )}
        {tracker?.has_credential === true && (
          <p
            role={credentialCleared ? "alert" : undefined}
            className={
              credentialCleared
                ? "rounded-md border border-critical/60 bg-critical/10 px-3 py-2 text-xs"
                : "text-[11px] text-muted"
            }
          >
            Changing the address or the kind removes the credential. Enter it again.
          </p>
        )}
        {liveLinksAddressChange && tracker != null && (
          <label className="flex items-start gap-2 text-xs text-text-2">
            <input
              type="checkbox"
              className="mt-0.5 size-3.5 accent-(--signal)"
              checked={confirmAddress}
              onChange={(e) => setConfirmAddress(e.target.checked)}
            />
            <span>
              Change the address while {tracker.link_count} live Issue link
              {tracker.link_count === 1 ? "" : "s"} still point at the old address. The links are
              kept. Existing links are checked on the new address next; ones not found there are
              cleared.
            </span>
          </label>
        )}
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
            {working ? "Saving…" : tracker == null ? "Create Tracker" : "Save"}
          </button>
        </div>
      </div>
    </Overlay>
  );
}

/** The one place a credential is entered. It is written to its own route, is
 *  never prefilled from the server, and the field clears after a successful
 *  save. The browser is told this is a new password so it does not autofill. */
function CredentialDialog({
  tracker,
  onClose,
  onSaved,
}: {
  tracker: TrackerInfo;
  onClose: () => void;
  onSaved: () => Promise<void>;
}) {
  const [credential, setCredential] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [working, setWorking] = useState(false);
  const title = `${tracker.has_credential ? "Replace" : "Set"} credential for ${tracker.name}`;

  const save = async () => {
    setWorking(true);
    setError(null);
    try {
      await replaceTrackerCredential(tracker.id, credential);
      setCredential("");
      await onSaved();
    } catch (e) {
      setError(errorDetail(e));
    } finally {
      setWorking(false);
    }
  };

  return (
    <Overlay variant="modal" label={title} onClose={onClose}>
      <h2 className="mb-1 text-base font-semibold [overflow-wrap:anywhere]">{title}</h2>
      <p className="mb-3 text-xs text-text-2">
        The credential is sealed before it is stored and is never shown again. Replacing it keeps
        the Tracker's Issue links.
      </p>
      <AdminError message={error} />
      <div className="flex flex-col gap-3">
        <div>
          <label className="block text-xs text-text-2">
            Credential
            <input
              className="control mt-1 w-full font-mono text-xs"
              type="password"
              name={`tracker-credential-${tracker.id}`}
              value={credential}
              autoComplete="new-password"
              spellCheck={false}
              data-lpignore="true"
              data-1p-ignore="true"
              data-bwignore="true"
              aria-describedby="tracker-credential-hint"
              onChange={(e) => setCredential(e.target.value)}
            />
          </label>
          <span id="tracker-credential-hint" className="mt-1 block text-[11px] text-muted">
            The field is empty after saving and the stored value is never filled in.
          </span>
        </div>
        <div className="flex justify-end gap-2">
          <button type="button" className="btn" onClick={onClose} disabled={working}>
            Cancel
          </button>
          <button
            type="button"
            className="btn"
            disabled={credential === "" || working}
            onClick={() => void save()}
          >
            {working ? "Saving…" : "Save credential"}
          </button>
        </div>
      </div>
    </Overlay>
  );
}
