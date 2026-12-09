// What each dashboard view fetches, in one framework-free module beside api.ts.
// A view's whole bundle — repos, tiles summary, page, queue — arrives from one
// call, so "what the Jobs view needs" lives here rather than in a branch of the
// component's refresh. The caller keeps the clock and the React lifecycle: it
// hands in the latestWins guard and the token it started, and this module answers
// nothing once a newer request superseded it. Errors propagate uncaught for the
// caller's single catch to map, exactly as the fetchers in api.ts do — with one
// deliberate exception: the CI run failures endpoint's 404 is an answer ("no
// reports for this CI run"), so the CI run loader catches just that status into
// a bundle arm; every other error still propagates.
import {
  ApiError,
  fetchCiRunFailures,
  fetchHistory,
  fetchJobHistory,
  fetchJobSummary,
  fetchJobs,
  fetchReportSummary,
  fetchRepos,
  fetchSummary,
  fetchTests,
  type CiRunFailures,
  type History,
  type JobHistory,
  type JobQuery,
  type JobPage,
  type JobSummary,
  type LatestWins,
  type RepoInfo,
  type ReportSummary,
  type Summary,
  type TestPage,
  type TestQuery,
} from "./api";
import { LIST_FILTERS, type ListFilters } from "./urlState";

/** Everything the Tests view renders from one load. */
export interface TestsBundle {
  kind: "tests";
  repos: RepoInfo[];
  summary: Summary;
  page: TestPage;
  queue: ReportSummary;
}

/** Everything the Jobs view renders from one load. */
export interface JobsBundle {
  kind: "jobs";
  repos: RepoInfo[];
  jobSummary: JobSummary;
  jobPage: JobPage;
  queue: ReportSummary;
}

/**
 * What the CI run load answers about the run itself. "Still loading" is not an
 * arm: it is the caller having no bundle answer yet.
 */
export type CiRunLoad =
  | { state: "no-run" } // no repo or no ci_run: repos and queue, no failures read
  | { state: "missing" } // the endpoint answered 404: no reports for this CI run
  | { state: "data"; failures: CiRunFailures };

/**
 * Everything the CI run view renders from one load: the scope picker's repos,
 * the queue, and the run's own failures — or the arm explaining their absence.
 */
export interface CiRunBundle {
  kind: "ci-run";
  repos: RepoInfo[];
  queue: ReportSummary;
  run: CiRunLoad;
}

export type ViewBundle = TestsBundle | JobsBundle | CiRunBundle;

/**
 * The filters a load consumes: the slice the filter table derives, plus `page`,
 * which the table does not describe but every list request carries. `page` stays
 * out of the derived slice itself because a page change must re-fire the load
 * while the slice keeps its identity. The CI run id and attempt follow the same
 * precedent: hand-threaded load inputs, excluded from the table, that change what
 * the CI run load answers while the derived slice keeps its identity.
 */
export type LoadFilters = ListFilters & {
  page: number;
  ci_run: string | null;
  attempt: number | null;
};

/** Every leaderboard page loads at this size. */
const PAGE_SIZE = 50;

/** What a caller hands `queryFor` besides the filters: the scope and paging the
 *  table does not describe. `project` is optional because the Jobs query has none. */
interface QueryBase {
  repo: string | null;
  project?: string | null;
  page: number;
  pageSize: number;
}

/**
 * The fetch argument for one endpoint: the scope and paging spelled by hand, plus
 * every list filter the declaration maps onto that endpoint, read out of the
 * view's filters. So the Jobs query drops project and the tests-only filters, and
 * the Tests query drops pipeline, because the table says so rather than because
 * this module enumerates them — and a filter added to the table reaches the
 * endpoints it declares without an edit here. Each filter enters the query under
 * the name its own table entry states for that endpoint (`key`, falling back to
 * the ViewState field), so no side table names the exceptions. The result is the
 * table's shape, not the literal's, which is why it is cast rather than checked.
 */
function queryFor<Q>(endpoint: "tests" | "jobs", f: LoadFilters, base: QueryBase): Q {
  const query: Record<string, unknown> = { ...base };
  for (const d of LIST_FILTERS) {
    const w = d.wire?.[endpoint];
    // A wire-mapped field is by construction a filter a load consumes, so the
    // read is one `keyof ListFilters` narrowing of the table's wider field key.
    if (w) {
      query[w.key ?? d.field] = f[d.field as keyof ListFilters];
    }
  }
  return query as Q;
}

