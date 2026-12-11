import { useEffect, useState } from "react";
import { FAILURE_CATEGORIES, type FailureCategory, type IssueFilter, type SortKey } from "../api";
import { LIST_FILTERS, type ListFilterField, type ListFilters, type ViewState } from "../urlState";

const SORT_LABELS: Record<SortKey, string> = {
  score: "Flakiness score",
  last_seen: "Last seen",
  proven: "Proven flakes",
  impact: "Impact",
};

const ISSUE_LABELS: Record<IssueFilter, string> = {
  linked: "Linked",
  none: "None",
};

/** Keystrokes wait this long before the search hits the API. */
const SEARCH_DEBOUNCE_MS = 300;

/** Window of the "New in the last N days" filter, matching the API's new_flaky_7d. */
const NEW_FLAKY_DAYS = 7;

export function LeaderboardControls({
  filters,
  stableLabel = "Show stable tests",
  searchPlaceholder,
  causeCounts,
  pipelines,
  onFilterPatch,
}: {
  /** The filter slice of the view this leaderboard lists, from `listFilterSlice`. */
  filters: ListFilters;
  stableLabel?: string;
  searchPlaceholder?: string;
  /** Tests view: counts per category, from the tests summary. */
  causeCounts?: Record<FailureCategory, number> | null;
  /** Jobs view: Pipeline names of the current scope, from the job summary. */
  pipelines?: string[] | null;
  /** One seam for every control: the patch lands on App's `setView`. */
  onFilterPatch: (patch: Partial<ViewState>) => void;
}) {
  // Which views offer which filter is stated once, in `LIST_FILTERS[].views`: a
  // control renders exactly when its descriptor lists the view being rendered.
  const offers = (field: ListFilterField): boolean =>
    LIST_FILTERS.some((d) => d.field === field && d.views.includes(filters.view));

  // Local text so typing stays instant; the URL (and a fetch) only sees the
  // term once the keystrokes have been quiet for SEARCH_DEBOUNCE_MS.
  const [text, setText] = useState(filters.q);
  // Keep in sync with the URL for back / forward navigation.
  useEffect(() => setText(filters.q), [filters.q]);
  useEffect(() => {
    if (text === filters.q) return;
    const timer = setTimeout(() => onFilterPatch({ q: text }), SEARCH_DEBOUNCE_MS);
    return () => clearTimeout(timer);
  }, [text, filters.q, onFilterPatch]);

  return (
    <div className="flex flex-wrap items-center gap-4 text-xs text-text-2">
      {offers("q") && (
        <label className="flex items-center gap-2">
          Search
          <input
            type="search"
            className="control py-0.5 text-xs"
            value={text}
            maxLength={200}
            placeholder={searchPlaceholder}
            onChange={(e) => setText(e.target.value)}
          />
        </label>
      )}
      {offers("sort") && (
        <label className="flex items-center gap-2">
          Sort by
          <select
            className="control py-0.5 text-xs"
            value={filters.sort}
            onChange={(e) => onFilterPatch({ sort: e.target.value as SortKey })}
          >
            {(Object.keys(SORT_LABELS) as SortKey[]).map((k) => (
              <option key={k} value={k}>
                {SORT_LABELS[k]}
              </option>
            ))}
          </select>
        </label>
      )}
      {offers("cause") && (
        <label className="flex items-center gap-2">
          Likely cause
          <select
            className="control py-0.5 text-xs"
            value={filters.cause ?? ""}
            onChange={(e) =>
              onFilterPatch({ cause: (e.target.value || null) as FailureCategory | null })
            }
          >
            <option value="">Any</option>
            {FAILURE_CATEGORIES.map((c) => (
              <option key={c} value={c}>
                {causeCounts ? `${c} (${causeCounts[c]})` : c}
              </option>
            ))}
          </select>
        </label>
      )}
      {offers("pipeline") && (
        <label className="flex items-center gap-2">
          Pipeline
          <select
            className="control py-0.5 text-xs"
            value={filters.pipeline ?? ""}
            onChange={(e) => onFilterPatch({ pipeline: e.target.value || null })}
          >
            <option value="">All</option>
            {(pipelines ?? []).map((name) => (
              <option key={name} value={name}>
                {name}
              </option>
            ))}
          </select>
        </label>
      )}
      {offers("issue") && (
        <label className="flex items-center gap-2">
          Issue
          <select
            className="control py-0.5 text-xs"
            value={filters.issue ?? ""}
            onChange={(e) =>
              onFilterPatch({ issue: (e.target.value || null) as IssueFilter | null })
            }
          >
            <option value="">Any</option>
            {(Object.keys(ISSUE_LABELS) as IssueFilter[]).map((i) => (
              <option key={i} value={i}>
                {ISSUE_LABELS[i]}
              </option>
            ))}
          </select>
        </label>
      )}
      {offers("showStable") && (
        <label className="flex cursor-pointer items-center gap-2">
          <input
            type="checkbox"
            className="size-3.5 accent-(--signal)"
            checked={filters.showStable}
            onChange={(e) => onFilterPatch({ showStable: e.target.checked })}
          />
          {stableLabel}
        </label>
      )}
      {offers("quarantined") && (
        <label className="flex cursor-pointer items-center gap-2">
          <input
            type="checkbox"
            className="size-3.5 accent-(--signal)"
            checked={filters.quarantined}
            onChange={(e) => onFilterPatch({ quarantined: e.target.checked })}
          />
          Quarantined only
        </label>
      )}
      {offers("broken") && (
        <label className="flex cursor-pointer items-center gap-2">
          <input
            type="checkbox"
            className="size-3.5 accent-(--signal)"
            checked={filters.broken}
            onChange={(e) => onFilterPatch({ broken: e.target.checked })}
          />
          Broken on default branch
        </label>
      )}
      {offers("acknowledged") && (
        <label className="flex cursor-pointer items-center gap-2">
          <input
            type="checkbox"
            className="size-3.5 accent-(--signal)"
            checked={filters.acknowledged}
            onChange={(e) => onFilterPatch({ acknowledged: e.target.checked })}
          />
          Acknowledged only
        </label>
      )}
      {offers("newDays") && (
        <label className="flex cursor-pointer items-center gap-2">
          <input
            type="checkbox"
            className="size-3.5 accent-(--signal)"
            checked={filters.newDays != null}
            onChange={(e) => onFilterPatch({ newDays: e.target.checked ? NEW_FLAKY_DAYS : null })}
          />
          New in the last {NEW_FLAKY_DAYS} days
        </label>
      )}
    </div>
  );
}
