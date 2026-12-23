// The descriptor contract, driven through the shared machinery with a table that
// names none of the production kinds. Everything here — the kinds, the registry,
// the payloads, the rendered marker, the decisions — is a fake: what is under test
// is that one `useRowHistoryLoad` call and one drawer slot come out of a
// declaration entry, and that a declared decision comes out of it as a handler,
// including for a third kind that `RowKind` does not mention.
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { latestWins, type History, type JobHistory, type LatestWins } from "./api";
import { createRowReloadRegistry, type RowReloadRegistry } from "./guardedLoad";
import { aJob, aTest } from "./test/fixtures";
import { DEFAULT_VIEW, type ViewState } from "./urlState";
import {
  ROW_DESCRIPTORS,
  useRowDecisions,
  useRowDrawerSlot,
  type DecisionName,
  type DrawerContext,
  type DrawerHandlers,
  type RowDecisions,
  type RowDecisionsOptions,
  type RowDecision,
  type RowDescriptor,
} from "./rowDescriptors";

/** The test table's kind keys — deliberately not `"tests"` or `"jobs"`. */
type FakeKind = "alpha" | "omega";

/** Lets a microtask-scheduled settle finish before the assertion. */
const settled = () => new Promise((resolve) => setTimeout(resolve, 0));

async function flush() {
  await act(settled);
}

/** A call whose answer the test hands over by hand. */
interface Deferred<T> {
  promise: Promise<T>;
  resolve: (value: T) => void;
  reject: (error: unknown) => void;
}