// Each loader begins the queue request first, so the one request per load that
// every view awaits overlaps the rest instead of adding a round trip.

/** The Tests view's bundle: scope tiles, leaderboard page, queue. */
export async function loadTestsBundle(
  f: LoadFilters,
  guard: LatestWins,
  request: number,
): Promise<TestsBundle | null> {
  const scope = { repo: f.repo, project: f.project };
  const queueQ = fetchReportSummary();
  const [repos, summary, page, queue] = await Promise.all([
    fetchRepos(),
    fetchSummary(scope),
    fetchTests(queryFor<TestQuery>("tests", f, { ...scope, page: f.page, pageSize: PAGE_SIZE })),
    queueQ,
  ]);
  if (!guard.current(request)) return null;
  return { kind: "tests", repos, summary, page, queue };
}

/** The Jobs view's bundle: job tiles, job page, queue. */
export async function loadJobsBundle(
  f: LoadFilters,
  guard: LatestWins,
  request: number,
): Promise<JobsBundle | null> {
  const queueQ = fetchReportSummary();
  const [repos, jobSummary, jobPage, queue] = await Promise.all([
    fetchRepos(),
    fetchJobSummary(f.repo),
    // Jobs takes no project, so the scope is just the repo (`JobQuery` has no
    // project field to write one into).
    fetchJobs(queryFor<JobQuery>("jobs", f, { repo: f.repo, page: f.page, pageSize: PAGE_SIZE })),
    queueQ,
  ]);
  if (!guard.current(request)) return null;
  return { kind: "jobs", repos, jobSummary, jobPage, queue };
}

/**
 * The CI run view's bundle: the scope picker's repos, the queue, and the run's
 * report counts, failing Tests and failed Jobs. With no repo or no CI run the
 * failures endpoint cannot be named, so the bundle answers the `no-run` arm and
 * never requests it. The endpoint's 404 — an unknown Repo, CI run or attempt —
 * is the one error this module answers instead of propagating: it becomes the
 * `missing` arm; anything else reaches the caller's single catch.
 */
export async function loadCiRunBundle(
  f: LoadFilters,
  guard: LatestWins,
  request: number,
): Promise<CiRunBundle | null> {
  const queueQ = fetchReportSummary();
  if (f.repo == null || f.ci_run == null) {
    const [repos, queue] = await Promise.all([fetchRepos(), queueQ]);
    if (!guard.current(request)) return null;
    return { kind: "ci-run", repos, queue, run: { state: "no-run" } };
  }
  const runQ = fetchCiRunFailures(f.repo, f.ci_run, f.attempt).then(
    (failures): CiRunLoad => ({ state: "data", failures }),
    (e: unknown): CiRunLoad => {
      if (e instanceof ApiError && e.status === 404) return { state: "missing" };
      throw e; // anything else is the caller's single catch's
    },
  );
  const [repos, queue, run] = await Promise.all([fetchRepos(), queueQ, runQ]);
  if (!guard.current(request)) return null;
  return { kind: "ci-run", repos, queue, run };
}

/**
 * The load of whichever view is current. Dispatching here keeps the caller free of
 * per-kind endpoint knowledge; the returned union narrows on `kind`.
 */
export function loadViewBundle(
  f: LoadFilters,
  guard: LatestWins,
  request: number,
): Promise<ViewBundle | null> {
  if (f.view === "jobs") return loadJobsBundle(f, guard, request);
  if (f.view === "ci-run") return loadCiRunBundle(f, guard, request);
  return loadTestsBundle(f, guard, request);
}

/** A Test drawer's history, or null once a newer drawer request superseded it. */
export async function loadTestHistory(
  id: number,
  guard: LatestWins,
  request: number,
): Promise<History | null> {
  const history = await fetchHistory(id);
  if (!guard.current(request)) return null;
  return history;
}

/** A Job drawer's history, or null once a newer drawer request superseded it. */
export async function loadJobHistory(
  id: number,
  guard: LatestWins,
  request: number,
): Promise<JobHistory | null> {
  const history = await fetchJobHistory(id);
  if (!guard.current(request)) return null;
  return history;
}
