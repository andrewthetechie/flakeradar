// The data contract of each dashboard view, tested without a component: the
// seam is the global fetch stub, exactly as in api.test.ts, so the exact URL set
// one view loads — and the bundle it answers with — is checkable here directly.
import { afterEach, describe, expect, it, vi } from "vitest";
import { ApiError, latestWins } from "./api";
import { DEFAULT_VIEW, LIST_FILTERS } from "./urlState";
import {
  loadCiRunBundle,
  loadJobHistory,
  loadJobsBundle,
  loadTestHistory,
  loadTestsBundle,
  loadViewBundle,
  type LoadFilters,
} from "./viewData";

/** The filters a load reads. Everything else comes from the view defaults. */
const filters = (over: Partial<LoadFilters> = {}): LoadFilters => ({
  ...DEFAULT_VIEW,
  repo: "a/b",
  project: "backend",
  page: 2,
  ci_run: "99",
  attempt: 2,
  ...over,
});

const QUEUE = "/api/reports/summary";

const reposFixture = [{ name: "a/b", projects: [{ name: "backend", root: "." }] }];
const summaryFixture = { total_tests: 3, flaky_tests: 1 };
const testPageFixture = { items: [{ id: 7, name: "test_a" }], total: 1, page: 2, page_size: 50 };
const jobSummaryFixture = { total_jobs: 2, flaky_jobs: 1 };
const jobPageFixture = { items: [{ id: 9, name: "job_a" }], total: 1, page: 2, page_size: 50 };
const queueFixture = { pending: 2, failed: 1 };
const historyFixture = { test: { id: 7, name: "test_a" }, executions: [] };
const jobHistoryFixture = { job: { id: 9, name: "job_a" }, executions: [] };
const ciRunFailuresFixture = {
  repo: "a/b",
  ci_run_id: "99",
  ci_run_attempt: 2,
  flake_threshold: 0.5,
  reports: { pending: 1, processed: 3, failed: 2 },
  total_failures: 1,
  truncated: false,
  failures: [{ test_id: 7, name: "test_a", status: "failed" }],
  failed_jobs: [{ job_id: 9, name: "job_a", outcome: "unexplained" }],
};

/** The canned body of each endpoint, keyed by path with the query stripped. */
const BODIES: Record<string, unknown> = {
  "/api/repos": reposFixture,
  "/api/summary": summaryFixture,
  "/api/tests": testPageFixture,
  "/api/jobs/summary": jobSummaryFixture,
  "/api/jobs": jobPageFixture,
  [QUEUE]: queueFixture,
  "/api/tests/7/history": historyFixture,
  "/api/jobs/9/history": jobHistoryFixture,
  "/api/ci-runs/99/failures": ciRunFailuresFixture,
};

/**
 * Stubs the network, recording every requested URL and answering each path with
 * its canned body. The paths in `failPaths` answer with a failed (503) response;
 * those in `notFoundPaths` answer with a 404.
 */
function stubFetch(
  failPaths: readonly string[] = [],
  notFoundPaths: readonly string[] = [],
): string[] {
  const urls: string[] = [];
  vi.stubGlobal("fetch", async (input: string | URL) => {
    const url = String(input);
    urls.push(url);
    const path = url.split("?")[0];
    if (notFoundPaths.includes(path)) {
      return { ok: false, status: 404, json: async () => ({}) } as unknown as Response;
    }
    if (failPaths.includes(path)) {
      return { ok: false, status: 503, json: async () => ({}) } as unknown as Response;
    }
    return { ok: true, status: 200, json: async () => BODIES[path] ?? {} } as unknown as Response;
  });
  return urls;
}

/** The queue request is one per load, however many fetchers the view has. */
function queueRequests(urls: readonly string[]): string[] {
  return urls.filter((url) => url === QUEUE);
}

/** A loader answers `null` only when superseded; these tests want the bundle. */
async function unwrap<T>(promise: Promise<T | null>): Promise<T> {
  const value = await promise;
  if (value == null) throw new Error("expected a bundle, the loader answered null");
  return value;
}

afterEach(() => vi.unstubAllGlobals());

