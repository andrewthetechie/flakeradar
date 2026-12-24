// Route table for the `ui` (mocked) Playwright project. One catch-all
// `**/api/**` route answers every call from `frontend/src`; a call the test did
// not mock is collected in `assertNoUnmocked()`, which fails the test. Matching
// is on the request path, so one entry covers every query the dashboard sends.
//
// `/api/auth/state` is the app's first call, and almost every ui test just wants
// a signed-in admin behind the dashboard it is testing — so when a test does not
// mock that route itself, it is answered with the default signed-in state below
// (and does not count as unmocked). A test that needs a fresh install, a signed-
// out visitor or warnings mocks the route explicitly and wins over the default.
import { expect, type Page } from "@playwright/test";
import type { ApiFailure } from "./sharedFixture";

/** The signed-in admin the default state answers with. */
export const defaultMe = {
  id: 1,
  username: "ada",
  access_level: "admin",
  all_repos: true,
  repos: [],
  must_change_password: false,
  totp_enabled: true,
  login_method: "local",
};

export const defaultAuthState = {
  setup_required: false,
  user: defaultMe,
  totp_available: true,
  captcha_available: true,
  provider: null,
  telemetry: false,
  warnings: [],
};

export interface Mock {
  /** Match against the request's path (no query string), as a RegExp. */
  match: RegExp;
  /** Match the method too; unset means any method. Set it when one path
   *  serves both a read and a write (GET/POST /api/admin/users). */
  method?: string;
  /** HTTP status to answer; default 200. `statusFn` wins when both are set. */
  status?: number;
  /** Per-request status, for a route whose answer changes mid-test (a login
   *  that starts refusing and then accepts). */
  statusFn?: (url: URL) => number;
  /** Extra response headers (Retry-After on a 429, say). */
  headers?: Record<string, string>;
  /** JSON body to fulfill. */
  body?: unknown;
  /** Per-request body, for routes that vary by query (pagination) or by state
   *  a test keeps in a closure (flipping /api/auth/state after a login). */
  bodyFn?: (url: URL) => unknown;
  /** Called each time this entry answers, with the request, so a test can
   *  count requests or read the payload that was sent. */
  onCall?: (request: Request) => void;
  /** Hold the answer this long before fulfilling (an in-flight decision). */
  delayMs?: number;
}

export interface InstalledMocks {
  /** Fail the test if any /api/* request was not mocked. Call at the end. */
  assertNoUnmocked: () => void;
}

/**
 * Install the mock routes for one ui test.
 *
 * `declared` is the test's `apiFailures` fixture: every answer of 400 or above
 * is recorded there, because the browser also logs it as a console error and
 * the shared fixture would otherwise fail the test for the very state it
 * mocks. An unmocked path is answered 500 and deliberately NOT recorded, so it
 * fails on both rules as well as in `assertNoUnmocked`.
 */
export function mockApi(page: Page, declared: ApiFailure[], mocks: Mock[]): InstalledMocks {
  const unmocked: string[] = [];
  const authStateMocked = mocks.some((m) => m.match.test("/api/auth/state"));
  void page.route("**/api/**", (route) => {
    const url = new URL(route.request().url());
    const mock = mocks.find(
      (m) =>
        m.match.test(url.pathname) &&
        (m.method === undefined || m.method === route.request().method()),
    );
    if (!mock) {
      if (!authStateMocked && url.pathname === "/api/auth/state") {
        void route.fulfill({
          status: 200,
          contentType: "application/json",
          body: JSON.stringify(defaultAuthState),
        });
        return;
      }
      unmocked.push(`${route.request().method()} ${url.pathname}`);
      void route.fulfill({ status: 500, contentType: "application/json", body: "{}" });
      return;
    }
    const status = mock.statusFn ? mock.statusFn(url) : (mock.status ?? 200);
    if (status >= 400) declared.push({ path: url.pathname, status });
    mock.onCall?.(route.request());
    const body = mock.bodyFn ? mock.bodyFn(url) : mock.body;
    const fulfill = () =>
      route.fulfill({
        status,
        contentType: "application/json",
        headers: mock.headers,
        body: JSON.stringify(body),
      });
    void (mock.delayMs ? new Promise((r) => setTimeout(r, mock.delayMs)).then(fulfill) : fulfill());
  });
  return {
    assertNoUnmocked: () =>
      expect(unmocked, `unmocked /api calls:\n${unmocked.join("\n")}`).toEqual([]),
  };
}
