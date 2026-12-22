// /admin/repos: the Repos and Projects of the instance, with the deletes. A
// Repo is created by its first report; deleting one removes all its data
// (docs/api.md), behind a typed confirmation, admins only.
import { useCallback, useEffect, useState } from "react";
import { breakable } from "../../breakable";
import { fetchRepos, type RepoInfo } from "../../api";
import { ApiRequestError } from "../api";
import { AdminNav } from "./AdminNav";
import { AdminError, AdminSection } from "./pieces";
import { ConfirmDialog } from "../ConfirmDialog";
import { useConfirmAction } from "../useConfirmAction";
import { deleteProject, deleteRepo } from "../adminApi";

/** What the typed confirmation is about. */
export type ConfirmTarget =
  { kind: "repo"; name: string } | { kind: "project"; repo: string; project: string };

const targetLabel = (target: ConfirmTarget): string =>
  target.kind === "repo"
    ? `Delete repo ${target.name}`
    : `Delete project ${target.repo} / ${target.project}`;

const typeToConfirm = (target: ConfirmTarget): string =>
  target.kind === "repo" ? target.name : `${target.repo}/${target.project}`;

export function ReposPage() {
  const [repos, setRepos] = useState<RepoInfo[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [target, setTarget] = useState<ConfirmTarget | null>(null);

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
    <div>
      <h1 className="mb-3 text-lg font-semibold tracking-tight">Repos</h1>
      <AdminNav current="/admin/repos" />
      <AdminSection
        title="All repos"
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
                      <li
                        key={project.name}
                        className="flex items-center gap-1.5 text-xs text-muted"
                      >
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
      </AdminSection>
      {target && (
        <ConfirmDialog
          label={targetLabel(target)}
          body={
            target.kind === "repo"
              ? "Every project, test, run, execution, job and report of this repo is deleted in one transaction, and the GitHub issues FlakeRadar filed are closed. This cannot be undone."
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
    </div>
  );
}