describe("loadTestsBundle", () => {
  it("issues exactly the Tests endpoints and returns the Tests bundle", async () => {
    const urls = stubFetch();
    const guard = latestWins();
    const bundle = await unwrap(loadTestsBundle(filters(), guard, guard.start()));

    expect([...urls].sort()).toEqual(
      [
        "/api/repos",
        "/api/summary?repo=a%2Fb&project=backend",
        "/api/tests?repo=a%2Fb&project=backend&page=2&page_size=50&sort=score",
        QUEUE,
      ].sort(),
    );
    expect(queueRequests(urls)).toHaveLength(1);
    expect(bundle).toEqual({
      kind: "tests",
      repos: reposFixture,
      summary: summaryFixture,
      page: testPageFixture,
      queue: queueFixture,
    });
  });

  it("carries acknowledged=true onto the Tests URL", async () => {
    const urls = stubFetch();
    const guard = latestWins();
    await unwrap(loadTestsBundle(filters({ acknowledged: true }), guard, guard.start()));

    const url = urls.find((candidate) => candidate.startsWith("/api/tests?"));
    expect(url).toBe(
      "/api/tests?repo=a%2Fb&project=backend&page=2&page_size=50&sort=score&acknowledged=true",
    );
  });
});

describe("loadJobsBundle", () => {
  it("issues exactly the Jobs endpoints and returns the Jobs bundle", async () => {
    const urls = stubFetch();
    const guard = latestWins();
    const bundle = await unwrap(loadJobsBundle(filters({ view: "jobs" }), guard, guard.start()));

    expect([...urls].sort()).toEqual(
      [
        "/api/repos",
        "/api/jobs/summary?repo=a%2Fb",
        "/api/jobs?repo=a%2Fb&page=2&page_size=50&sort=score",
        QUEUE,
      ].sort(),
    );
    expect(queueRequests(urls)).toHaveLength(1);
    expect(bundle).toEqual({
      kind: "jobs",
      repos: reposFixture,
      jobSummary: jobSummaryFixture,
      jobPage: jobPageFixture,
      queue: queueFixture,
    });
  });

  it("carries acknowledged=true onto the Jobs URL", async () => {
    const urls = stubFetch();
    const guard = latestWins();
    await unwrap(
      loadJobsBundle(filters({ view: "jobs", acknowledged: true }), guard, guard.start()),
    );

    const url = urls.find((candidate) => candidate.startsWith("/api/jobs?"));
    expect(url).toBe("/api/jobs?repo=a%2Fb&page=2&page_size=50&sort=score&acknowledged=true");
  });
});

/**
 * The loaders take their filter list from the declaration, so per-view reach is a
 * property of the table: a filter mapped onto one endpoint reaches that endpoint's
 * URL and never the other's. Stated once over `LIST_FILTERS`, as urlState.test.ts
 * does for parse, serialize and the page reset.
 */
describe("per-view filter reach", () => {
  // A non-default sample per wire-mapped filter, in the ViewState fields a load
  // reads. `issue: "none"` rather than "linked" so the has_issue transform has to
  // have run: has_issue=false is a value no other filter produces.
  const SAMPLES: Partial<LoadFilters> = {
    q: "login",
    sort: "last_seen",
    showStable: true,
    cause: "timing",
    quarantined: true,
    broken: true,
    acknowledged: true,
    issue: "none",
    pipeline: "ci.yml",
    newDays: 7,
  };

  // The whole filter part of each endpoint's query for that sample — `name=value`
  // pairs, order-free — hand-written from the backend contract (`reads.rs`:
  // TestsQuery vs JobsQuery) rather than read back off the table, so a descriptor
  // whose `views` and `wire` disagree with the endpoints the loaders hit fails
  // here instead of agreeing with itself. `sort` is the one filter both endpoints
  // always take, so it is present even in the cases about another filter; every
  // other filter at its default sends nothing.
  const WIRE: Record<string, { tests: string[]; jobs: string[] }> = {
    q: { tests: ["q=login", "sort=score"], jobs: ["q=login", "sort=score"] },
    sort: { tests: ["sort=last_seen"], jobs: ["sort=last_seen"] },
    stable: {
      tests: ["include_stable=true", "sort=score"],
      jobs: ["include_stable=true", "sort=score"],
    },
    cause: { tests: ["category=timing", "sort=score"], jobs: ["sort=score"] },
    quarantined: { tests: ["quarantined=true", "sort=score"], jobs: ["sort=score"] },
    broken: { tests: ["broken=true", "sort=score"], jobs: ["sort=score"] },
    acknowledged: {
      tests: ["acknowledged=true", "sort=score"],
      jobs: ["acknowledged=true", "sort=score"],
    },
    issue: { tests: ["has_issue=false", "sort=score"], jobs: ["has_issue=false", "sort=score"] },
    pipeline: { tests: ["sort=score"], jobs: ["pipeline=ci.yml", "sort=score"] },
    new: {
      tests: ["new_within_days=7", "sort=score"],
      jobs: ["new_within_days=7", "sort=score"],
    },
  };

  // The entries the loaders derive a query from. repo and project are the
  // exception — scope params, with no wire mapping and no case here; the exact
  // URLs pinned above already prove project reaches /api/tests and not /api/jobs.
  const mapped = LIST_FILTERS.filter((d) => d.wire);

  it("maps exactly the filters this test enumerates", () => {
    expect(mapped.map((d) => d.param).sort()).toEqual(Object.keys(WIRE).sort());
  });

  /** The filter part of one endpoint's query: everything but the hand-written
   *  scope and paging params, as sorted `name=value` pairs. */
  const filterParams = (urls: readonly string[], path: string): string[] => {
    const url = urls.find((candidate) => candidate.startsWith(`${path}?`));
    if (url == null) throw new Error(`no request to ${path}`);
    const params = new URLSearchParams(url.slice(path.length + 1));
    return [...params]
      .filter(([name]) => !["repo", "project", "page", "page_size"].includes(name))
      .map(([name, value]) => `${name}=${value}`)
      .sort();
  };

  it.each(mapped)("$param reaches the endpoints that offer it", async (d) => {
    const urls = stubFetch();
    const guard = latestWins();
    const over = { [d.field]: SAMPLES[d.field as keyof LoadFilters] } as Partial<LoadFilters>;

    await unwrap(loadTestsBundle(filters(over), guard, guard.start()));
    await unwrap(loadJobsBundle(filters({ ...over, view: "jobs" }), guard, guard.start()));

    expect(filterParams(urls, "/api/tests")).toEqual(WIRE[d.param].tests);
    expect(filterParams(urls, "/api/jobs")).toEqual(WIRE[d.param].jobs);
  });
});

