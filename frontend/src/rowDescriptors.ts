// One descriptor per row kind: what its history load is, and the drawer that
// renders it. `App` hands the table plus the open row to `useRowDrawerSlot` and
// renders the one node it gets back, so adding a row kind is one entry here — the
// same shape `LIST_FILTERS` gives the leaderboard filters (`urlState.ts`): a
// generic declaration table walked by shared machinery, with the per-kind
// adaptation kept inside the entry.
//
// The machinery is generic over the kind key with `RowKind` as the default, so
// the production union stays closed while a table of its own kinds — a test's
// third kind — flows through the same load, registry and slot. It lives beside
// `guardedLoad.ts` rather than inside a component because
// `react-hooks/rules-of-hooks` is an error here: a table cannot be mapped into
// hook calls, so exactly one load runs, for the one row the view displays.
import { createElement, useCallback, type ReactNode } from "react";
import type { History, Job, JobHistory, LatestWins, TestCase } from "./api";
import { JobDrawer } from "./components/JobDrawer";
import { TestDrawer } from "./components/TestDrawer";
import {
  useRowHistoryLoad,
  type GuardedLoader,
  type RowKind,
  type RowReloadRegistry,
} from "./guardedLoad";
import type { ViewState } from "./urlState";
import { loadJobHistory, loadTestHistory } from "./viewData";

/**
 * `App`'s handler set, handed to the open entry whole so an entry can pick the
 * ones its drawer takes. They are plain values — the hooks that produce them
 * (the confirmed decisions, `closeDrawer`, the cross-navigation callbacks) stay
 * declared in `App`, which is also why they cannot live in the entry.
 */
export interface DrawerHandlers {
  /** Close the open drawer. */
  close: () => void;
  /** Open a Test drawer — from a Job execution. */
  openTest: (testId: number) => void;
  /** Open a Job drawer — from a Test's linked Jobs. */
  openJobFromTest: (jobId: number) => void;
  /** Show a sibling Job in the already-open Job drawer. */
  openSiblingJob: (jobId: number) => void;
  /** Open the CI run view for one execution. */
  openCiRun: (repo: string, ciRun: string, attempt: number | null) => void;
  /** Quarantine / un-quarantine a Test. */
  toggleQuarantine: (test: TestCase) => void;
  /** Acknowledge / un-acknowledge a Test. */
  toggleTestAcknowledge: (test: TestCase) => void;
  /** Acknowledge / un-acknowledge a Job. */
  toggleJobAcknowledge: (job: Job) => void;
}

/** The one kind-agnostic value the slot hands an entry: what to render it from. */
export interface DrawerContext {
  /** The open row's id — the entry's own `rowId`, already known non-null. */
  id: number;
  /** The load's data, untyped because the table is heterogeneous. An entry
   *  narrows it with its drawer's id guard; see `isTestHistory`. */
  data: unknown;
  handlers: DrawerHandlers;
}

/** One row kind: its history load and the drawer that renders it. */
export interface RowDescriptor<K extends string> {
  /** The key this kind's rows are registered and reloaded under. */
  kind: K;
  /** Is a row of this kind the one the view displays? The whole gate — for the
   *  leaderboard kinds, their view with an open drawer, as `App` writes today. */
  enabled: (view: ViewState) => boolean;
  /** The row this entry displays, which the slot registers the load against.
   *  Null only for an entry whose `enabled` lets a row-less view through. */
  rowId: (view: ViewState) => number | null;
  /**
   * This kind's history load, in the `viewData` shape: guard and token in, `null`
   * once a newer request superseded it. Total on its own — a null row id answers
   * null rather than fetching, exactly as the drawer loaders in `App` do.
   */
  load: (rowId: number | null, guard: LatestWins, request: number) => Promise<unknown>;
  /** The drawer for this kind's open row, from the slot's context. */
  render: (ctx: DrawerContext) => ReactNode;
}

/** The slot's data narrowed to a Test history: this row's, or nothing to read. */
function isTestHistory(data: unknown, id: number): data is History {
  // The drawer's own id guard: a payload still held from the row the view just
  // left — the other kind's, or an older Test's — answers false, and the drawer
  // renders its Loading arm instead of reading a wrong payload.
  return (
    typeof data === "object" && data !== null && "test" in data && (data as History).test.id === id
  );
}

/** The slot's data narrowed to a Job history: this row's, or nothing to read. */
function isJobHistory(data: unknown, id: number): data is JobHistory {
  return (
    typeof data === "object" && data !== null && "job" in data && (data as JobHistory).job.id === id
  );
}

