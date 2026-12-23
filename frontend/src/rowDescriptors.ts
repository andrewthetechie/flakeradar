// One descriptor per row kind: what its history load is, the drawer that renders
// it, and the reversible human decisions it offers. `App` hands the table plus the
// open row to `useRowDrawerSlot` and renders the one drawer node it gets back, and
// hands the same table plus the list refresh, the registry and the error surface to
// `useRowDecisions`, which returns the declared decisions as handlers and the one
// dialog node — so adding a row kind is one entry here, the same shape
// `LIST_FILTERS` gives the leaderboard filters (`urlState.ts`): a generic
// declaration table walked by shared machinery, with the per-kind adaptation kept
// inside the entry.
//
// The machinery is generic over the kind key with `RowKind` as the default, so the
// production union stays closed while a table of its own kinds — a test's third
// kind — flows through the same load, registry, slot and decision flow. It lives
// beside `guardedLoad.ts` rather than inside a component because
// `react-hooks/rules-of-hooks` is an error here: a table cannot be mapped into hook
// calls, so exactly one load runs, for the one row the view displays, and one flow
// instance holds the one decision the view has open.
import { createElement, useCallback, type ReactNode } from "react";
import {
  setAcknowledge,
  setQuarantine,
  type History,
  type Job,
  type JobHistory,
  type LatestWins,
  type TestCase,
} from "./api";
import { useConfirmedDecision } from "./confirmedDecision";
import { AcknowledgeDialog, type AcknowledgeChoice } from "./components/AcknowledgeDialog";
import { JobDrawer } from "./components/JobDrawer";
import { QuarantineDialog, type QuarantineChoice } from "./components/QuarantineDialog";
import { isAcknowledged } from "./components/resultCells";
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
 * (`closeDrawer`, the cross-navigation callbacks, the decision machinery's one
 * toggle) stay declared in `App`, which is also why they cannot live in the entry.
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
  /**
   * The decision machinery's own toggle — `useRowDecisions`' `toggle`, whole.
   * Kind-agnostic by design: the entry names its own kind and decision in the
   * adaptation below, so the control passes only its row and no call site has to
   * know which decision or endpoint a kind declares.
   */
  toggleDecision: (kind: RowKind, decision: DecisionName, row: unknown) => Promise<void>;
}

/** The one kind-agnostic value the slot hands an entry: what to render it from. */
export interface DrawerContext {
  /** The open row's id — the entry's own `rowId`, already known non-null. */
  id: number;
  /** The load's data, untyped because the table is heterogeneous. An entry
   *  narrows it with its drawer's id guard; see `isTestHistory`. */
  data: unknown;
  handlers: DrawerHandlers;
  /** False for a read-only User: the drawer hides its decision buttons. */
  canWrite: boolean;
}

/** The reversible human decisions the dashboard knows, and their names. */
export type DecisionName = "quarantine" | "acknowledge";

/** What the declared dialog can do: dismiss, or settle with what it collected. */
export interface DecisionControls<TChoice> {
  close: () => void;
  confirm: (choice: TChoice) => void;
}

/**
 * One declared decision, in the table's erased form: the members take the row
 * the decision is about, whatever kind it is. `declared` is where a member is
 * written in its own row and choice types, so no entry body needs a cast —
 * heterogeneity is the table's existing convention (`DrawerContext.data`).
 */
export interface RowDecision {
  /** The api write: the plain toggle with no choice, the collected one with it. */
  call: (row: unknown, decided: boolean, choice: unknown) => Promise<unknown>;
  /** Has this row already had the decision? Decides the one-click path. */
  isDecided: (row: unknown) => boolean;
  /** The entity's row id; `kind` comes from this entry, never from the caller. */
  rowId: (row: unknown) => number;
  /** The dialog the decision opens, built from the pending row. */
  dialog: (row: unknown, controls: DecisionControls<unknown>) => ReactNode;
}

/** One row kind: its history load, the drawer that renders it, and its decisions. */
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
  /**
   * The reversible human decisions this kind offers, keyed by name. An absent
   * key means the kind has no such decision — Quarantine is declared only on the
   * Tests entry, which is where the Tests-only asymmetry now lives rather than in
   * which call sites happen to exist.
   */
  decisions: Partial<Record<DecisionName, RowDecision>>;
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

/**
 * One decision declaration, typed in its own row and choice types and erased
 * once for the table — the single place a decision casts, the way `isTestHistory`
 * is the single place a payload narrows.
 */
function declared<TEntity, TChoice>(spec: {
  call: (row: TEntity, decided: boolean, choice: TChoice | null) => Promise<unknown>;
  isDecided: (row: TEntity) => boolean;
  rowId: (row: TEntity) => number;
  dialog: (row: TEntity, controls: DecisionControls<TChoice>) => ReactNode;
}): RowDecision {
  return {
    call: (row, decided, choice) => spec.call(row as TEntity, decided, choice as TChoice | null),
    isDecided: (row) => spec.isDecided(row as TEntity),
    rowId: (row) => spec.rowId(row as TEntity),
    dialog: (row, controls) => spec.dialog(row as TEntity, controls as DecisionControls<TChoice>),
  };
}

