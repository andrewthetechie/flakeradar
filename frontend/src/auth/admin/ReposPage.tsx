// /admin/repos: every Repo with its Tracker and Destination choice, its
// effective Tracker and Destination, the Edit assignment dialog, and the typed
// Repo/Project deletes. A Repo is created by its first report; deleting one
// removes all its data (docs/api.md), behind a typed confirmation.
import { useCallback, useEffect, useMemo, useState } from "react";
import { Overlay } from "../../components/Overlay";
import { breakable } from "../../breakable";
import { fetchRepos, type RepoInfo } from "../../api";
import { AdminNav } from "./AdminNav";
import { AdminError, AdminSection } from "./pieces";
import { trackerKindLabel } from "./trackerKind";
import { ConfirmDialog } from "../ConfirmDialog";
import { useConfirmAction } from "../useConfirmAction";
import {
  assignRepo,
  deleteProject,
  deleteRepo,
  fetchRepoAssignments,
  fetchTrackers,
  type ForgeKind,
  type ForgeSource,
  type RepoAssignment,
  type RepoAssignmentChoice,
  type TrackerInfo,
} from "../adminApi";
import { ApiRequestError } from "../api";

/** What the typed confirmation is about. */
export type ConfirmTarget =
  { kind: "repo"; name: string } | { kind: "project"; repo: string; project: string };

const targetLabel = (target: ConfirmTarget): string =>
  target.kind === "repo"
    ? `Delete repo ${target.name}`
    : `Delete project ${target.repo} / ${target.project}`;

const typeToConfirm = (target: ConfirmTarget): string =>
  target.kind === "repo" ? target.name : `${target.repo}/${target.project}`;

const errorDetail = (error: unknown): string =>
  error instanceof ApiRequestError ? error.detail : String(error);

const FORGE_KINDS: readonly ForgeKind[] = ["github", "gitlab", "forgejo"];

const forgePlaceholder = (kind: ForgeKind): string =>
  kind === "github"
    ? "https://github.com"
    : kind === "gitlab"
      ? "https://gitlab.com"
      : "https://codeberg.org";

const isForgePlaceholder = (address: string): boolean =>
  FORGE_KINDS.some((kind) => forgePlaceholder(kind) === address);

const forgeSourceLabel = (source: ForgeSource | null): string | null => {
  switch (source) {
    case "manual":
      return "set on this Repo";
    case "tracker":
      return "from the Repo's Tracker";
    case "upload":
      return "from the latest JUnit upload";
    case "pipeline":
      return "from a GitHub Actions Pipeline";
    case null:
      return null;
  }
};

const isUsableForgeAddress = (address: string): boolean => {
  try {
    const url = new URL(address);
    return (
      (url.protocol === "http:" || url.protocol === "https:") &&
      url.username === "" &&
      url.password === "" &&
      url.search === "" &&
      url.hash === ""
    );
  } catch {
    return false;
  }
};