/** The row kinds the dashboard displays, in the order the slot walks them. */
export const ROW_DESCRIPTORS: RowDescriptor<RowKind>[] = [
  {
    kind: "tests",
    enabled: (view) => view.view === "tests" && view.test != null,
    rowId: (view) => view.test,
    load: (rowId, guard, request) =>
      rowId == null ? Promise.resolve(null) : loadTestHistory(rowId, guard, request),
    render: ({ id, data, handlers }) =>
      createElement(TestDrawer, {
        testId: id,
        history: isTestHistory(data, id) ? data : null,
        onClose: handlers.close,
        onToggleQuarantine: handlers.toggleQuarantine,
        onToggleAcknowledge: handlers.toggleTestAcknowledge,
        onOpenJob: handlers.openJobFromTest,
        onOpenCiRun: handlers.openCiRun,
      }),
  },
  {
    kind: "jobs",
    enabled: (view) => view.view === "jobs" && view.job != null,
    rowId: (view) => view.job,
    load: (rowId, guard, request) =>
      rowId == null ? Promise.resolve(null) : loadJobHistory(rowId, guard, request),
    render: ({ id, data, handlers }) =>
      createElement(JobDrawer, {
        jobId: id,
        history: isJobHistory(data, id) ? data : null,
        onClose: handlers.close,
        onOpenTest: handlers.openTest,
        onOpenJob: handlers.openSiblingJob,
        onOpenCiRun: handlers.openCiRun,
        onAcknowledge: handlers.toggleJobAcknowledge,
      }),
  },
];

/** What the slot hands the drawer: the open row, its data, and `App`'s handlers. */
export interface RowDrawerSlotOptions<K extends string> {
  /** The declaration table this kind's rows come from — `ROW_DESCRIPTORS` in the app.
   *  A module-level declaration: the load is keyed on the open entry's kind, so a
   *  table rebuilt per render does not re-read the open drawer. */
  table: readonly RowDescriptor<K>[];
  view: ViewState;
  /** The list's page number, a re-read trigger no entry reads. */
  pageNumber: number;
  /** The list's refresh, whose identity carries a scope or page change. */
  refresh: () => Promise<void>;
  registry: RowReloadRegistry<K>;
  /** Every error write, mirrored onto the surface shared with the list load. */
  onErrorChange?: (message: string | null) => void;
  handlers: DrawerHandlers;
}

/**
 * The single load and the single drawer slot for the row the view displays.
 *
 * It resolves the open row by walking the table, so nothing upstream names a
 * kind; at most one entry can be enabled, because `applyPatch` makes `test` and
 * `job` mutually exclusive (`urlState.ts`) and the ci-run view opens neither.
 * One `useRowHistoryLoad` call then carries that row — it loads, registers while
 * displayed, and drops an in-flight answer when the drawer closes — and `node` is
 * the open entry's render, or null.
 */
export function useRowDrawerSlot<K extends string = RowKind>(
  options: RowDrawerSlotOptions<K>,
): { data: unknown; node: ReactNode } {
  const { table, view, pageNumber, refresh, registry, onErrorChange, handlers } = options;
  // The declaration this view displays, and the row it displays. Both are
  // derived from the view on every render, exactly as the two option pairs this
  // replaces were spelled out per kind.
  const open = table.find((entry) => entry.enabled(view)) ?? null;
  const rowId = open == null ? null : open.rowId(view);

  const loader = useCallback<GuardedLoader<unknown>>(
    // The entry keeps its own null-row arm, so the load stays total on its own.
    async (guard, request) => (open == null ? null : open.load(rowId, guard, request)),
    // pageNumber and refresh are unread here on purpose: they are the re-fetch
    // triggers of the drawer loads this replaces, carried on the loader's
    // identity — a scope or page change hands back a new `refresh`, an
    // imperative refresh() call does not (see guardedLoad.ts). The table entry
    // is a module-level declaration, so its kind identifies it.
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [open?.kind, rowId, pageNumber, refresh],
  );

  const load = useRowHistoryLoad<unknown, K>(loader, {
    registry,
    // The early return of the effect these loads replace: only the displayed
    // kind loads, and the ci-run view displays neither row kind. A row-less view
    // reaches the entry's own null arm — see `RowDescriptor["load"]`.
    enabled: open != null,
    // The drawer displays one row, so it registers as that row's refresher: a
    // confirmed decision on it re-fetches this load too.
    row: open == null || rowId == null ? undefined : { kind: open.kind, id: rowId },
    onErrorChange,
  });

  return {
    data: load.data,
    node:
      open == null || rowId == null ? null : open.render({ id: rowId, data: load.data, handlers }),
  };
}
