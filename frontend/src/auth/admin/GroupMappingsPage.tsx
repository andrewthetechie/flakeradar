// /admin/group-mappings (issue 432, PR 2): the rules table, add/edit/remove,
// the live preview, and the confirmation dialog with the admin and session
// warnings. A save sends the preview the admin confirmed and the rule list the
// page started from, so a login or a second admin cannot slip underneath it.
import { useEffect, useMemo, useRef, useState } from "react";
import { breakable } from "../../breakable";
import { Overlay } from "../../components/Overlay";
import { AdminNav } from "./AdminNav";
import { AccessPill, AdminError, AdminSection } from "./pieces";
import { scopeSentence } from "./scopeSentence";
import {
  adminCountLine,
  confirmationLines,
  countLines,
  GROUP_HELP,
  GROUP_MAPPING_INTRO,
  groupProblem,
  rulesAreValid,
  sameRules,
} from "./groupMapping";
import {
  fetchGroupMappings,
  previewGroupMappings,
  saveGroupMappings,
  type GroupMappingPreview,
  type GroupMappingRule,
  type GroupMappingSave,
} from "../adminApi";
import type { AccessLevel } from "../api";
import { ApiRequestError } from "../api";
import { ConfirmDialog } from "../ConfirmDialog";
import { ScopeEditor } from "../ScopeEditor";

const LEVELS: readonly AccessLevel[] = ["read", "write", "admin"];

const errorText = (e: unknown) => (e instanceof ApiRequestError ? e.detail : String(e));

interface EditState {
  rule: GroupMappingRule | null;
  index: number | null;
}