/** The row kinds the dashboard displays, in the order the slot walks them. */
export const ROW_DESCRIPTORS: RowDescriptor<RowKind>[] = [
  {
    kind: "tests",
    enabled: (view) => view.view === "tests" && view.test != null,
    rowId: (view) => view.test,
    load: (rowId, guard, request) =>
      rowId == null ? Promise.resolve(null) : loadTestHistory(rowId, guard, request),
    render: ({ id, data, handlers, canWrite }) =>
      createElement(TestDrawer, {
        testId: id,
        history: isTestHistory(data, id) ? data : null,
        onClose: handlers.close,
        onToggleQuarantine: (t) => void handlers.toggleDecision("tests", "quarantine", t),
        onToggleAcknowledge: (t) => void handlers.toggleDecision("tests", "acknowledge", t),
        onOpenJob: handlers.openJobFromTest,
        onOpenCiRun: handlers.openCiRun,
        canWrite,
      }),
    decisions: {
      // The facts App spells today at its three confirmed-decision declarations
      // and their three dialog renders: the write, the predicate that picks the
      // one-click path, the row the reload tail names, and the dialog.
      quarantine: declared<TestCase, QuarantineChoice>({
        call: (t, decided, choice) =>
          choice == null
            ? setQuarantine(t.id, decided)
            : setQuarantine(t.id, decided, {
                reason: choice.reason,
                expiresInDays: choice.expiresInDays,
              }),
        isDecided: (t) => t.quarantined,
        rowId: (t) => t.id,
        // The dialog reads the Test itself: it derives its own heading and scope.
        dialog: (t, { close, confirm }) =>
          createElement(QuarantineDialog, { test: t, onClose: close, onConfirm: confirm }),
      }),
      acknowledge: declared<TestCase, AcknowledgeChoice>({
        call: (t, decided, choice) =>
          choice == null
            ? setAcknowledge("tests", t.id, decided)
            : setAcknowledge("tests", t.id, decided, {
                reason: choice.reason,
                days: choice.days,
              }),
        isDecided: (t) => isAcknowledged(t.acknowledged_until),
        rowId: (t) => t.id,
        // `AcknowledgeDialog` takes plain strings, so the entry derives the
        // heading's kind word, the name and the scope line it shows.
        dialog: (t, { close, confirm }) =>
          createElement(AcknowledgeDialog, {
            kind: "test",
            name: t.name,
            scope: `${t.repo} / ${t.project}`,
            onClose: close,
            onConfirm: confirm,
          }),
      }),
    },
  },
  {
    kind: "jobs",
    enabled: (view) => view.view === "jobs" && view.job != null,
    rowId: (view) => view.job,
    load: (rowId, guard, request) =>
      rowId == null ? Promise.resolve(null) : loadJobHistory(rowId, guard, request),
    render: ({ id, data, handlers, canWrite }) =>
      createElement(JobDrawer, {
        jobId: id,
        history: isJobHistory(data, id) ? data : null,
        onClose: handlers.close,
        onOpenTest: handlers.openTest,
        onOpenJob: handlers.openSiblingJob,
        onOpenCiRun: handlers.openCiRun,
        onAcknowledge: (j) => void handlers.toggleDecision("jobs", "acknowledge", j),
        canWrite,
      }),
    decisions: {
      // Acknowledge only: a Job has no Quarantine — the Tests entry above has it,
      // and this one has no such key.
      acknowledge: declared<Job, AcknowledgeChoice>({
        call: (j, decided, choice) =>
          choice == null
            ? setAcknowledge("jobs", j.id, decided)
            : setAcknowledge("jobs", j.id, decided, {
                reason: choice.reason,
                days: choice.days,
              }),
        isDecided: (j) => isAcknowledged(j.acknowledged_until),
        rowId: (j) => j.id,
        // The Job scope line is the pipeline, joined with a middot — the other
        // spelling App writes today.
        dialog: (j, { close, confirm }) =>
          createElement(AcknowledgeDialog, {
            kind: "job",
            name: j.name,
            scope: `${j.repo} · ${j.pipeline}`,
            onClose: close,
            onConfirm: confirm,
          }),
      }),
    },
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
  /** False for a read-only User: the drawers hide quarantine, acknowledge and
   *  issue controls. The default is false. */
  canWrite?: boolean;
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
  const {
    table,
    view,
    pageNumber,
    refresh,
    registry,
    onErrorChange,
    handlers,
    canWrite = false,
  } = options;
  // The declaration this view displays, and the row it displays. Both are
  // derived from the view on every render, exactly as the two option pairs this
  // replaces were spelled out per kind.
  const open = table.find((entry) => entry.enabled(view)) ?? null;
  const rowId = open == null ? null : open.rowId(view);

  const loader = useCallback<GuardedLoader<unknown>>(
    // The hook calls the loader only while an entry is enabled, so open is
    // non-null here; the entry's own load keeps its null-row arm.
    (guard, request) => open!.load(rowId, guard, request),
    // pageNumber and refresh are unread here on purpose: they are the re-fetch
    // triggers of the drawer loads this replaces, carried on the loader's
    // identity — a scope or page change hands back a new `refresh`, an
    // imperative refresh() call does not (see guardedLoad.ts). The table entry
    // is a module-level declaration, so its kind identifies it.
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [open, rowId, pageNumber, refresh],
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
      open == null || rowId == null
        ? null
        : open.render({ id: rowId, data: load.data, handlers, canWrite }),
  };
}

/** What `useRowDecisions` hands the view: the toggles, and the one dialog slot. */
export interface RowDecisions<K extends string = RowKind> {
  /**
   * Act on one declared decision of one declared kind: an already-decided row
   * runs the declared call directly, anything else is held pending. A decision
   * the kind does not declare — Quarantine for a Job — runs nothing.
   */
  toggle: (kind: K, decision: DecisionName, row: unknown) => Promise<void>;
  /** The pending decision's declared dialog — the one slot the view renders, or null. */
  node: ReactNode;
}

/** The wiring every decision shares, which the view holds rather than the table. */
export interface RowDecisionsOptions<K extends string = RowKind> {
  /** The declaration table the toggles read; a module-level declaration, as the slot's is. */
  table: readonly RowDescriptor<K>[];
  /** The list's refresh, awaited after every successful call. */
  refresh: () => Promise<void>;
  /** The registry the open displays register into, keyed by this table's kinds. */
  registry: RowReloadRegistry<K>;
  /** The view's one error surface; `App` passes `setError`. */
  onError: (message: string) => void;
}

/** The pending decision: the row, and the declaration that was resolved for it. */
interface Pending<K extends string> {
  /** The entry's kind key, which the reload tail needs beside the declared row id. */
  kind: K;
  /** Which of the entry's decisions this is — the node renders this one's dialog. */
  decision: DecisionName;
  /** The row the decision is about, in the table's erased form. */
  entity: unknown;
  /** The declaration, resolved from the table at toggle time for the two arms to call. */
  spec: RowDecision;
}

/**
 * The table's declared decisions, turned into handlers: one toggle per kind and
 * decision, one pending decision shared across kinds — so at most one dialog is
 * open — and that decision's declared dialog as the single node the view renders.
 *
 * It is one flow instance, from `confirmedDecision.ts`, whose options dispatch to
 * the decision the flow itself is holding: the way the flow already reads its
 * options at settle time, one option set serves every entry. The flow rules — the
 * one-click path, the dialog clearing before the call settles, the refresh then
 * reload tail, the error mapping — stay pinned by that module's own suite, and
 * nothing here repeats them. What this hook owns is the lookup: which entry, which
 * decision, and so which declaration each option arm should call.
 *
 * The pending value carries the declaration, resolved when the decision was opened
 * rather than at settle time, so a table that moved underneath a held dialog cannot
 * change what that dialog does.
 */
export function useRowDecisions<K extends string = RowKind>(
  options: RowDecisionsOptions<K>,
): RowDecisions<K> {
  const { table, refresh, registry, onError } = options;

  const flow = useConfirmedDecision<Pending<K>, unknown>({
    call: (req, decided, choice) => req.spec.call(req.entity, decided, choice),
    isDecided: (req) => req.spec.isDecided(req.entity),
    refresh,
    // The flow's own tail: the list refresh, then the display registered for the
    // row this run is about. It is derived from the entity the flow is running, as
    // `App`'s three declarations do, so two decisions settled one after another each
    // reload their own row. Both casts say the same thing about the one seam this hook
    // exists to bridge — a table of any kinds against the `RowKind` pair the flow and
    // the registry share — where at runtime the key is always this table's own.
    row: (req) => ({ kind: req.kind as RowKind, id: req.spec.rowId(req.entity) }),
    registry: registry as unknown as RowReloadRegistry,
    onError,
  });

  // The flow's handlers are stable callbacks, so they can be dependencies of the one
  // this hook hands out; its `pending` is state, read where it renders.
  const { toggle: toggleFlow, cancel, confirm, pending } = flow;

  const toggle = useCallback(
    async (kind: K, decision: DecisionName, entity: unknown): Promise<void> => {
      const spec = table.find((entry) => entry.kind === kind)?.decisions[decision];
      // No such key means this kind declares no such decision, which is what
      // Quarantine-only-for-Tests now is: the handler exists for every kind, and
      // runs nothing for this one.
      if (spec == null) return;
      await toggleFlow({ kind, decision, entity, spec });
    },
    [toggleFlow, table],
  );

  return {
    toggle,
    // The pending decision's declared dialog: one node, because exactly one
    // decision is pending, whichever kind or decision it is.
    node:
      pending == null
        ? null
        : pending.spec.dialog(pending.entity, {
            close: cancel,
            confirm: (choice) => {
              void confirm(choice);
            },
          }),
  };
}