describe("loadCiRunBundle", () => {
  const FAILURES = "/api/ci-runs/99/failures?repo=a%2Fb&ci_run_attempt=2";

  it("answers the whole bundle in one load", async () => {
    const urls = stubFetch();
    const guard = latestWins();
    const bundle = await unwrap(loadCiRunBundle(filters({ view: "ci-run" }), guard, guard.start()));

    expect([...urls].sort()).toEqual(["/api/repos", QUEUE, FAILURES].sort());
    expect(queueRequests(urls)).toHaveLength(1);
    expect(bundle).toEqual({
      kind: "ci-run",
      repos: reposFixture,
      queue: queueFixture,
      run: { state: "data", failures: ciRunFailuresFixture },
    });
  });

  // e1: an absent or empty `ci_run=` (urlState.ts parses both to null) still
  // loads the header data and never names a run to the endpoint.
  it("answers no-run, and requests no failures, when ci_run is null", async () => {
    const urls = stubFetch();
    const guard = latestWins();
    const bundle = await unwrap(
      loadCiRunBundle(filters({ view: "ci-run", ci_run: null }), guard, guard.start()),
    );

    expect(bundle).toEqual({
      kind: "ci-run",
      repos: reposFixture,
      queue: queueFixture,
      run: { state: "no-run" },
    });
    expect(urls.some((url) => url.startsWith("/api/ci-runs/"))).toBe(false);
  });

  // e2: without a Repo the endpoint could not be named either.
  it("answers no-run, and requests no failures, when repo is null", async () => {
    const urls = stubFetch();
    const guard = latestWins();
    const bundle = await unwrap(
      loadCiRunBundle(filters({ view: "ci-run", repo: null }), guard, guard.start()),
    );

    expect(bundle).toEqual({
      kind: "ci-run",
      repos: reposFixture,
      queue: queueFixture,
      run: { state: "no-run" },
    });
    expect(urls.some((url) => url.startsWith("/api/ci-runs/"))).toBe(false);
  });

  it("omits the attempt param for a null attempt", async () => {
    const urls = stubFetch();
    const guard = latestWins();
    const bundle = await unwrap(
      loadCiRunBundle(filters({ view: "ci-run", attempt: null }), guard, guard.start()),
    );

    expect(urls.some((url) => url.startsWith("/api/ci-runs/99/failures?repo=a%2Fb"))).toBe(true);
    expect(urls.some((url) => url.includes("ci_run_attempt"))).toBe(false);
    expect(bundle.run.state).toBe("data");
  });

  // e3: the 404 is the one error this module answers: repos and queue still arrive.
  it("answers the missing arm on a 404", async () => {
    stubFetch([], ["/api/ci-runs/99/failures"]);
    const guard = latestWins();
    const bundle = await unwrap(loadCiRunBundle(filters({ view: "ci-run" }), guard, guard.start()));

    expect(bundle).toEqual({
      kind: "ci-run",
      repos: reposFixture,
      queue: queueFixture,
      run: { state: "missing" },
    });
  });

  // e4: a non-404 propagates uncaught, per the module header.
  it("propagates a 503 uncaught, so the caller's single catch maps it", async () => {
    stubFetch(["/api/ci-runs/99/failures"]);
    const guard = latestWins();

    await expect(
      loadCiRunBundle(filters({ view: "ci-run" }), guard, guard.start()),
    ).rejects.toBeInstanceOf(ApiError);
  });
});

