// The shared fixture every Playwright test in this repo uses. It enforces the
// two global rules the task's contract puts on every test in both projects:
//   - any console error or uncaught page error fails the test, and
//   - an `e2e` (real-server) test fails on any /api/* response of 400 or above
//     the test did not list as expected.
// A new test gets both for free by importing `test` from here instead of
// "@playwright/test", so a future test cannot leave the rules out.
import { readFileSync } from "node:fs";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { expect, test as base } from "@playwright/test";

/** One /api response the test asked for, named by path (the query is the
 *  dashboard's own paging and filtering) and status. */
export interface ApiFailure {
  readonly path: string;
  readonly status: number;
}

const label = (path: string, status: number) => `${path} -> ${status}`;

const RESOURCE_FAILURE = /status of (\d{3})/;

interface InstallAuth {
  authenticated: boolean;
  baseURL: string;
  cookieName?: string;
  cookieValue?: string;
}

let installAuth: InstallAuth | null = null;

/** What start-mock-install.mjs wrote about the install: when the binary
 *  carries the auth routes, the tests reuse its admin session cookie; a build
 *  that predates them runs with open reads and no cookie. */
function auth(): InstallAuth {
  if (installAuth == null) {
    const file = join(dirname(fileURLToPath(import.meta.url)), ".auth", "install.json");
    try {
      installAuth = JSON.parse(readFileSync(file, "utf8")) as InstallAuth;
    } catch {
      installAuth = { authenticated: false, baseURL: "" };
    }
  }
  return installAuth;
}

export const test = base.extend<{ apiFailures: ApiFailure[]; _watch: void; _session: void }>({
  // The mock install's admin session, on every test's browser context. Reads
  // need a credential once the server enforces them; the fixture is silent on
  // a build that predates the auth routes.
  _session: [
    async ({ context }, use) => {
      const a = auth();
      if (a.authenticated && a.cookieName && a.cookieValue) {
        await context.addCookies([{ name: a.cookieName, value: a.cookieValue, url: a.baseURL }]);
      }
      await use();
    },
    { auto: true },
  ],
  /** The failures this test deliberately causes. Two ways to fill it:
   *  `test.use({ apiFailures: [...] })` when a test knows them up front, or a
   *  push during the body, which is what `mockApi` does — a mock that answers
   *  500 or 422 is the test's own declaration, so no ui test repeats it.
   *  Either way the watcher below reads the array after the body has run. */
  apiFailures: async ({}, use) => {
    await use([]);
  },
  // The auto `_watch` fixture runs around every test body and asserts the
  // invariants after it.
  _watch: [
    async ({ page, apiFailures }, use, testInfo) => {
      const consoleErrors: string[] = [];
      const unexpected: string[] = [];
      const allowed = () => new Set(apiFailures.map((f) => label(f.path, f.status)));

      page.on("console", (msg) => {
        if (msg.type() !== "error") return;
        // Chromium logs a failed response as a console error naming the
        // resource it failed on. When the test mocked that response itself, the
        // error is the state under test (an error banner, a refused write).
        const status = Number(RESOURCE_FAILURE.exec(msg.text())?.[1]);
        const url = msg.location().url;
        if (status && url) {
          const path = new URL(url).pathname;
          if (/^\/api\//.test(path) && allowed().has(label(path, status))) return;
        }
        consoleErrors.push(msg.text());
      });
      page.on("pageerror", (err) => consoleErrors.push(`pageerror: ${err.message}`));
      if (testInfo.project.name === "e2e") {
        page.on("response", (r) => {
          const path = new URL(r.url()).pathname;
          if (!/^\/api\//.test(path) || r.status() < 400) return;
          if (!allowed().has(label(path, r.status()))) unexpected.push(label(path, r.status()));
        });
      }

      await use();
      // The named-response rule first: a deliberate-but-undeclared 500 trips both
      // rules, and "unexpected /api response: /api/x -> 500" says more than the
      // browser's generic "failed to load resource" line.
      expect(unexpected, `unexpected /api response:\n${unexpected.join("\n")}`).toEqual([]);
      expect(consoleErrors, `console/page errors:\n${consoleErrors.join("\n")}`).toEqual([]);
    },
    { auto: true },
  ],
});