function deferred<T>(): Deferred<T> {
  let resolve: (value: T) => void = () => {};
  let reject: (error: unknown) => void = () => {};
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

/** The contexts the slot has handed an entry, oldest first — the last is current. */
const rendered: { kind: FakeKind; ctx: DrawerContext }[] = [];

/** One fake entry, recording what the slot asked it to load. */
interface FakeRow {
  descriptor: RowDescriptor<FakeKind>;
  /** Runs of the entry's loader, however they answered. */
  calls: () => number;
  /** Runs that reached the fetch — a null row id stays total and does not. */
  fetches: () => number;
  /** The row id the slot passed to each run. */
  ids: () => (number | null)[];
}

/**
 * A declaration entry for `kind`, whose row is `pick(view)` and whose loader
 * answers from `answers` in fetch order — the `viewData` loaders' contract,
 * including the null arm that keeps the loader total on its own.
 */
function fakeRow(
  kind: FakeKind,
  pick: (view: ViewState) => number | null,
  answers: string[] = [],
  decisions: RowDescriptor<FakeKind>["decisions"] = {},
): FakeRow {
  const ids: (number | null)[] = [];
  let fetched = 0;
  const run = (guard: LatestWins, request: number): Promise<string | null> => {
    const answer = answers[fetched] ?? `${kind}-settled`;
    fetched++;
    return Promise.resolve(answer).then((data) => (guard.current(request) ? data : null));
  };
  const descriptor: RowDescriptor<FakeKind> = {
    kind,
    enabled: (view) => pick(view) != null,
    rowId: pick,
    load: (rowId, guard, request) => {
      ids.push(rowId);
      // The same safety net the production entries keep: a row-less view answers
      // null rather than fetching.
      if (rowId == null) return Promise.resolve(null);
      return run(guard, request);
    },
    render: (ctx) => {
      rendered.push({ kind, ctx });
      return (
        <span data-testid={`drawer-${kind}`} data-id={ctx.id}>
          {String(ctx.data)}
        </span>
      );
    },
    // The display half asks for none, so a fake entry declares decisions only
    // when the test passes them — the decision contract has its own table below.
    decisions,
  };
  return {
    descriptor,
    calls: () => ids.length,
    fetches: () => fetched,
    ids: () => ids,
  };
}

/** The context the slot last handed any entry. */
const lastRender = () => rendered[rendered.length - 1];

/** A row-less entry: always displayed, never naming a row. */
function rowlessRow(kind: FakeKind): FakeRow {
  const row = fakeRow(kind, () => 1);
  return { ...row, descriptor: { ...row.descriptor, enabled: () => true, rowId: () => null } };
}

const handlers: DrawerHandlers = {
  close: () => {},
  openTest: () => {},
  openJobFromTest: () => {},
  openSiblingJob: () => {},
  openCiRun: () => {},
  toggleDecision: async () => {},
};

afterEach(() => {
  rendered.length = 0;
});

/** Props the harness forwards to the machinery unchanged. */
interface HarnessProps<K extends string> {
  table: readonly RowDescriptor<K>[];
  view: ViewState;
  pageNumber: number;
  refresh: () => Promise<void>;
  registry: RowReloadRegistry<K>;
  handlers: DrawerHandlers;
  canWrite?: boolean;
}

const noRefresh = async () => {};

/** Renders the slot's node and its data, so both can be asserted from the DOM. */
function Harness<K extends string>(props: HarnessProps<K>) {
  const { data, node } = useRowDrawerSlot<K>(props);
  return (
    <div>
      <span data-testid="data">{data == null ? "none" : String(data)}</span>
      {node}
    </div>
  );
}

const testsView = (test: number | null): ViewState => ({ ...DEFAULT_VIEW, view: "tests", test });
const jobsView = (job: number | null): ViewState => ({ ...DEFAULT_VIEW, view: "jobs", job });

/** A test table — its own kinds and its own registry; `RowKind` is never involved. */
const tableOf = (...rows: FakeRow[]) => rows.map((row) => row.descriptor);

describe("row descriptor slot", () => {
  it("loads the enabled entry's open row and renders that entry's drawer", async () => {
    const alpha = fakeRow("alpha", (view) => view.test, ["alpha-501"]);
    const omega = fakeRow("omega", (view) => view.job, ["omega-3"]);
    const table = tableOf(alpha, omega);
    const registry = createRowReloadRegistry<FakeKind>();

    render(
      <Harness
        table={table}
        view={testsView(501)}
        pageNumber={1}
        refresh={noRefresh}
        registry={registry}
        handlers={handlers}
        canWrite={true}
      />,
    );
    await flush();

    // One load, for the row the view displays; the other kind stays untouched.
    expect(alpha.calls()).toBe(1);
    expect(alpha.ids()).toEqual([501]);
    expect(omega.calls()).toBe(0);
    expect(screen.getByTestId("data").textContent).toBe("alpha-501");
    const drawer = screen.getByTestId("drawer-alpha");
    expect(drawer.textContent).toBe("alpha-501");
    expect(drawer.getAttribute("data-id")).toBe("501");
    // The one context: the open row, its data, and App's whole handler set —
    // which the entry picks apart for its own drawer's props.
    expect(lastRender()?.kind).toBe("alpha");
    expect(lastRender()?.ctx).toEqual({ id: 501, data: "alpha-501", handlers, canWrite: true });
    expect(screen.queryByTestId("drawer-omega")).toBeNull();
  });

  it("passes canWrite false when the caller omits it", async () => {
    const alpha = fakeRow("alpha", (view) => view.test, ["alpha-501"]);
    const table = tableOf(alpha);
    const registry = createRowReloadRegistry<FakeKind>();

    render(
      <Harness
        table={table}
        view={testsView(501)}
        pageNumber={1}
        refresh={noRefresh}
        registry={registry}
        handlers={handlers}
      />,
    );
    await flush();

    expect(lastRender()?.ctx.canWrite).toBe(false);
  });

  it("a table with no displayed row loads nothing, registers nothing and renders nothing", async () => {
    const alpha = fakeRow("alpha", (view) => view.test);
    const omega = fakeRow("omega", (view) => view.job);
    const table = tableOf(alpha, omega);
    const registry = createRowReloadRegistry<FakeKind>();

    const { container } = render(
      <Harness
        table={table}
        view={testsView(null)}
        pageNumber={1}
        refresh={noRefresh}
        registry={registry}
        handlers={handlers}
      />,
    );
    await flush();

    expect(alpha.calls()).toBe(0);
    expect(screen.getByTestId("data").textContent).toBe("none");
    expect(container.querySelectorAll("[data-id]")).toHaveLength(0);
    // Nothing rendered, so no entry was asked to render either.
    expect(rendered).toEqual([]);
    // A row nobody displays has nothing to reload.
    await act(async () => {
      await registry.reload("alpha", 501);
    });
    expect(alpha.calls()).toBe(0);
  });

  it("registers the row while it is displayed and gives the key up on close", async () => {
    const alpha = fakeRow("alpha", (view) => view.test);
    const table = tableOf(alpha);
    const registry = createRowReloadRegistry<FakeKind>();

    const { rerender } = render(
      <Harness
        table={table}
        view={testsView(502)}
        pageNumber={1}
        refresh={noRefresh}
        registry={registry}
        handlers={handlers}
      />,
    );
    await flush();
    expect(alpha.calls()).toBe(1);

    // Displayed: the reload reaches the open load.
    await act(async () => {
      await registry.reload("alpha", 502);
    });
    expect(alpha.calls()).toBe(2);

    // Closing hands the key back, so the row has nothing to reload again.
    rerender(
      <Harness
        table={table}
        view={testsView(null)}
        pageNumber={1}
        refresh={noRefresh}
        registry={registry}
        handlers={handlers}
      />,
    );
    await flush();
    await act(async () => {
      await registry.reload("alpha", 502);
    });
    expect(alpha.calls()).toBe(2);
    expect(screen.getByTestId("data").textContent).toBe("none");
    expect(screen.queryByTestId("drawer-alpha")).toBeNull();
  });

  it("a registry reload refetches the open row exactly once", async () => {
    const alpha = fakeRow("alpha", (view) => view.test, ["first", "second"]);
    const table = tableOf(alpha);
    const registry = createRowReloadRegistry<FakeKind>();

    render(
      <Harness
        table={table}
        view={testsView(503)}
        pageNumber={1}
        refresh={noRefresh}
        registry={registry}
        handlers={handlers}
      />,
    );
    await flush();
    // Mount's own load only: taking the key is not a run.
    expect(alpha.calls()).toBe(1);

    await act(async () => {
      await registry.reload("alpha", 503);
    });
    expect(alpha.calls()).toBe(2);
    expect(alpha.ids()).toEqual([503, 503]);
    expect(screen.getByTestId("data").textContent).toBe("second");
    expect(screen.getByTestId("drawer-alpha").textContent).toBe("second");
  });

  it("re-reads on a page change and on a new refresh identity, not on a plain re-render", async () => {
    const alpha = fakeRow("alpha", (view) => view.test);
    const table = tableOf(alpha);
    const registry = createRowReloadRegistry<FakeKind>();
    const props = (pageNumber: number, refresh: () => Promise<void>): HarnessProps<FakeKind> => ({
      table,
      view: testsView(504),
      pageNumber,
      refresh,
      registry,
      handlers,
    });

    const { rerender } = render(<Harness {...props(1, noRefresh)} />);
    await flush();
    expect(alpha.calls()).toBe(1);

    // The list's page number is a re-read trigger, unread by the entry.
    rerender(<Harness {...props(2, noRefresh)} />);
    await flush();
    expect(alpha.calls()).toBe(2);

    // So is a scope change, which reaches the slot as a new refresh identity.
    const scopeChange = async () => {};
    rerender(<Harness {...props(2, scopeChange)} />);
    await flush();
    expect(alpha.calls()).toBe(3);

    // A render that changes none of the triggers — a poll tick, a new view
    // object with the same fields — leaves the open drawer alone.
    rerender(
      <Harness
        table={table}
        view={testsView(504)}
        pageNumber={2}
        refresh={scopeChange}
        registry={registry}
        handlers={handlers}
      />,
    );
    await flush();
    expect(alpha.calls()).toBe(3);
    expect(alpha.ids()).toEqual([504, 504, 504]);
  });

  it("answers a null row id with null and fetches nothing", async () => {
    const rowless = rowlessRow("alpha");
    const registry = createRowReloadRegistry<FakeKind>();

    render(
      <Harness
        table={[rowless.descriptor]}
        view={testsView(505)}
        pageNumber={1}
        refresh={noRefresh}
        registry={registry}
        handlers={handlers}
      />,
    );
    await flush();

    // The loader ran and stayed total on its own: no fetch, no answer, no render.
    expect(rowless.calls()).toBe(1);
    expect(rowless.ids()).toEqual([null]);
    expect(rowless.fetches()).toBe(0);
    expect(screen.getByTestId("data").textContent).toBe("none");
    expect(screen.queryByTestId("drawer-alpha")).toBeNull();
    // And the row-less load never took a registration key.
    await act(async () => {
      await registry.reload("alpha", 505);
    });
    expect(rowless.calls()).toBe(1);
  });

  it("drives a third kind through the load, the registry and the slot", async () => {
    // `omega` is not a member of RowKind: this is the criterion's "adding a row
    // kind is one descriptor entry", told to the same machinery over its own
    // registry, with no App and no production union in sight.
    const omega = fakeRow("omega", (view) => view.job, ["omega-7", "omega-8"]);
    const alpha = fakeRow("alpha", (view) => view.test);
    const registry = createRowReloadRegistry<FakeKind>();

    const { rerender } = render(
      <Harness
        table={[alpha.descriptor, omega.descriptor]}
        view={jobsView(7)}
        pageNumber={1}
        refresh={noRefresh}
        registry={registry}
        handlers={handlers}
      />,
    );
    await flush();

    expect(omega.calls()).toBe(1);
    expect(omega.ids()).toEqual([7]);
    expect(alpha.calls()).toBe(0);
    const drawer = screen.getByTestId("drawer-omega");
    expect(drawer.textContent).toBe("omega-7");
    expect(drawer.getAttribute("data-id")).toBe("7");

    // Registered under its own kind key, so a decision on it refetches it.
    await act(async () => {
      await registry.reload("omega", 7);
    });
    expect(omega.calls()).toBe(2);
    expect(screen.getByTestId("drawer-omega").textContent).toBe("omega-8");

    // And closing it gives the key up like any other kind.
    rerender(
      <Harness
        table={[alpha.descriptor, omega.descriptor]}
        view={jobsView(null)}
        pageNumber={1}
        refresh={noRefresh}
        registry={registry}
        handlers={handlers}
      />,
    );
    await flush();
    await act(async () => {
      await registry.reload("omega", 7);
    });
    expect(omega.calls()).toBe(2);
    expect(screen.queryByTestId("drawer-omega")).toBeNull();

    // The other kind of the same table, through the same one hook call: the slot
    // is whichever entry the view displays, not one per kind. A per-kind hook
    // would fail here on the hook count, not just on the payload.
    rerender(
      <Harness
        table={[alpha.descriptor, omega.descriptor]}
        view={testsView(9)}
        pageNumber={1}
        refresh={noRefresh}
        registry={registry}
        handlers={handlers}
      />,
    );
    await flush();
    expect(alpha.calls()).toBe(1);
    expect(alpha.ids()).toEqual([9]);
    expect(omega.calls()).toBe(2);
    expect(screen.getByTestId("drawer-alpha").textContent).toBe("alpha-settled");
    expect(screen.queryByTestId("drawer-omega")).toBeNull();
  });
});

describe("the production row table", () => {
  // `App` still spells out its two loads until the migration task, so these are
  // the only assertions that reach the production entries. They pin what the
  // slot cannot check for itself: which view displays which kind, that a null
  // row id stays un-fetched, and that an entry hands its own drawer the payload
  // — the kind-agnostic context adapted to two different prop sets.
  const testsRow = ROW_DESCRIPTORS.find((entry) => entry.kind === "tests");
  const jobsRow = ROW_DESCRIPTORS.find((entry) => entry.kind === "jobs");

  const aTestHistory = (id: number): History => ({
    test: aTest({ id, repo: "x/y", name: `test-${id}` }),
    location: null,
    last_failing_sha: null,
    last_failing_branch: null,
    jobs: [{ job_id: 12, pipeline: ".github/workflows/ci.yml", name: "linked" }],
    executions: [
      {
        id: 1,
        status: "failed",
        duration: 1,
        message: "expected 3",
        details: "",
        created_at: "2026-09-25T00:00:00Z",
        commit_sha: "aaa111bbb222ccc333",
        branch: "main",
        ci_run_id: "77",
        attempt: 1,
        failure_category: "assertion",
      },
    ],
    score_history: [],
  });

  const aJobHistory = (id: number): JobHistory => ({
    job: aJob({ id, name: `job-${id}` }),
    unexplained_failures: 0,
    explained_failures: 0,
    executions: [
      {
        id: 1,
        status: "failed",
        outcome: "explained",
        commit_sha: "aaa111bbb222ccc333",
        branch: "main",
        ci_run_id: "77",
        ci_run_attempt: 0,
        ci_job_id: "j",
        url: "",
        runner_name: "runner",
        runner_labels: [],
        started_at: null,
        completed_at: null,
        created_at: "2026-09-25T00:00:00Z",
        explained_by: [
          { test_id: 55, project: "backend", classname: "c", name: "t", status: "failed" },
        ],
        explained_by_jobs: [
          { job_id: 44, pipeline: ".github/workflows/ci.yml", name: "sibling", url: "" },
        ],
      },
    ],
    runners: [],
    score_history: [],
  });

  it("is one entry per dashboard row kind, each gating on its own view and row", () => {
    expect(ROW_DESCRIPTORS.map((entry) => entry.kind)).toEqual(["tests", "jobs"]);
    expect(testsRow?.enabled(testsView(7))).toBe(true);
    expect(testsRow?.enabled(testsView(null))).toBe(false);
    expect(testsRow?.enabled(jobsView(3))).toBe(false);
    expect(testsRow?.rowId(testsView(7))).toBe(7);
    expect(jobsRow?.enabled(jobsView(3))).toBe(true);
    expect(jobsRow?.enabled(jobsView(null))).toBe(false);
    expect(jobsRow?.enabled(testsView(7))).toBe(false);
    expect(jobsRow?.rowId(jobsView(3))).toBe(3);
    // The ci-run view displays neither row kind, so it loads neither history.
    const ciRun: ViewState = { ...DEFAULT_VIEW, view: "ci-run", repo: "x/y", ci_run: "1" };
    expect(ROW_DESCRIPTORS.some((entry) => entry.enabled(ciRun))).toBe(false);
  });

  it("answers a null row id without fetching, for either kind", async () => {
    const fetches = vi.fn();
    vi.stubGlobal("fetch", fetches);
    const guard = latestWins();
    const request = guard.start();

    await expect(testsRow?.load(null, guard, request)).resolves.toBeNull();
    await expect(jobsRow?.load(null, guard, request)).resolves.toBeNull();
    expect(fetches).not.toHaveBeenCalled();
    vi.unstubAllGlobals();
  });

  it("hands each drawer its own payload, and nothing when the payload is the other kind's", () => {
    // The Tests entry with a Test history: the drawer reads it.
    render(
      <div>{testsRow?.render({ id: 7, data: aTestHistory(7), handlers, canWrite: true })}</div>,
    );
    expect(screen.getByText("test-7")).toBeInTheDocument();

    // A Job history under the same id is not this entry's payload — the slot's
    // data is untyped, because the table is heterogeneous — so the entry passes
    // null and the drawer shows its Loading arm rather than a wrong-payload read.
    cleanup();
    render(
      <div>{testsRow?.render({ id: 7, data: aJobHistory(7), handlers, canWrite: true })}</div>,
    );
    expect(screen.getByText("Loading…")).toBeInTheDocument();
    expect(screen.queryByText("job-7")).toBeNull();

    // The Jobs entry, the mirror image: its own payload reads, a Test's does not.
    cleanup();
    render(<div>{jobsRow?.render({ id: 3, data: aJobHistory(3), handlers, canWrite: true })}</div>);
    expect(screen.getByText("job-3")).toBeInTheDocument();
    cleanup();
    render(
      <div>{jobsRow?.render({ id: 3, data: aTestHistory(3), handlers, canWrite: true })}</div>,
    );
    expect(screen.getByText("Loading…")).toBeInTheDocument();
    expect(screen.queryByText("test-3")).toBeNull();

    // A payload for another row of the same kind is equally unreadable.
    cleanup();
    render(<div>{jobsRow?.render({ id: 3, data: aJobHistory(4), handlers, canWrite: true })}</div>);
    expect(screen.getByText("Loading…")).toBeInTheDocument();
  });

  it("adapts the one context onto the props each drawer takes", () => {
    const close = vi.fn();
    const toggleDecision = vi.fn().mockResolvedValue(undefined);
    const openJobFromTest = vi.fn();
    const openCiRun = vi.fn();
    const testHandlers: DrawerHandlers = {
      ...handlers,
      close,
      toggleDecision,
      openJobFromTest,
      openCiRun,
    };

    render(
      <div>
        {testsRow?.render({ id: 7, data: aTestHistory(7), handlers: testHandlers, canWrite: true })}
      </div>,
    );
    const test = aTestHistory(7).test;
    // Each entry names its own kind and decision: the control passes only its row.
    fireEvent.click(screen.getByRole("button", { name: "Quarantine" }));
    expect(toggleDecision).toHaveBeenCalledWith("tests", "quarantine", test);
    fireEvent.click(screen.getByRole("button", { name: "Acknowledge" }));
    expect(toggleDecision).toHaveBeenCalledWith("tests", "acknowledge", test);
    // The Test drawer's own navigation: its Job link is the cross-view one, and
    // its execution link opens the CI run.
    fireEvent.click(screen.getByTitle("Open this Job"));
    expect(openJobFromTest).toHaveBeenCalledWith(12);
    fireEvent.click(screen.getByTitle("Open this CI run"));
    expect(openCiRun).toHaveBeenCalledWith("x/y", "77", null);
    fireEvent.click(screen.getByRole("button", { name: "Close" }));
    expect(close).toHaveBeenCalled();

    cleanup();
    const openTest = vi.fn();
    const openSiblingJob = vi.fn();
    // The Jobs drawer's `onOpenJob` is the sibling-Job handler, not the Test
    // drawer's cross-view one: the two prop sets differ in name and in meaning,
    // which is what the per-entry adaptation is for.
    render(
      <div>
        {jobsRow?.render({
          id: 3,
          data: aJobHistory(3),
          handlers: { ...handlers, openTest, openSiblingJob, toggleDecision },
          canWrite: true,
        })}
      </div>,
    );
    fireEvent.click(screen.getByRole("button", { name: "Acknowledge" }));
    expect(toggleDecision).toHaveBeenCalledWith("jobs", "acknowledge", aJobHistory(3).job);
    fireEvent.click(screen.getByTitle("Open this Test"));
    expect(openTest).toHaveBeenCalledWith(55);
    fireEvent.click(screen.getByTitle("Open this Job"));
    expect(openSiblingJob).toHaveBeenCalledWith(44);
    fireEvent.click(screen.getByRole("button", { name: "Close" }));
    expect(close).toHaveBeenCalled();
  });

  // The decision half: what each entry declares, copied fact for fact from what
  // `App` spells at its three confirmed-decision declarations and its three
  // dialog renders. Nothing here runs the flow — that is the confirmed-decision
  // module's own suite — so these reach the declarations directly.
  interface Call {
    path: string;
    method?: string;
    body?: Record<string, unknown>;
  }

  /** Stubs the network and records every request a declared call makes, the way
   *  the api suite does: the wire the declarations spell is the point. */
  function stubFetch(): Call[] {
    const calls: Call[] = [];
    vi.stubGlobal("fetch", async (input: string | URL, init?: RequestInit) => {
      calls.push({
        path: String(input),
        method: init?.method,
        body: init?.body == null ? undefined : (JSON.parse(String(init.body)) as Call["body"]),
      });
      return { ok: true, status: 200, json: async () => ({}) } as Response;
    });
    return calls;
  }

  it("declares quarantine and acknowledge for Tests, and acknowledge only for Jobs", () => {
    expect(Object.keys(testsRow?.decisions ?? {}).sort()).toEqual(["acknowledge", "quarantine"]);
    expect(Object.keys(jobsRow?.decisions ?? {})).toEqual(["acknowledge"]);
    // The Tests-only asymmetry is a declaration now: the Jobs entry has no
    // quarantine key at all, so no call site can reach one.
    expect(jobsRow?.decisions.quarantine).toBeUndefined();
  });

  it("reads each row's own decided state", () => {
    const quarantined = aTest({ id: 7, quarantined: true });
    const clean = aTest({ id: 8, quarantined: false });
    expect(testsRow?.decisions.quarantine?.isDecided(quarantined)).toBe(true);
    expect(testsRow?.decisions.quarantine?.isDecided(clean)).toBe(false);

    const live = "2999-01-01T00:00:00Z";
    const expired = "2000-01-01T00:00:00Z";
    // Acknowledge reads the timestamp, not a stored flag — for either kind.
    for (const [entry, row] of [
      [testsRow, aTest({ id: 7 })],
      [jobsRow, aJob({ id: 3 })],
    ] as const) {
      expect(entry?.decisions.acknowledge?.isDecided({ ...row, acknowledged_until: live })).toBe(
        true,
      );
      expect(entry?.decisions.acknowledge?.isDecided({ ...row, acknowledged_until: expired })).toBe(
        false,
      );
      expect(entry?.decisions.acknowledge?.isDecided({ ...row, acknowledged_until: null })).toBe(
        false,
      );
    }
  });

  it("names the row each decision mutates", () => {
    expect(testsRow?.decisions.quarantine?.rowId(aTest({ id: 7 }))).toBe(7);
    expect(testsRow?.decisions.acknowledge?.rowId(aTest({ id: 7 }))).toBe(7);
    expect(jobsRow?.decisions.acknowledge?.rowId(aJob({ id: 3 }))).toBe(3);
  });

  it("keeps the quarantine wire on both declared paths", async () => {
    const calls = stubFetch();
    const quarantine = testsRow?.decisions.quarantine;
    // The direct path: an already-decided row clears as a plain toggle.
    await quarantine?.call(aTest({ id: 7 }), false, null);
    // The confirm path: the reason and the expiry the dialog collected.
    await quarantine?.call(aTest({ id: 7 }), true, {
      reason: "flaky on Windows",
      expiresInDays: 14,
    });
    expect(calls).toEqual([
      { path: "/api/tests/7/quarantine", method: "POST", body: { quarantined: false } },
      {
        path: "/api/tests/7/quarantine",
        method: "POST",
        body: { quarantined: true, reason: "flaky on Windows", expires_in_days: 14 },
      },
    ]);
    vi.unstubAllGlobals();
  });

  it("keeps the acknowledge wire for both kinds", async () => {
    const calls = stubFetch();
    // A Test's acknowledge names the tests endpoint; the confirm path carries the
    // reason and the duration, the direct path stays a plain toggle.
    await testsRow?.decisions.acknowledge?.call(aTest({ id: 5 }), true, {
      reason: "runner pool",
      days: 7,
    });
    await testsRow?.decisions.acknowledge?.call(aTest({ id: 5 }), false, null);
    await jobsRow?.decisions.acknowledge?.call(aJob({ id: 3 }), true, {
      reason: "runner pool",
      days: 7,
    });
    await jobsRow?.decisions.acknowledge?.call(aJob({ id: 3 }), false, null);
    expect(calls).toEqual([
      {
        path: "/api/tests/5/acknowledge",
        method: "POST",
        body: { acknowledged: true, reason: "runner pool", days: 7 },
      },
      { path: "/api/tests/5/acknowledge", method: "POST", body: { acknowledged: false } },
      {
        path: "/api/jobs/3/acknowledge",
        method: "POST",
        body: { acknowledged: true, reason: "runner pool", days: 7 },
      },
      { path: "/api/jobs/3/acknowledge", method: "POST", body: { acknowledged: false } },
    ]);
    vi.unstubAllGlobals();
  });

  it("opens QuarantineDialog on the row and collects its choice", () => {
    const close = vi.fn();
    const confirm = vi.fn();
    const test = aTest({ id: 7, repo: "x/y", project: "frontend", name: "renders" });
    render(<div>{testsRow?.decisions.quarantine?.dialog(test, { close, confirm })}</div>);

    const dialog = screen.getByRole("dialog", { name: /Quarantine renders/ });
    expect(screen.getByRole("heading", { name: "Quarantine test" })).toBeInTheDocument();
    // The dialog derives its own name and scope line from the Test it was handed.
    expect(dialog.textContent).toContain("renders");
    expect(dialog.textContent).toContain("x/y / frontend");

    fireEvent.click(screen.getByRole("radio", { name: "14 days" }));
    fireEvent.change(screen.getByRole("textbox", { name: /Reason/ }), {
      target: { value: "flaky on Windows" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Confirm" }));
    expect(confirm).toHaveBeenCalledWith({ reason: "flaky on Windows", expiresInDays: 14 });
    expect(close).not.toHaveBeenCalled();
    cleanup();
  });

  it("opens AcknowledgeDialog with the kind, name and scope line each entry spells", () => {
    const close = vi.fn();
    const confirm = vi.fn();
    const test = aTest({ id: 7, repo: "x/y", project: "frontend", name: "renders" });
    render(<div>{testsRow?.decisions.acknowledge?.dialog(test, { close, confirm })}</div>);
    let dialog = screen.getByRole("dialog", { name: /Acknowledge renders/ });
    expect(screen.getByRole("heading", { name: "Acknowledge test" })).toBeInTheDocument();
    // A Test's scope line is the project, joined with a slash.
    expect(dialog.textContent).toContain("x/y / frontend");
    fireEvent.change(screen.getByRole("textbox", { name: /Reason/ }), {
      target: { value: "known flake" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Confirm" }));
    expect(confirm).toHaveBeenCalledWith({ reason: "known flake", days: 7 });
    cleanup();

    // The Jobs entry: the job word, and the pipeline joined with a middot.
    const job = aJob({ id: 3, repo: "x/y", pipeline: ".github/workflows/ci.yml", name: "build" });
    render(<div>{jobsRow?.decisions.acknowledge?.dialog(job, { close, confirm })}</div>);
    dialog = screen.getByRole("dialog", { name: /Acknowledge build/ });
    expect(screen.getByRole("heading", { name: "Acknowledge job" })).toBeInTheDocument();
    expect(dialog.textContent).toContain("x/y · .github/workflows/ci.yml");
    fireEvent.click(screen.getByRole("radio", { name: "30 days" }));
    fireEvent.click(screen.getByRole("button", { name: "Confirm" }));
    expect(confirm).toHaveBeenLastCalledWith({ reason: null, days: 30 });
    expect(close).not.toHaveBeenCalled();
    cleanup();
  });
});

// The decision half of the machinery, driven by the same table shape with fake
// declarations. As in the flow's own suite, `decided` plays the role of
// `t.quarantined` or `isAcknowledged(...)` and the collected reason that of a
// QuarantineChoice: what is under test is the contract that turns a declaration
// into a handler, not either production kind.
describe("the declared-decision contract", () => {
  /** A fake row: `decided` plays the role of `t.quarantined` or `isAcknowledged(...)`. */
  interface FakeEntity {
    id: number;
    decided: boolean;
  }

  const entity = (id: number, decided: boolean): FakeEntity => ({ id, decided });

  /** One recorded run of a declared call: the row, the path, and the collected choice. */
  interface FakeRun {
    id: number;
    decided: boolean;
    choice: unknown;
  }

  /** One fake declaration, in the erased form the table stores. */
  interface FakeDecision {
    spec: RowDecision;
    /** Every run of the declared call, in order. */
    runs: () => FakeRun[];
    /** Every row whose declared dialog was built, in order. */
    dialogs: () => number[];
  }

  /**
   * A decision the fake table declares, recording what the machinery asked of it.
   * Its dialog is the marker of a dialog: it names the decision, carries the row,
   * and gives the controls the two buttons a real one hands them. `answer` is what
   * the call returns — a deferred lets a test hold the call open.
   */
  function fakeDecision(
    name: DecisionName,
    steps: string[],
    answer: (row: FakeEntity) => Promise<unknown> = () => Promise.resolve(),
  ): FakeDecision {
    const runs: FakeRun[] = [];
    const dialogs: number[] = [];
    const spec: RowDecision = {
      call: (row, decided, choice) => {
        runs.push({ id: (row as FakeEntity).id, decided, choice });
        steps.push(`call ${name}`);
        return answer(row as FakeEntity);
      },
      isDecided: (row) => (row as FakeEntity).decided,
      rowId: (row) => (row as FakeEntity).id,
      dialog: (row, { close, confirm }) => {
        const id = (row as FakeEntity).id;
        dialogs.push(id);
        return (
          <span data-testid={`dialog-${name}`} data-id={id}>
            <button onClick={() => confirm({ reason: `${name} reason` })}>confirm {name}</button>
            <button onClick={close}>close</button>
          </span>
        );
      },
    };
    return { spec, runs: () => runs, dialogs: () => dialogs };
  }

  /** The handle the view was last rendered with — what its row controls call. */
  let held: RowDecisions<FakeKind> | null = null;

  /** A view holding the machinery's one dialog slot, which is all `App` will render. */
  function DecisionView(props: RowDecisionsOptions<FakeKind>) {
    const decisions = useRowDecisions<FakeKind>(props);
    held = decisions;
    return <div data-testid="slot">{decisions.node}</div>;
  }

  const handle = (): RowDecisions<FakeKind> => {
    if (held == null) throw new Error("the decision view has not rendered yet");
    return held;
  };

  /**
   * Every dialog the slot shows, as its marker and its row: one entry is the
   * "at most one dialog is open" assertion, and an empty list is an empty slot.
   */
  const shownDialogs = () =>
    screen.queryAllByTestId(/^dialog-/).map((node) => ({
      testid: node.getAttribute("data-testid"),
      id: node.getAttribute("data-id"),
    }));

  /**
   * The view over `table`, wired the way `App` wires it: this suite's own registry,
   * a refresh that records, and one error surface the assertions read.
   */
  function drive(
    table: readonly RowDescriptor<FakeKind>[],
    steps: string[],
    refresh: () => Promise<void> = () => Promise.resolve(),
  ) {
    const registry = createRowReloadRegistry<FakeKind>();
    const errors: string[] = [];
    held = null;
    render(
      <DecisionView
        table={table}
        refresh={() => {
          steps.push("refresh");
          return refresh();
        }}
        registry={registry}
        onError={(message) => {
          errors.push(message);
        }}
      />,
    );
    return { registry, errors };
  }

  /**
   * The table of both fake kinds: `alpha` declares quarantine and acknowledge,
   * `omega` acknowledge only — the Tests-only asymmetry, in kinds of this suite's
   * own so the machinery's kind-agnostic half is what is exercised.
   */
  const decisionTable = (quarantine: RowDecision, acknowledge: RowDecision) =>
    tableOf(
      fakeRow("alpha", () => 1, [], { quarantine, acknowledge }),
      fakeRow("omega", () => 1, [], { acknowledge }),
    );

  afterEach(() => {
    held = null;
  });

  it("a decided row runs the declared call directly, with no choice and no dialog", async () => {
    const steps: string[] = [];
    const quarantine = fakeDecision("quarantine", steps);
    const acknowledge = fakeDecision("acknowledge", steps);
    drive(decisionTable(quarantine.spec, acknowledge.spec), steps);

    await act(async () => {
      await handle().toggle("alpha", "quarantine", entity(7, true));
    });

    // One click, straight to the declaration: `decided` false, nothing collected.
    expect(quarantine.runs()).toEqual([{ id: 7, decided: false, choice: null }]);
    expect(acknowledge.runs()).toEqual([]);
    // Nothing was asked of the dialog, and the slot stayed empty.
    expect(quarantine.dialogs()).toEqual([]);
    expect(shownDialogs()).toEqual([]);
    expect(handle().node).toBeNull();
    // The whole tail ran too: the list refresh, with no dialog in between.
    expect(steps).toEqual(["call quarantine", "refresh"]);
  });

  it("an undecided row is held pending, the declared dialog is the node, and nothing has run", async () => {
    const steps: string[] = [];
    const quarantine = fakeDecision("quarantine", steps);
    const acknowledge = fakeDecision("acknowledge", steps);
    drive(decisionTable(quarantine.spec, acknowledge.spec), steps);

    await act(async () => {
      await handle().toggle("alpha", "quarantine", entity(7, false));
    });

    // Held, not run: neither the call nor the refresh has started.
    expect(quarantine.runs()).toEqual([]);
    expect(steps).toEqual([]);
    // The node is the decision's own declared dialog, built for the pending row.
    expect(quarantine.dialogs()).toEqual([7]);
    expect(shownDialogs()).toEqual([{ testid: "dialog-quarantine", id: "7" }]);
  });

  it("one pending across decisions: a second row leaves exactly one node, for the decision named", async () => {
    const steps: string[] = [];
    const quarantine = fakeDecision("quarantine", steps);
    const acknowledge = fakeDecision("acknowledge", steps);
    drive(decisionTable(quarantine.spec, acknowledge.spec), steps);

    await act(async () => {
      await handle().toggle("alpha", "quarantine", entity(3, false));
    });
    expect(shownDialogs()).toEqual([{ testid: "dialog-quarantine", id: "3" }]);

    // The second decision belongs to another kind: the pending slot is one for the
    // whole table, not one per kind or per decision, so the first dialog is gone.
    await act(async () => {
      await handle().toggle("omega", "acknowledge", entity(9, false));
    });
    expect(shownDialogs()).toEqual([{ testid: "dialog-acknowledge", id: "9" }]);
    expect(quarantine.runs()).toEqual([]);
    expect(acknowledge.runs()).toEqual([]);
    expect(steps).toEqual([]);
  });

  it("cancel runs nothing and clears the node", async () => {
    const steps: string[] = [];
    const quarantine = fakeDecision("quarantine", steps);
    const acknowledge = fakeDecision("acknowledge", steps);
    drive(decisionTable(quarantine.spec, acknowledge.spec), steps);

    await act(async () => {
      await handle().toggle("alpha", "quarantine", entity(7, false));
    });
    fireEvent.click(screen.getByRole("button", { name: "close" }));

    expect(quarantine.runs()).toEqual([]);
    expect(acknowledge.runs()).toEqual([]);
    expect(steps).toEqual([]);
    expect(shownDialogs()).toEqual([]);
    expect(handle().node).toBeNull();
  });

  it("confirm clears the pending row before the declared call settles, with the collected choice", async () => {
    const steps: string[] = [];
    const answer = deferred<unknown>();
    const quarantine = fakeDecision("quarantine", steps, () => answer.promise);
    const acknowledge = fakeDecision("acknowledge", steps);
    drive(decisionTable(quarantine.spec, acknowledge.spec), steps);

    await act(async () => {
      await handle().toggle("alpha", "quarantine", entity(7, false));
    });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "confirm quarantine" }));
      await settled();
    });

    // The dialog is closed already, while the call is still unanswered ...
    expect(handle().node).toBeNull();
    expect(shownDialogs()).toEqual([]);
    // ... and the declared call holds what the dialog handed back.
    expect(quarantine.runs()).toEqual([
      { id: 7, decided: true, choice: { reason: "quarantine reason" } },
    ]);
    expect(steps).toEqual(["call quarantine"]);

    await act(async () => {
      answer.resolve(undefined);
      await settled();
    });
    expect(steps).toEqual(["call quarantine", "refresh"]);
  });

  it("a settled decision refreshes, then reloads the entry's kind at the declared row id", async () => {
    const steps: string[] = [];
    const refreshGate = deferred<void>();
    const quarantine = fakeDecision("quarantine", steps);
    const acknowledge = fakeDecision("acknowledge", steps);
    const { registry } = drive(
      decisionTable(quarantine.spec, acknowledge.spec),
      steps,
      () => refreshGate.promise,
    );
    // The open display of the row the decision mutates, registered the way
    // `useRowHistoryLoad` registers one, plus another row's that must stay silent.
    const unregister = registry.register("omega", 9, () => {
      steps.push("reload omega:9");
      return Promise.resolve();
    });
    const unregisterOther = registry.register("alpha", 9, () => {
      steps.push("reload alpha:9");
      return Promise.resolve();
    });

    await act(async () => {
      await handle().toggle("omega", "acknowledge", entity(9, false));
    });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "confirm acknowledge" }));
      await settled();
    });
    // The refresh is in flight: the reload of the display has not started.
    expect(steps).toEqual(["call acknowledge", "refresh"]);

    await act(async () => {
      refreshGate.resolve();
      await settled();
    });
    // The list first, then the display of the row the dialog had just cleared —
    // the declared id, under the entry's own kind key.
    expect(steps).toEqual(["call acknowledge", "refresh", "reload omega:9"]);
    expect(acknowledge.runs()).toEqual([
      { id: 9, decided: true, choice: { reason: "acknowledge reason" } },
    ]);
    unregister();
    unregisterOther();
  });

  it("each settled decision reloads the row it was about, whichever was opened last", async () => {
    const steps: string[] = [];
    const refreshGate = deferred<void>();
    // One gate per call, handed over by row id, so the second decision can be
    // opened while the first is still in flight. Both rows are already decided, so
    // neither opens a dialog and both tails run against the one shared refresh.
    const gates = new Map<number, Deferred<unknown>>();
    const quarantine = fakeDecision("quarantine", steps, (row) => {
      const gate = deferred<unknown>();
      gates.set(row.id, gate);
      return gate.promise;
    });
    const acknowledge = fakeDecision("acknowledge", steps);
    const { registry } = drive(
      decisionTable(quarantine.spec, acknowledge.spec),
      steps,
      () => refreshGate.promise,
    );
    const unregisterSeven = registry.register("alpha", 7, () => {
      steps.push("reload alpha:7");
      return Promise.resolve();
    });
    const unregisterEight = registry.register("alpha", 8, () => {
      steps.push("reload alpha:8");
      return Promise.resolve();
    });

    await act(async () => {
      void handle().toggle("alpha", "quarantine", entity(7, true));
      await settled();
    });
    await act(async () => {
      void handle().toggle("alpha", "quarantine", entity(8, true));
      await settled();
    });
    expect(steps).toEqual(["call quarantine", "call quarantine"]);

    await act(async () => {
      gates.get(7)?.resolve(undefined);
      gates.get(8)?.resolve(undefined);
      await settled();
    });
    expect(steps).toEqual(["call quarantine", "call quarantine", "refresh", "refresh"]);

    await act(async () => {
      refreshGate.resolve();
      await settled();
    });
    // Two rows, two tails, each naming its own: the reload is derived from the row
    // a run was about, not from whatever the table was last asked to decide.
    expect(steps).toEqual([
      "call quarantine",
      "call quarantine",
      "refresh",
      "refresh",
      "reload alpha:7",
      "reload alpha:8",
    ]);
    unregisterSeven();
    unregisterEight();
  });

  it("a decision the kind does not declare runs nothing, and a rejection maps onto the error callback and runs nothing further", async () => {
    const steps: string[] = [];
    const answer = deferred<unknown>();
    const quarantine = fakeDecision("quarantine", steps, () => answer.promise);
    const acknowledge = fakeDecision("acknowledge", steps);
    const { registry, errors } = drive(decisionTable(quarantine.spec, acknowledge.spec), steps);
    const unregister = registry.register("alpha", 7, () => {
      steps.push("reload alpha:7");
      return Promise.resolve();
    });

    // `omega` declares no quarantine: the kind-agnostic toggle has no declaration
    // to run, so nothing happens at all — no call, not even the other entry's, no
    // dialog, no error.
    await act(async () => {
      await handle().toggle("omega", "quarantine", entity(7, true));
    });
    expect(quarantine.runs()).toEqual([]);
    expect(steps).toEqual([]);
    expect(errors).toEqual([]);
    expect(shownDialogs()).toEqual([]);

    // The kind that does declare it: an already-decided row, so the call is in
    // flight on the direct path with the display open.
    await act(async () => {
      void handle().toggle("alpha", "quarantine", entity(7, true));
      await settled();
    });
    expect(quarantine.runs()).toEqual([{ id: 7, decided: false, choice: null }]);
    expect(steps).toEqual(["call quarantine"]);

    await act(async () => {
      answer.reject(new Error("quarantine 7 -> 500"));
      await settled();
    });
    // The message on the view's one error surface, and the tail ends there: no
    // refresh, no reload, nothing pending.
    expect(errors).toEqual(["quarantine 7 -> 500"]);
    expect(steps).toEqual(["call quarantine"]);
    expect(handle().node).toBeNull();
    unregister();
  });
});