describe("loadViewBundle", () => {
  it("dispatches on the view, and the bundle narrows on kind", async () => {
    const urls = stubFetch();
    const guard = latestWins();

    const tests = await unwrap(loadViewBundle(filters(), guard, guard.start()));
    expect(tests.kind).toBe("tests");
    if (tests.kind === "tests") expect(tests.page).toEqual(testPageFixture);

    const jobs = await unwrap(loadViewBundle(filters({ view: "jobs" }), guard, guard.start()));
    expect(jobs.kind).toBe("jobs");
    if (jobs.kind === "jobs") expect(jobs.jobPage).toEqual(jobPageFixture);

    urls.length = 0;
    const ciRun = await unwrap(loadViewBundle(filters({ view: "ci-run" }), guard, guard.start()));
    expect(ciRun.kind).toBe("ci-run");
    if (ciRun.kind === "ci-run") {
      expect(ciRun.run).toEqual({ state: "data", failures: ciRunFailuresFixture });
    }
    // Dispatching means asking only what that view renders: no leaderboard query.
    expect([...urls].sort()).toEqual(
      ["/api/repos", QUEUE, "/api/ci-runs/99/failures?repo=a%2Fb&ci_run_attempt=2"].sort(),
    );
  });
});

describe("a superseded answer", () => {
  it("writes nothing: every loader resolves null", async () => {
    stubFetch();
    const guard = latestWins();

    const stale = guard.start();
    guard.start(); // a newer request begins before any of these answers
    await expect(loadTestsBundle(filters(), guard, stale)).resolves.toBeNull();
    await expect(loadJobsBundle(filters({ view: "jobs" }), guard, stale)).resolves.toBeNull();
    // e6: with a run selected the ci-run loader resolves null, not a bundle arm.
    await expect(
      loadCiRunBundle(filters({ view: "ci-run", ci_run: "99" }), guard, stale),
    ).resolves.toBeNull();
    // The `no-run` branch answers repos and queue of its own, so it carries its
    // own supersede guard: neither arm of the no-run case may write state either.
    await expect(
      loadCiRunBundle(filters({ view: "ci-run", ci_run: null }), guard, stale),
    ).resolves.toBeNull();
    await expect(
      loadCiRunBundle(filters({ view: "ci-run", repo: null }), guard, stale),
    ).resolves.toBeNull();
    await expect(loadViewBundle(filters(), guard, stale)).resolves.toBeNull();
    await expect(loadTestHistory(7, guard, stale)).resolves.toBeNull();
    await expect(loadJobHistory(9, guard, stale)).resolves.toBeNull();
  });
});

describe("a rejected request", () => {
  it("propagates uncaught, so the caller's single catch maps it", async () => {
    stubFetch(["/api/tests"]);
    const guard = latestWins();

    const error = await loadTestsBundle(filters(), guard, guard.start()).then(
      () => undefined,
      (e: unknown) => e,
    );
    expect(error).toBeInstanceOf(ApiError);
    expect((error as ApiError).message).toBe(
      "/api/tests?repo=a%2Fb&project=backend&page=2&page_size=50&sort=score -> 503",
    );
  });

  it("propagates out of a drawer loader too", async () => {
    stubFetch(["/api/jobs/9/history"]);
    const guard = latestWins();

    await expect(loadJobHistory(9, guard, guard.start())).rejects.toBeInstanceOf(ApiError);
  });

  it("propagates a network rejection, not only a failed response", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: string | URL) => {
        if (String(input) === QUEUE) return new Response(JSON.stringify(queueFixture));
        throw new TypeError("Failed to fetch");
      }),
    );
    const guard = latestWins();

    await expect(
      loadJobsBundle(filters({ view: "jobs" }), guard, guard.start()),
    ).rejects.toBeInstanceOf(TypeError);
  });
});

describe("drawer loaders", () => {
  it("loadTestHistory asks for the one Test's history window", async () => {
    const urls = stubFetch();
    const guard = latestWins();

    const history = await unwrap(loadTestHistory(7, guard, guard.start()));
    expect(urls).toEqual(["/api/tests/7/history?limit=60"]);
    expect(history).toEqual(historyFixture);
  });

  it("loadJobHistory asks for the one Job's history window", async () => {
    const urls = stubFetch();
    const guard = latestWins();

    const history = await unwrap(loadJobHistory(9, guard, guard.start()));
    expect(urls).toEqual(["/api/jobs/9/history?limit=60"]);
    expect(history).toEqual(jobHistoryFixture);
  });
});
