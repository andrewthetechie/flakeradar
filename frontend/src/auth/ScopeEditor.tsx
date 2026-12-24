import { useState } from "react";
import { breakable } from "../breakable";

/** Names the person types into a Scope that no Repo carries yet are the point:
 *  a new Repo starts with its own token (issue 430, story 4). One chip per
 *  name, a text input plus Add, Enter adds too. The server normalizes names;
 *  the editor only trims and refuses duplicates. */
export function ScopeEditor({
  scope,
  onChange,
  allRepos,
  onAllReposChange,
}: {
  scope: string[];
  onChange: (scope: string[]) => void;
  allRepos: boolean;
  onAllReposChange: (all: boolean) => void;
}) {
  const [draft, setDraft] = useState("");
  const trimmed = draft.trim();
  const duplicate = trimmed !== "" && scope.includes(trimmed);

  const add = () => {
    if (trimmed === "" || duplicate) return;
    onChange([...scope, trimmed]);
    setDraft("");
  };

  return (
    <div>
      <label className="flex items-center gap-2 text-xs text-text-2">
        <input
          type="checkbox"
          className="size-3.5 accent-(--signal)"
          checked={allRepos}
          onChange={(e) => onAllReposChange(e.target.checked)}
        />
        All repos
      </label>
      {!allRepos && (
        <div className="mt-2">
          {scope.length > 0 && (
            <ul className="mb-2 flex flex-wrap gap-1.5" aria-label="Scoped repos">
              {scope.map((name) => (
                <li
                  key={name}
                  className="flex items-center gap-1 rounded-md border border-line bg-surface-2 px-2 py-0.5 font-mono text-xs"
                >
                  <span className="[overflow-wrap:anywhere]">{breakable(name)}</span>
                  <button
                    type="button"
                    className="text-muted hover:text-critical"
                    aria-label={`Remove ${name}`}
                    onClick={() => onChange(scope.filter((r) => r !== name))}
                  >
                    ×
                  </button>
                </li>
              ))}
            </ul>
          )}
          <div className="flex items-center gap-1.5">
            <input
              className="control w-56 font-mono text-xs"
              value={draft}
              placeholder="owner/name or group/subgroup/name — may not exist yet"
              aria-label="Repo name to add to the scope"
              spellCheck={false}
              autoComplete="off"
              onChange={(e) => setDraft(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") {
                  e.preventDefault();
                  add();
                }
              }}
            />
            <button
              type="button"
              className="btn"
              onClick={add}
              disabled={trimmed === "" || duplicate}
            >
              Add
            </button>
          </div>
          {duplicate && <p className="mt-1 text-xs text-critical">Already in the scope.</p>}
          <p className="mt-1 text-xs text-muted">
            A name that no Repo carries yet is allowed; the Repo joins the scope on its first
            report.
          </p>
        </div>
      )}
    </div>
  );
}