export function GroupMappingsPage() {
  const [loaded, setLoaded] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [baseRules, setBaseRules] = useState<GroupMappingRule[]>([]);
  const [rules, setRules] = useState<GroupMappingRule[]>([]);
  const [pageError, setPageError] = useState<string | null>(null);
  const [preview, setPreview] = useState<GroupMappingPreview | null>(null);
  const [previewFor, setPreviewFor] = useState<string | null>(null);
  const [previewError, setPreviewError] = useState<string | null>(null);
  const [previewing, setPreviewing] = useState(false);
  const [previewRound, setPreviewRound] = useState(0);
  const [saved, setSaved] = useState<GroupMappingSave | null>(null);
  const [editing, setEditing] = useState<EditState | null>(null);
  const [confirming, setConfirming] = useState<GroupMappingPreview | null>(null);
  const [saving, setSaving] = useState(false);
  const addButton = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    let cancelled = false;
    fetchGroupMappings()
      .then((list) => {
        if (cancelled) return;
        setBaseRules(list.rules);
        setRules(list.rules);
        setPreviewError(null);
        setLoadError(null);
        setLoaded(true);
      })
      .catch((e) => {
        if (cancelled) return;
        setLoadError(errorText(e));
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const rulesKey = useMemo(() => JSON.stringify(rules), [rules]);
  const valid = rulesAreValid(rules);

  useEffect(() => {
    if (!loaded) return;
    if (!valid) {
      setPreviewing(false);
      setPreviewFor(null);
      return;
    }
    let cancelled = false;
    setPreviewing(true);
    setPreviewFor(null);
    previewGroupMappings(rules)
      .then((result) => {
        if (cancelled) return;
        setPreview(result);
        setPreviewFor(rulesKey);
        setPreviewError(null);
        setPreviewing(false);
      })
      .catch((e) => {
        if (cancelled) return;
        setPreviewError(errorText(e));
        setPreviewing(false);
      });
    return () => {
      cancelled = true;
    };
  }, [loaded, valid, rules, rulesKey, previewRound]);

  const dirty = loaded && !sameRules(rules, baseRules);
  const matchedPreview = valid && previewFor === rulesKey ? preview : null;
  const saveDisabled = matchedPreview === null || matchedPreview.admins_after === 0 || !dirty;

  useEffect(() => {
    if (!dirty) return;
    const onBeforeUnload = (e: BeforeUnloadEvent) => {
      e.preventDefault();
      e.returnValue = "";
    };
    window.addEventListener("beforeunload", onBeforeUnload);
    return () => window.removeEventListener("beforeunload", onBeforeUnload);
  }, [dirty]);

  const previewAgain = () => {
    setPageError(null);
    setPreviewError(null);
    setPreviewFor(null);
    setPreviewRound((n) => n + 1);
  };

  const removeRule = (index: number) => {
    setRules((current) => current.filter((_, i) => i !== index));
    setSaved(null);
    setPageError(null);
    addButton.current!.focus();
  };

  const save = async (expected: GroupMappingPreview) => {
    setSaving(true);
    try {
      const result = await saveGroupMappings({
        rules,
        expected,
        expected_before: baseRules,
      });
      setConfirming(null);
      setBaseRules(result.rules);
      setRules(result.rules);
      setPreviewFor(null);
      setSaved(result);
      setPageError(null);
      setPreviewError(null);
    } catch (e) {
      const detail = errorText(e);
      setConfirming(null);
      setPageError(detail);
      setPreviewFor(null);
      if (e instanceof ApiRequestError && e.status === 409) {
        try {
          const latest = await fetchGroupMappings();
          setBaseRules(latest.rules);
        } catch {
          // Keep the rules this page started from; the admin can preview again.
        }
        setPreviewRound((n) => n + 1);
      }
    } finally {
      setSaving(false);
    }
  };

  return (
    <div>
      <h1 className="mb-3 text-lg font-semibold tracking-tight">Group mapping</h1>
      <AdminNav current="/admin/group-mappings" />
      <AdminError message={loadError ?? pageError} />
      {dirty && (
        <p role="status" className="mb-3 text-xs text-signal">
          Unsaved changes
        </p>
      )}
      {saved && (
        <div
          role="status"
          className="mb-4 rounded-md border border-line bg-surface px-4 py-3 text-[13px]"
        >
          <p className="font-semibold">Group mapping saved.</p>
          <ul className="mt-1 list-inside list-disc text-text-2">
            {countLines(saved).map((line) => (
              <li key={line}>{line}</li>
            ))}
          </ul>
        </div>
      )}
      {loaded && (
        <>
          <AdminSection
            title="Rules"
            hint="Each rule maps one provider group to an Access level and a Scope."
            actions={
              <button
                ref={addButton}
                type="button"
                className="btn py-1.5 text-sm"
                onClick={() => setEditing({ rule: null, index: null })}
              >
                Add rule
              </button>
            }
          >
            {rules.length === 0 ? (
              <p className="px-4 py-3 text-[13px] text-text-2">{GROUP_MAPPING_INTRO}</p>
            ) : (
              <div className="overflow-x-auto">
                <table className="w-full text-left text-[13px]">
                  <thead>
                    <tr className="border-b border-line text-xs text-muted">
                      <th scope="col" className="px-4 py-1.5 font-medium">
                        Group
                      </th>
                      <th scope="col" className="px-4 py-1.5 font-medium">
                        Access level
                      </th>
                      <th scope="col" className="px-4 py-1.5 font-medium">
                        Scope
                      </th>
                      <th scope="col" className="px-4 py-1.5 text-right font-medium">
                        Actions
                      </th>
                    </tr>
                  </thead>
                  <tbody>
                    {rules.map((rule, index) => (
                      <tr key={rule.group} className="border-b border-line/60 align-top">
                        <td className="max-w-56 px-4 py-1.5 font-mono text-xs [overflow-wrap:anywhere]">
                          {breakable(rule.group)}
                        </td>
                        <td className="px-4 py-1.5">
                          <AccessPill level={rule.access_level} />
                        </td>
                        <td className="max-w-72 px-4 py-1.5">
                          {rule.all_repos ? (
                            scopeSentence(true, [])
                          ) : rule.repos.length === 0 ? (
                            <span className="text-muted">Sign-in only, no Repos</span>
                          ) : (
                            scopeSentence(false, rule.repos)
                          )}
                        </td>
                        <td className="px-4 py-1.5">
                          <div className="flex flex-wrap justify-end gap-1">
                            <button
                              type="button"
                              className="btn"
                              aria-label={`Edit rule for ${rule.group}`}
                              onClick={() => setEditing({ rule, index })}
                            >
                              Edit
                            </button>
                            <button
                              type="button"
                              className="btn border-critical/60 text-critical"
                              aria-label={`Remove rule for ${rule.group}`}
                              onClick={() => removeRule(index)}
                            >
                              Remove
                            </button>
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
            <AdminSection
              title="Preview"
              hint="What saving the current rules does to Users and admins."
              actions={
                <div className="flex flex-wrap gap-2">
                  <button
                    type="button"
                    className="btn py-1.5 text-sm"
                    disabled={!valid}
                    onClick={previewAgain}
                  >
                    Preview again
                  </button>
                  <button
                    type="button"
                    className="btn py-1.5 text-sm"
                    disabled={saveDisabled}
                    onClick={() => setConfirming(preview)}
                  >
                    Save
                  </button>
                </div>
              }
            >
              <div className="px-4 py-3 text-[13px]">
                <AdminError message={previewError} />
                {previewing && (
                  <p role="status" className="text-xs text-muted">
                    Checking what these rules do…
                  </p>
                )}
                {preview && (
                  <>
                    <ul className="list-inside list-disc text-text-2">
                      {countLines(preview).map((line) => (
                        <li key={line}>{line}</li>
                      ))}
                    </ul>
                    <p className="mt-2 text-text-2">{adminCountLine(preview)}</p>
                    {preview.admins_after === 0 && (
                      <p
                        role="alert"
                        className="mt-2 rounded-md border border-critical/60 bg-critical/10 px-3 py-2 text-[13px]"
                      >
                        This save leaves no admin who can sign in. Add an admin rule or a local
                        admin first.
                      </p>
                    )}
                  </>
                )}
              </div>
            </AdminSection>
          </div>
        </>
      )}

      {editing && (
        <RuleDialog
          label={editing.rule ? `Edit rule for ${editing.rule.group}` : "Add rule"}
          rule={editing.rule}
          otherGroups={rules.filter((_, i) => i !== editing.index).map((rule) => rule.group)}
          onClose={() => setEditing(null)}
          onSave={(rule) => {
            setRules((current) =>
              editing.index === null
                ? [...current, rule]
                : current.map((existing, i) => (i === editing.index ? rule : existing)),
            );
            setEditing(null);
            setSaved(null);
            setPageError(null);
          }}
        />
      )}

      {confirming && (
        <ConfirmDialog
          label="Save Group mapping"
          body={
            <div className="flex flex-col gap-2">
              {confirmationLines(confirming).map((line) => (
                <p
                  key={line.text}
                  className={
                    line.warning
                      ? "rounded-md border border-critical/60 bg-critical/10 px-3 py-2 text-[13px]"
                      : undefined
                  }
                >
                  {line.text}
                </p>
              ))}
            </div>
          }
          confirmText="Save changes"
          busy={saving}
          onClose={() => setConfirming(null)}
          onConfirm={() => void save(confirming)}
        />
      )}
    </div>
  );
}

/** Add or edit one rule: the exact group name, Access level and Scope. */
function RuleDialog({
  label,
  rule,
  otherGroups,
  onClose,
  onSave,
}: {
  label: string;
  rule: GroupMappingRule | null;
  otherGroups: readonly string[];
  onClose: () => void;
  onSave: (rule: GroupMappingRule) => void;
}) {
  const [group, setGroup] = useState(rule?.group ?? "");
  const [accessLevel, setAccessLevel] = useState<AccessLevel>(rule?.access_level ?? "read");
  const [allRepos, setAllRepos] = useState(rule?.all_repos ?? false);
  const [repos, setRepos] = useState<string[]>(rule?.repos ?? []);
  const [signInOnly, setSignInOnly] = useState(
    rule !== null && rule.access_level !== "admin" && !rule.all_repos && rule.repos.length === 0,
  );
  const problem = groupProblem(group, otherGroups);
  const admin = accessLevel === "admin";
  const effectiveAll = admin ? true : allRepos;
  const scopeReady = admin || effectiveAll || repos.length > 0 || signInOnly;
  const ready = problem === null && scopeReady;

  const changeLevel = (next: AccessLevel) => {
    if (next === "admin") {
      setAllRepos(true);
      setRepos([]);
      setSignInOnly(false);
    } else if (accessLevel === "admin") {
      setAllRepos(false);
      setRepos([]);
      setSignInOnly(false);
    }
    setAccessLevel(next);
  };

  return (
    <Overlay variant="modal" label={label} onClose={onClose}>
      <h2 className="mb-3 text-base font-semibold">{label}</h2>
      <div className="flex flex-col gap-3">
        <label className="block text-xs text-text-2">
          Group
          <input
            className="control mt-1 w-full font-mono"
            value={group}
            spellCheck={false}
            autoComplete="off"
            aria-invalid={problem !== null}
            aria-describedby={problem !== null ? "rule-group-error" : "rule-group-help"}
            onChange={(e) => setGroup(e.target.value)}
          />
        </label>
        <p id="rule-group-help" className="text-[11px] text-muted">
          {GROUP_HELP}
        </p>
        {problem !== null && (
          <p id="rule-group-error" className="text-[11px] text-critical">
            {problem}
          </p>
        )}
        <label className="block text-xs text-text-2">
          Access level
          <select
            className="control mt-1 w-full"
            value={accessLevel}
            onChange={(e) => changeLevel(e.target.value as AccessLevel)}
          >
            {LEVELS.map((level) => (
              <option key={level} value={level}>
                {level}
              </option>
            ))}
          </select>
        </label>
        {admin ? (
          <p className="text-xs text-muted">An admin always has all Repos.</p>
        ) : (
          <fieldset>
            <legend className="mb-1 text-xs text-text-2">Scope</legend>
            <ScopeEditor
              scope={repos}
              onChange={(next) => {
                setRepos(next);
                if (next.length > 0) setSignInOnly(false);
              }}
              allRepos={effectiveAll}
              onAllReposChange={(all) => {
                setAllRepos(all);
                if (all) setSignInOnly(false);
              }}
            />
            <label className="mt-2 flex items-center gap-2 text-xs text-text-2">
              <input
                type="checkbox"
                className="size-3.5 accent-(--signal)"
                checked={signInOnly}
                onChange={(e) => {
                  const on = e.target.checked;
                  setSignInOnly(on);
                  if (on) {
                    setAllRepos(false);
                    setRepos([]);
                  }
                }}
              />
              Sign-in only, no Repos
            </label>
            {!scopeReady && (
              <p id="rule-scope-error" className="mt-1 text-[11px] text-critical">
                Choose all Repos, add at least one Repo, or choose Sign-in only, no Repos.
              </p>
            )}
          </fieldset>
        )}
        <div className="mt-1 flex justify-end gap-2">
          <button type="button" className="btn" onClick={onClose}>
            Cancel
          </button>
          <button
            type="button"
            className="btn"
            disabled={!ready}
            aria-describedby={
              problem !== null ? "rule-group-error" : !scopeReady ? "rule-scope-error" : undefined
            }
            onClick={() =>
              onSave({
                group,
                access_level: accessLevel,
                all_repos: effectiveAll,
                repos: effectiveAll || signInOnly ? [] : repos,
              })
            }
          >
            Save rule
          </button>
        </div>
      </div>
    </Overlay>
  );
}