export function ReposPage() {
  const [repos, setRepos] = useState<RepoInfo[] | null>(null);
  const [assignments, setAssignments] = useState<RepoAssignment[]>([]);
  const [trackers, setTrackers] = useState<TrackerInfo[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [target, setTarget] = useState<ConfirmTarget | null>(null);
  const [assigning, setAssigning] = useState<RepoAssignment | null>(null);

  const reload = useCallback(async () => {
    try {
      const [repoList, assignmentPage, trackerPage] = await Promise.all([
        fetchRepos(),
        fetchRepoAssignments(),
        fetchTrackers(),
      ]);
      setRepos(repoList);
      setAssignments(assignmentPage.items);
      setTrackers(trackerPage.items);
      setError(null);
    } catch (e) {
      setError(errorDetail(e));
    }
  }, []);

  useEffect(() => {
    void reload();
  }, [reload]);

  const byRepo = useMemo(
    () => new Map(assignments.map((assignment) => [assignment.repo, assignment])),
    [assignments],
  );

  const confirm = useConfirmAction(() => setTarget(null));

  return (
    <div>
      <h1 className="mb-3 text-lg font-semibold tracking-tight">Repos</h1>
      <AdminNav current="/admin/repos" />
      <AdminError message={error} />
      {trackers.length > 0 && !trackers.some((tracker) => tracker.is_default) && (
        <p
          role="status"
          className="mb-4 rounded-lg border border-signal/60 bg-signal/10 px-3.5 py-2.5 text-[13px]"
        >
          No default Tracker. Repos that use the default file no issues.
        </p>
      )}
      <AdminSection
        title="All repos"
        hint="Every Repo's Tracker and Destination. A Repo is created by its first report; deleting one removes all its data."
      >
        <div className="px-4 py-3">
          {repos && repos.length === 0 && <p className="text-sm text-muted">No repos yet.</p>}
          {repos != null && repos.length > 0 && (
            <ul className="divide-y divide-line">
              {repos.map((repo) => {
                const assignment = byRepo.get(repo.name);
                return (
                  <li key={repo.name} className="py-3 text-[13px] first:pt-0 last:pb-0">
                    <div className="flex flex-wrap items-start justify-between gap-2">
                      <div className="min-w-0">
                        <span className="font-mono [overflow-wrap:anywhere]">
                          {breakable(repo.name)}
                        </span>
                        {assignment && (
                          <AssignmentSummary assignment={assignment} trackers={trackers} />
                        )}
                      </div>
                      <div className="flex flex-wrap gap-1">
                        {assignment && (
                          <button
                            type="button"
                            className="btn"
                            onClick={() => setAssigning(assignment)}
                            aria-label={`Edit assignment for ${repo.name}`}
                          >
                            Edit assignment
                          </button>
                        )}
                        <button
                          type="button"
                          className="btn border-critical/60 text-critical"
                          onClick={() => setTarget({ kind: "repo", name: repo.name })}
                        >
                          Delete repo
                        </button>
                      </div>
                    </div>
                    {repo.projects.length > 0 && (
                      <ul className="mt-2 flex flex-wrap items-center gap-2">
                        {repo.projects.map((project) => (
                          <li
                            key={project.name}
                            className="flex items-center gap-1.5 text-xs text-muted"
                          >
                            <span className="font-mono">{project.name}</span>
                            <button
                              type="button"
                              className="btn px-1.5 py-0.5 text-[11px]"
                              onClick={() =>
                                setTarget({
                                  kind: "project",
                                  repo: repo.name,
                                  project: project.name,
                                })
                              }
                            >
                              Delete project
                            </button>
                          </li>
                        ))}
                      </ul>
                    )}
                  </li>
                );
              })}
            </ul>
          )}
        </div>
      </AdminSection>
      {target && (
        <ConfirmDialog
          label={targetLabel(target)}
          body={
            target.kind === "repo"
              ? "Every project, test, run, execution, job and report of this repo is deleted in one transaction, and the issues FlakeRadar filed are closed. This cannot be undone."
              : "The tests, runs, executions and reports of this project are deleted. The repo and its other projects stay. This cannot be undone."
          }
          confirmText="Delete"
          typeToConfirm={typeToConfirm(target)}
          inputLabel={`Type ${typeToConfirm(target)} to confirm`}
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
      {assigning && (
        <AssignmentDialog
          assignment={assigning}
          trackers={trackers}
          onClose={() => setAssigning(null)}
          onSaved={async () => {
            setAssigning(null);
            await reload();
          }}
        />
      )}
    </div>
  );
}

/** The current choice, effective Tracker and effective Destination of one
 *  Repo, plus the notice when a plugin Tracker resolves to no Destination. */
function AssignmentSummary({
  assignment,
  trackers,
}: {
  assignment: RepoAssignment;
  trackers: TrackerInfo[];
}) {
  const noTracker = assignment.effective_tracker_name == null;
  const effectiveTracker = trackers.find(
    (tracker) => tracker.id === assignment.effective_tracker_id,
  );
  const pluginNeedsDestination =
    assignment.effective_tracker_kind === "plugin" && assignment.effective_destination == null;
  const nestedForgeWithoutLinks =
    (assignment.effective_forge_kind === "github" ||
      assignment.effective_forge_kind === "forgejo") &&
    assignment.repo.split("/").length !== 2;
  const choice = assignment.use_default_tracker
    ? "Default Tracker"
    : assignment.tracker_id != null
      ? `Named Tracker: ${assignment.tracker_name ?? assignment.effective_tracker_name ?? `#${assignment.tracker_id}`}`
      : "No Tracker";
  const sourceLabel = forgeSourceLabel(assignment.effective_forge_source);
  return (
    <div className="mt-1">
      <dl className="grid grid-cols-[auto_1fr] gap-x-2 gap-y-0.5 text-xs text-text-2">
        <dt>Choice</dt>
        <dd>{choice}</dd>
        {!noTracker && (
          <>
            <dt>Tracker in use</dt>
            <dd>
              {`${assignment.effective_tracker_name} (${trackerKindLabel(assignment.effective_tracker_kind)})`}
              {effectiveTracker != null && !effectiveTracker.enabled ? " — disabled" : ""}
            </dd>
          </>
        )}
        {assignment.destination != null && (
          <>
            <dt>Destination override</dt>
            <dd className="font-mono [overflow-wrap:anywhere]">
              {breakable(assignment.destination)}
            </dd>
          </>
        )}
        {!noTracker && (
          <>
            <dt>Destination in use</dt>
            <dd className="font-mono [overflow-wrap:anywhere]">
              {assignment.effective_destination == null
                ? "none"
                : breakable(assignment.effective_destination)}
            </dd>
          </>
        )}
        <dt>Upload Forge</dt>
        <dd>
          {assignment.upload_forge_address == null ? (
            "none"
          ) : (
            <>
              {trackerKindLabel(assignment.upload_forge_kind)} at{" "}
              <span className="font-mono [overflow-wrap:anywhere]">
                {breakable(assignment.upload_forge_address)}
              </span>
            </>
          )}
        </dd>
        <dt>Source links</dt>
        <dd>
          {assignment.effective_forge_address == null ? (
            "No known Forge, so no source links."
          ) : nestedForgeWithoutLinks ? (
            "No source links: GitHub and Forgejo Repos have two path parts. Choose GitLab or Automatic."
          ) : !isUsableForgeAddress(assignment.effective_forge_address) ? (
            "No source links: the Forge address is not an absolute http or https web address."
          ) : (
            <>
              Open on {trackerKindLabel(assignment.effective_forge_kind)} at{" "}
              <span className="font-mono [overflow-wrap:anywhere]">
                {breakable(assignment.effective_forge_address)}
              </span>
              {sourceLabel == null ? null : ` (${sourceLabel})`}
            </>
          )}
        </dd>
      </dl>
      {noTracker && (
        <p className="mt-1 text-xs text-muted">
          No Tracker resolves for this Repo, so nothing is filed.
        </p>
      )}
      {pluginNeedsDestination && (
        <p className="mt-1 rounded-md border border-critical/60 bg-critical/10 px-2.5 py-1.5 text-xs">
          This plugin Tracker needs a Destination for this Repo, and resolves to none. Nothing is
          filed until one is set.
        </p>
      )}
    </div>
  );
}

/** One Repo's Tracker and Destination choice: the default Tracker, a named
 *  Tracker or no Tracker, plus its own Destination override. */
function AssignmentDialog({
  assignment,
  trackers,
  onClose,
  onSaved,
}: {
  assignment: RepoAssignment;
  trackers: TrackerInfo[];
  onClose: () => void;
  onSaved: () => Promise<void>;
}) {
  const initialChoice = assignment.use_default_tracker
    ? "default"
    : assignment.tracker_id != null
      ? `tracker:${assignment.tracker_id}`
      : "none";
  const [choice, setChoice] = useState(initialChoice);
  const [destination, setDestination] = useState(assignment.destination ?? "");
  const [forgeKind, setForgeKind] = useState<ForgeKind | "automatic">(
    assignment.forge_kind ?? "automatic",
  );
  const [forgeAddress, setForgeAddress] = useState(assignment.forge_address ?? "");
  const [clearUploadForge, setClearUploadForge] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [working, setWorking] = useState(false);

  const useDefault = choice === "default";
  const namedId = choice.startsWith("tracker:") ? Number(choice.slice("tracker:".length)) : null;
  const selectedTracker =
    namedId != null
      ? trackers.find((tracker) => tracker.id === namedId)
      : useDefault
        ? trackers.find((tracker) => tracker.is_default)
        : undefined;
  const trimmedDestination = destination.trim();
  const pluginNeedsDestination =
    selectedTracker?.kind === "plugin" &&
    trimmedDestination === "" &&
    selectedTracker.default_destination == null;

  const save = async () => {
    setError(null);
    if (pluginNeedsDestination) {
      setError("This plugin Tracker needs a Destination for this Repo. Enter one.");
      return;
    }
    setWorking(true);
    try {
      const body: RepoAssignmentChoice = {
        use_default_tracker: useDefault,
        tracker_id: namedId,
        destination: trimmedDestination || null,
        forge_kind: forgeKind === "automatic" ? null : forgeKind,
        forge_address: forgeKind === "automatic" ? null : forgeAddress.trim(),
        clear_upload_forge: clearUploadForge,
      };
      await assignRepo(assignment.repo, body);
      await onSaved();
    } catch (e) {
      setError(errorDetail(e));
    } finally {
      setWorking(false);
    }
  };

  const title = `Edit assignment for ${assignment.repo}`;
  return (
    <Overlay variant="modal" label={title} onClose={onClose}>
      <h2 className="mb-3 text-base font-semibold [overflow-wrap:anywhere]">
        Tracker and Destination for {breakable(assignment.repo)}
      </h2>
      <AdminError message={error} />
      <div className="flex flex-col gap-3">
        <label className="block text-xs text-text-2">
          Tracker
          <select
            className="control mt-1 w-full text-xs"
            value={choice}
            onChange={(e) => {
              setChoice(e.target.value);
              setError(null);
            }}
          >
            <option value="default">Use the default Tracker</option>
            <option value="none">No Tracker — file nothing</option>
            {trackers.map((tracker) => (
              <option key={tracker.id} value={`tracker:${tracker.id}`}>
                {tracker.name} ({trackerKindLabel(tracker.kind)})
                {tracker.enabled ? "" : " — disabled"}
              </option>
            ))}
          </select>
        </label>
        <p className="text-[11px] text-muted">
          {useDefault
            ? selectedTracker == null
              ? "No default Tracker is set; this Repo files nothing until one is chosen."
              : `Using the default Tracker: ${selectedTracker.name} (${trackerKindLabel(selectedTracker.kind)}).`
            : selectedTracker == null
              ? "No Tracker: nothing is filed for this Repo."
              : `Using ${selectedTracker.name} (${trackerKindLabel(selectedTracker.kind)}).`}
        </p>
        <div>
          <label className="block text-xs text-text-2">
            Destination override
            <input
              className="control mt-1 w-full font-mono text-xs"
              value={destination}
              placeholder="optional"
              spellCheck={false}
              autoComplete="off"
              aria-describedby="assignment-destination-hint"
              onChange={(e) => {
                setDestination(e.target.value);
                setError(null);
              }}
            />
          </label>
          <span id="assignment-destination-hint" className="mt-1 block text-[11px] text-muted">
            Leave empty for the Tracker's default Destination, or the Repo's own name on a Forge.
          </span>
        </div>
        {pluginNeedsDestination && (
          <p id="assignment-destination-reason" className="text-[11px] text-critical">
            This plugin Tracker needs a Destination for this Repo. Enter one, or set a default
            Destination on the Tracker.
          </p>
        )}
        <div>
          <label className="block text-xs text-text-2">
            Source forge
            <select
              className="control mt-1 w-full text-xs"
              value={forgeKind}
              onChange={(e) => {
                const next = e.target.value as ForgeKind | "automatic";
                setForgeKind(next);
                if (
                  next !== "automatic" &&
                  (forgeAddress === "" || isForgePlaceholder(forgeAddress))
                ) {
                  setForgeAddress(forgePlaceholder(next));
                }
                setError(null);
              }}
            >
              <option value="automatic">Automatic</option>
              {FORGE_KINDS.map((kind) => (
                <option key={kind} value={kind}>
                  {trackerKindLabel(kind)}
                </option>
              ))}
            </select>
          </label>
          <span className="mt-1 block text-[11px] text-muted">
            {forgeKind === "automatic"
              ? "Use the Repo's Tracker when it is a Forge, or github.com when a Pipeline report names the github provider."
              : `Source links open on this ${trackerKindLabel(forgeKind)}.`}
          </span>
        </div>
        {forgeKind !== "automatic" && (
          <div>
            <label className="block text-xs text-text-2">
              Forge address
              <input
                className="control mt-1 w-full font-mono text-xs"
                value={forgeAddress}
                placeholder={forgePlaceholder(forgeKind)}
                spellCheck={false}
                autoComplete="off"
                onChange={(e) => {
                  setForgeAddress(e.target.value);
                  setError(null);
                }}
              />
            </label>
            <span className="mt-1 block text-[11px] text-muted">
              The web address of the Forge, such as https://github.com.
            </span>
          </div>
        )}
        {assignment.upload_forge_address != null && (
          <div>
            <span className="block text-xs text-text-2">Upload Forge</span>
            <p className="mt-1 text-[11px] text-muted">
              {trackerKindLabel(assignment.upload_forge_kind)} at{" "}
              <span className="font-mono [overflow-wrap:anywhere]">
                {breakable(assignment.upload_forge_address)}
              </span>
            </p>
            {clearUploadForge ? (
              <p className="mt-1 text-[11px] text-muted">
                The upload Forge is cleared when you save. The next JUnit upload that names a Forge
                sets it again.
              </p>
            ) : (
              <>
                <button
                  type="button"
                  className="btn mt-1 px-1.5 py-0.5 text-[11px]"
                  onClick={() => {
                    setClearUploadForge(true);
                    setError(null);
                  }}
                >
                  Clear upload Forge
                </button>
                <p className="mt-1 text-[11px] text-muted">
                  The next JUnit upload that names a Forge sets it again.
                </p>
              </>
            )}
          </div>
        )}
        <div className="mt-1 flex justify-end gap-2">
          <button type="button" className="btn" onClick={onClose} disabled={working}>
            Cancel
          </button>
          <button
            type="button"
            className="btn"
            disabled={working}
            aria-describedby={pluginNeedsDestination ? "assignment-destination-reason" : undefined}
            onClick={() => void save()}
          >
            {working ? "Saving…" : "Save assignment"}
          </button>
        </div>
      </div>
    </Overlay>
  );
}
