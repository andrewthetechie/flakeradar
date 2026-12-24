// Refresh lifecycle of the App dashboard (issue #81): the 30 s poll, the API
// error banner and the "only the newest refresh may write state" guards.
// A complete row comes from ./test/fixtures, the builder module both App test
// files share; tests still never import from each other.
import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { History, Job, JobHistory, TestCase, TestPage } from "./api";
import { aJob, aTest } from "./test/fixtures";
import App from "./App";
import { AuthContext, type AuthInfo } from "./auth/AuthContext";
import { aMe } from "./test/authStub";

const writeAuth: AuthInfo = {
  me: aMe({ access_level: "write" }),
  totpAvailable: true,
  captchaAvailable: true,
  provider: null,
  warnings: [],
  refresh: vi.fn(async () => {}),
  signOut: vi.fn(async () => {}),
};

function renderApp() {
  return render(
    <AuthContext.Provider value={writeAuth}>
      <App />
    </AuthContext.Provider>,
  );
}

/** A Tests list row with an explicit id and name, so assertions stay independent. */
function testRow(id: number, name: string): TestCase {
  return aTest({
    id,
    repo: "x/y",
    project: "default",
    fingerprint: name,
    classname: "c",
    name,
    flakiness_score: 0.5,
    tier: "flaky",
    last_status: "failed",
    last_seen_at: "2026-09-25T00:00:00Z",
  });
}

function page(name: string): TestPage {
  return { items: [testRow(name.length, name)], total: 1, page: 1, page_size: 50 };
}

const json = (body: unknown) => Promise.resolve(new Response(JSON.stringify(body)));

/** A Jobs leaderboard row with an explicit id and name. */
function jobListRow(id: number, name: string): Job {
  return aJob({
    id,
    repo: "x/y",
    provider: "github",
    pipeline: ".github/workflows/ci.yml",
    name,
    flakiness_score: 0.31,
    tier: "flaky",
    last_status: "failed",
    last_seen_at: "2026-09-25T00:00:00Z",
    summary: false,
  });
}

const jobPageFixture = (id: number, name: string) => ({
  items: [jobListRow(id, name)],
  total: 1,
  page: 1,
  page_size: 50,
});

const jobSummaryFixture = {
  total_jobs: 1,
  flaky_jobs: 1,
  suspect_jobs: 0,
  confirmed_flaky_jobs: 0,
  job_executions_30d: 10,
  job_failures_30d: 0,
  flake_threshold: 0.3,
  new_flaky_7d: 0,
};

/** A Test drawer's history for the row id, spare but enough for the drawer to paint. */
function testHistoryFixture(id: number, name: string): History {
  return {
    test: testRow(id, name),
    location: null,
    last_failing_sha: null,
    last_failing_branch: null,
    jobs: [],
    executions: [],
    score_history: [],
  };
}

/** A Job drawer's history for the row id, spare but enough for the drawer to paint. */
function jobHistoryFixture(id: number, name: string): JobHistory {
  return {
    job: jobListRow(id, name),
    unexplained_failures: 0,
    explained_failures: 0,
    executions: [],
    runners: [],
    score_history: [],
  };
}

// A CI run failures body with no rows, for the bundle's failures read. Empty
// counts so neither the view's pending poll nor a table render has anything to
// do; the test below asserts on the repos dropdown, not on this.
const ciRunFixture = () => ({
  repo: "a/b",
  ci_run_id: "99",
  ci_run_attempt: 1,
  flake_threshold: 0.3,
  reports: { pending: 0, processed: 1, failed: 0 },
  total_failures: 0,
  truncated: false,
  failures: [],
  failed_jobs: [],
});

// The default /api/summary body, as the other App tests serve it.
const summary = {
  total_tests: 1,
  flaky_tests: 1,
  suspect_tests: 0,
  confirmed_flaky_tests: 0,
  total_runs: 1,
  executions_30d: 1,
  failures_30d: 0,
  flake_threshold: 0.3,
  new_flaky_7d: 0,
  category_counts: { network: 0, environment: 0, timing: 0, assertion: 0, other: 0 },
};

afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
  window.history.replaceState(null, "", "/");
});

describe("App refresh", () => {
  // The poll's drawer exception (App.tsx): each drawer loader's identity keys on
  // `refresh`, not on an imperative refresh() call, so the 30 s tick reloads the
  // list and leaves an open drawer's history alone. Pinned here because the only
  // thing that keeps it true is a dep array with an eslint-disable above it.
  it("the 30 s poll refetches the list but never an open Test drawer", async () => {
    const urls: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => {
        urls.push(url);
        // /api/tests/5/history must be matched before the /api/tests list.
        if (url.startsWith("/api/tests/5/history")) return json(testHistoryFixture(5, "login"));
        if (url.startsWith("/api/tests"))
          return json({ ...page("login"), items: [testRow(5, "login")] });
        if (url.startsWith("/api/repos")) return json([]);
        if (url.startsWith("/api/reports/summary")) return json({ pending: 0, failed: 0 });
        return json(summary);
      }),
    );
    vi.useFakeTimers();
    window.history.replaceState(null, "", "/?test=5");
    renderApp();

    const lists = () => urls.filter((u) => u.startsWith("/api/tests?")).length;
    const histories = () => urls.filter((u) => u.startsWith("/api/tests/5/history")).length;

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    // The drawer is open, so both loads have run exactly once.
    expect(lists()).toBe(1);
    expect(histories()).toBe(1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    // The poll reaches the list only: the open drawer's history is not refetched.
    expect(lists()).toBe(2);
    expect(histories()).toBe(1);
  });

  // The other half of the same dep array: a scope or page change is the trigger
  // set that *does* reach an open drawer, because both change the list load's
  // identity and therefore `refresh`'s. Pinned at App level for the same reason
  // as the poll exception above: only a deps array with an eslint-disable above
  // it keeps the drawer's history in step with the list.
  it("changing the scope re-reads an open Test drawer's history", async () => {
    const urls: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => {
        urls.push(url);
        // /api/tests/5/history must be matched before the /api/tests list.
        if (url.startsWith("/api/tests/5/history")) return json(testHistoryFixture(5, "login"));
        if (url.startsWith("/api/tests"))
          return json({ ...page("login"), items: [testRow(5, "login")] });
        if (url.startsWith("/api/repos")) return json([]);
        if (url.startsWith("/api/reports/summary")) return json({ pending: 0, failed: 0 });
        return json(summary);
      }),
    );
    vi.useFakeTimers();
    window.history.replaceState(null, "", "/?test=5");
    renderApp();

    const lists = () => urls.filter((u) => u.startsWith("/api/tests?")).length;
    const histories = () => urls.filter((u) => u.startsWith("/api/tests/5/history")).length;

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(lists()).toBe(1);
    expect(histories()).toBe(1);

    // A repo switch leaves the open drawer alone (urlState.ts applyPatch), so
    // this is the drawer surviving a scope change, not a re-open.
    act(() => {
      window.history.pushState(null, "", "/?test=5&repo=b%2Ftwo");
      window.dispatchEvent(new PopStateEvent("popstate"));
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(lists()).toBe(2);
    expect(histories()).toBe(2);
  });

  it("changing the page re-reads an open Test drawer's history", async () => {
    const urls: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => {
        urls.push(url);
        if (url.startsWith("/api/tests/5/history")) return json(testHistoryFixture(5, "login"));
        if (url.startsWith("/api/tests"))
          return json({ ...page("login"), items: [testRow(5, "login")] });
        if (url.startsWith("/api/repos")) return json([]);
        if (url.startsWith("/api/reports/summary")) return json({ pending: 0, failed: 0 });
        return json(summary);
      }),
    );
    vi.useFakeTimers();
    window.history.replaceState(null, "", "/?test=5");
    renderApp();

    const lists = () => urls.filter((u) => u.startsWith("/api/tests?")).length;
    const histories = () => urls.filter((u) => u.startsWith("/api/tests/5/history")).length;

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(lists()).toBe(1);
    expect(histories()).toBe(1);

    act(() => {
      window.history.pushState(null, "", "/?test=5&page=2");
      window.dispatchEvent(new PopStateEvent("popstate"));
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(lists()).toBe(2);
    expect(histories()).toBe(2);
  });

  it("the 30 s poll refetches the list but never an open Job drawer", async () => {
    const urls: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => {
        urls.push(url);
        if (url.startsWith("/api/jobs/3/history")) return json(jobHistoryFixture(3, "e2e"));
        if (url.startsWith("/api/jobs/summary")) return json(jobSummaryFixture);
        if (url.startsWith("/api/jobs")) return json(jobPageFixture(3, "e2e"));
        if (url.startsWith("/api/repos")) return json([]);
        if (url.startsWith("/api/reports/summary")) return json({ pending: 0, failed: 0 });
        return json(summary);
      }),
    );
    vi.useFakeTimers();
    window.history.replaceState(null, "", "/?view=jobs&job=3");
    renderApp();

    const lists = () => urls.filter((u) => u.startsWith("/api/jobs?")).length;
    const histories = () => urls.filter((u) => u.startsWith("/api/jobs/3/history")).length;

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(lists()).toBe(1);
    expect(histories()).toBe(1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    expect(lists()).toBe(2);
    expect(histories()).toBe(1);
  });

  // The Job drawer's copies of the re-read pins above: the same trigger set,
  // stated a second time in App, so it gets pinned a second time.
  it("changing the scope re-reads an open Job drawer's history", async () => {
    const urls: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => {
        urls.push(url);
        if (url.startsWith("/api/jobs/3/history")) return json(jobHistoryFixture(3, "e2e"));
        if (url.startsWith("/api/jobs/summary")) return json(jobSummaryFixture);
        if (url.startsWith("/api/jobs")) return json(jobPageFixture(3, "e2e"));
        if (url.startsWith("/api/repos")) return json([]);
        if (url.startsWith("/api/reports/summary")) return json({ pending: 0, failed: 0 });
        return json(summary);
      }),
    );
    vi.useFakeTimers();
    window.history.replaceState(null, "", "/?view=jobs&job=3");
    renderApp();

    const lists = () => urls.filter((u) => u.startsWith("/api/jobs?")).length;
    const histories = () => urls.filter((u) => u.startsWith("/api/jobs/3/history")).length;

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(lists()).toBe(1);
    expect(histories()).toBe(1);

    act(() => {
      window.history.pushState(null, "", "/?view=jobs&job=3&repo=b%2Ftwo");
      window.dispatchEvent(new PopStateEvent("popstate"));
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(lists()).toBe(2);
    expect(histories()).toBe(2);
  });

  it("changing the page re-reads an open Job drawer's history", async () => {
    const urls: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => {
        urls.push(url);
        if (url.startsWith("/api/jobs/3/history")) return json(jobHistoryFixture(3, "e2e"));
        if (url.startsWith("/api/jobs/summary")) return json(jobSummaryFixture);
        if (url.startsWith("/api/jobs")) return json(jobPageFixture(3, "e2e"));
        if (url.startsWith("/api/repos")) return json([]);
        if (url.startsWith("/api/reports/summary")) return json({ pending: 0, failed: 0 });
        return json(summary);
      }),
    );
    vi.useFakeTimers();
    window.history.replaceState(null, "", "/?view=jobs&job=3");
    renderApp();

    const lists = () => urls.filter((u) => u.startsWith("/api/jobs?")).length;
    const histories = () => urls.filter((u) => u.startsWith("/api/jobs/3/history")).length;

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(lists()).toBe(1);
    expect(histories()).toBe(1);

    act(() => {
      window.history.pushState(null, "", "/?view=jobs&job=3&page=2");
      window.dispatchEvent(new PopStateEvent("popstate"));
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(lists()).toBe(2);
    expect(histories()).toBe(2);
  });

  it("shows the API error banner for a 500 and clears it on the next good refresh", async () => {
    let fail = true;
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => {
        if (url.startsWith("/api/tests")) {
          return fail
            ? Promise.resolve(new Response("boom", { status: 500 }))
            : json(page("login"));
        }
        if (url.startsWith("/api/repos")) return json([{ name: "x/y", projects: [] }]);
        if (url.startsWith("/api/reports/summary")) return json({ pending: 0, failed: 0 });
        return json(summary);
      }),
    );
    // Fake timers from the first render: the recovery is the 30 s poll, and a
    // real interval installed before vi.useFakeTimers() would not be advanced.
    vi.useFakeTimers();
    renderApp();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });

    const banner = screen.getByRole("alert");
    expect(banner.textContent).toBe(
      "Could not reach the FlakeRadar API (/api/tests?page=1&page_size=50&sort=score -> 500). " +
        "Is the backend running on port 8000?",
    );

    // A healthy poll clears the banner: the success arm resets the error.
    fail = false;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("renders a rejection that is not an Error instance", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => {
        if (url.startsWith("/api/summary")) return Promise.reject("offline");
        if (url.startsWith("/api/tests")) return json(page("login"));
        if (url.startsWith("/api/repos")) return json([]);
        if (url.startsWith("/api/reports/summary")) return json({ pending: 0, failed: 0 });
        return json(summary);
      }),
    );
    renderApp();

    const banner = await screen.findByRole("alert");
    expect(banner.textContent).toContain("(offline)");
  });

  it("ignores a stale repos response after leaving the CI run view", async () => {
    let finishOld: (r: Response) => void = () => {};
    let reposCalls = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => {
        if (url.startsWith("/api/ci-runs/")) {
          // The request still in flight when the user leaves is the bundle's own
          // failures read: the loader holds the whole ci-run bundle until it
          // settles, so its late answer — repos included — is the stale one the
          // guard has to drop.
          return new Promise<Response>((resolve) => {
            finishOld = resolve;
          });
        }
        if (url.startsWith("/api/tests")) return json(page("login"));
        if (url.startsWith("/api/repos")) {
          // The CI run bundle's own repos answer, kept distinct from the
          // leaderboard's so the assertion below can tell them apart.
          reposCalls++;
          return json([{ name: reposCalls === 1 ? "old/repo" : "new/repo", projects: [] }]);
        }
        if (url.startsWith("/api/reports/summary")) return json({ pending: 0, failed: 0 });
        return json(summary);
      }),
    );
    window.history.replaceState(null, "", "/?view=ci-run&repo=a%2Fb&ci_run=99");
    renderApp();

    // Back to the leaderboard while the CI run view's first request is pending.
    act(() => {
      window.history.pushState(null, "", "/");
      window.dispatchEvent(new PopStateEvent("popstate"));
    });
    expect(await screen.findByRole("option", { name: "new/repo" })).toBeInTheDocument();

    await act(async () => {
      finishOld(new Response(JSON.stringify(ciRunFixture())));
    });
    expect(screen.queryByRole("option", { name: "old/repo" })).toBeNull();
    expect(screen.getByRole("option", { name: "new/repo" })).toBeInTheDocument();
  });

  it("ignores a stale Jobs response for a repo the user already left", async () => {
    let finishOld: (r: Response) => void = () => {};
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => {
        // /api/jobs/summary must be matched before the /api/jobs list.
        if (url.startsWith("/api/jobs/summary")) return json(jobSummaryFixture);
        if (url.startsWith("/api/jobs") && url.includes("repo=a%2Fone")) {
          return new Promise<Response>((resolve) => {
            finishOld = resolve;
          });
        }
        if (url.startsWith("/api/jobs")) return json(jobPageFixture(3, "newjob"));
        if (url.startsWith("/api/repos")) return json([]);
        if (url.startsWith("/api/reports/summary")) return json({ pending: 0, failed: 0 });
        return json(summary);
      }),
    );
    window.history.replaceState(null, "", "/?view=jobs&repo=a%2Fone");
    renderApp();

    act(() => {
      window.history.pushState(null, "", "/?view=jobs&repo=b%2Ftwo");
      window.dispatchEvent(new PopStateEvent("popstate"));
    });
    expect(await screen.findByText("newjob")).toBeInTheDocument();

    await act(async () => {
      finishOld(new Response(JSON.stringify(jobPageFixture(3, "oldjob"))));
    });
    expect(screen.queryByText("oldjob")).not.toBeInTheDocument();
    expect(screen.getByText("newjob")).toBeInTheDocument();
  });

  it("raises no banner for a failure the user has already superseded", async () => {
    let finishOld: (r: Response) => void = () => {};
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => {
        if (url.startsWith("/api/tests") && url.includes("repo=a%2Fone")) {
          return new Promise<Response>((resolve) => {
            finishOld = resolve;
          });
        }
        if (url.startsWith("/api/tests")) return json(page("newtest"));
        if (url.startsWith("/api/repos")) return json([]);
        if (url.startsWith("/api/reports/summary")) return json({ pending: 0, failed: 0 });
        return json(summary);
      }),
    );
    window.history.replaceState(null, "", "/?repo=a%2Fone");
    renderApp();

    act(() => {
      window.history.pushState(null, "", "/?repo=b%2Ftwo");
      window.dispatchEvent(new PopStateEvent("popstate"));
    });
    expect(await screen.findByText("newtest")).toBeInTheDocument();

    // The abandoned request fails after the new one rendered: its error is
    // dropped with the response it belongs to.
    await act(async () => {
      finishOld(new Response("boom", { status: 500 }));
    });
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("shows a failed Test drawer history fetch's own message in the banner", async () => {
    let finishHistory: (r: Response) => void = () => {};
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => {
        // /api/tests/5/history must be matched before the /api/tests list.
        if (url.startsWith("/api/tests/5/history")) {
          return new Promise<Response>((resolve) => {
            finishHistory = resolve;
          });
        }
        if (url.startsWith("/api/tests"))
          return json({ ...page("login"), items: [testRow(5, "login")] });
        if (url.startsWith("/api/repos")) return json([]);
        if (url.startsWith("/api/reports/summary")) return json({ pending: 0, failed: 0 });
        return json(summary);
      }),
    );
    window.history.replaceState(null, "", "/?test=5");
    renderApp();

    // The history answer is held back until the list has painted, so the
    // refresh's setError(null) cannot wipe the banner the drawer raises.
    expect(await screen.findByText("login")).toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();

    await act(async () => {
      finishHistory(new Response("boom", { status: 500 }));
    });
    expect(await screen.findByRole("alert")).toHaveTextContent(
      /\/api\/tests\/5\/history\?limit=60 -> 500/,
    );
  });

  it("shows a failed Job drawer history fetch's own message in the banner", async () => {
    let finishHistory: (r: Response) => void = () => {};
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => {
        if (url.startsWith("/api/jobs/3/history")) {
          return new Promise<Response>((resolve) => {
            finishHistory = resolve;
          });
        }
        if (url.startsWith("/api/jobs/summary")) return json(jobSummaryFixture);
        if (url.startsWith("/api/jobs")) return json(jobPageFixture(3, "e2e"));
        if (url.startsWith("/api/repos")) return json([]);
        if (url.startsWith("/api/reports/summary")) return json({ pending: 0, failed: 0 });
        return json(summary);
      }),
    );
    window.history.replaceState(null, "", "/?view=jobs&job=3");
    renderApp();

    expect(await screen.findByText("e2e")).toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();

    await act(async () => {
      finishHistory(new Response("boom", { status: 500 }));
    });
    expect(await screen.findByRole("alert")).toHaveTextContent(
      /\/api\/jobs\/3\/history\?limit=60 -> 500/,
    );
  });

  it("clears a drawer's banner on the next good list refresh", async () => {
    // The drawer's load owns the banner message; the list's own error is still
    // null, so only an unconditional write on its next success reaches the
    // shared surface — exactly what the pre-refactor setError(null) did.
    let finishHistory: (r: Response) => void = () => {};
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => {
        if (url.startsWith("/api/tests/5/history")) {
          return new Promise<Response>((resolve) => {
            finishHistory = resolve;
          });
        }
        if (url.startsWith("/api/tests"))
          return json({ ...page("login"), items: [testRow(5, "login")] });
        if (url.startsWith("/api/repos")) return json([]);
        if (url.startsWith("/api/reports/summary")) return json({ pending: 0, failed: 0 });
        return json(summary);
      }),
    );
    vi.useFakeTimers();
    window.history.replaceState(null, "", "/?test=5");
    renderApp();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    // The list painted first, and nothing has failed yet.
    expect(screen.getByText("login")).toBeInTheDocument();
    expect(screen.queryByRole("alert")).toBeNull();

    await act(async () => {
      finishHistory(new Response("boom", { status: 500 }));
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(screen.getByRole("alert")).toHaveTextContent(
      /\/api\/tests\/5\/history\?limit=60 -> 500/,
    );

    // The 30 s poll succeeds: its clear reaches the banner the drawer raised.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    expect(screen.queryByRole("alert")).toBeNull();
  });

  /** The Tests list with one row whose id is 5, and a quarantine POST that fails. */
  function stubFailingQuarantinePost(quarantined: boolean) {
    const test = {
      ...testRow(5, "login"),
      quarantined,
      quarantined_at: quarantined ? "2026-09-25T00:00:00Z" : null,
    };
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => {
        // /quarantine must be matched before the /api/tests list.
        if (url.includes("/quarantine")) {
          return Promise.resolve(new Response("nope", { status: 500 }));
        }
        if (url.startsWith("/api/tests")) return json({ ...page("login"), items: [test] });
        if (url.startsWith("/api/repos")) return json([]);
        if (url.startsWith("/api/reports/summary")) return json({ pending: 0, failed: 0 });
        return json(summary);
      }),
    );
  }

  it("shows the banner when an un-quarantine fails", async () => {
    stubFailingQuarantinePost(true);
    renderApp();
    expect(await screen.findByText("login")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Un-quarantine" }));
    await act(async () => {});

    expect(await screen.findByRole("alert")).toHaveTextContent(/quarantine 5 -> 500/);
  });

  it("closes the quarantine dialog and shows the banner when the POST fails", async () => {
    stubFailingQuarantinePost(false);
    renderApp();
    expect(await screen.findByText("login")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Quarantine" }));
    const dialog = await screen.findByRole("dialog", { name: /Quarantine login/ });
    // The reason is optional, so confirming right away is a valid choice.
    fireEvent.click(within(dialog).getByRole("button", { name: "Confirm" }));
    await act(async () => {});

    // The dialog closes before the POST, and the failure still reaches the banner.
    expect(screen.queryByRole("dialog", { name: /Quarantine login/ })).not.toBeInTheDocument();
    expect(await screen.findByRole("alert")).toHaveTextContent(/quarantine 5 -> 500/);
  });

  it("clears the quarantine handler's banner on the next good list refresh", async () => {
    // The handlers write the shared banner directly, so no hook owns that message
    // and its error state is already null. The list's next success still has to
    // reach the caller — a clear is a write like any other.
    stubFailingQuarantinePost(true);
    vi.useFakeTimers();
    renderApp();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });

    fireEvent.click(screen.getByRole("button", { name: "Un-quarantine" }));
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(screen.getByRole("alert")).toHaveTextContent(/quarantine 5 -> 500/);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    expect(screen.queryByRole("alert")).toBeNull();
  });
});
