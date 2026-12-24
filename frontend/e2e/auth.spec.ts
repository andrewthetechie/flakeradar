// The `ui` project's auth specs (issue 430): the states a real server rarely
// produces — a fresh install, a signed-out visitor, the captcha challenge, the
// 429 wait, the forced password change — plus the flows the PRD names: login,
// the return target, 2FA, each admin page, and the read-only User. Every
// /api/* call is answered by `mockApi`; a call the test did not mock fails the
// test, so "nothing of the dashboard is requested before login" is checked by
// the setup spec mocking the state route alone.
//
// `AUTH_UI_SHOTS=<dir>` additionally saves a screenshot of the pages these
// specs drive; unset, no screenshots are written.
import { createHash } from "node:crypto";
import { expect } from "@playwright/test";
import type { Page } from "@playwright/test";
import { defaultAuthState, defaultMe, mockApi, type Mock } from "./mockApi";
import { readFixture } from "./fixtures";
import { formatExpiry, formatWhen } from "../src/format";
import { test } from "./sharedFixture";

const SHOTS = process.env.AUTH_UI_SHOTS;

async function shot(page: Page, name: string) {
  if (SHOTS) await page.screenshot({ path: `${SHOTS}/${name}.png`, fullPage: true });
}

/** The write user most signed-in specs answer with. */
const writer = { ...defaultMe, access_level: "write", totp_enabled: false };

/** The dashboard's neutral reads, for renders after sign-in. */
const emptyTestsPage = { items: [], total: 0, page: 1, page_size: 50 };
const emptyJobsPage = { items: [], total: 0, page: 1, page_size: 50 };
const zeroSummary = {
  total_tests: 0,
  flaky_tests: 0,
  suspect_tests: 0,
  confirmed_flaky_tests: 0,
  new_flaky_7d: 0,
  total_runs: 0,
  executions_30d: 0,
  failures_30d: 0,
  flake_threshold: 0.5,
  category_counts: { network: 0, environment: 0, timing: 0, assertion: 0, other: 0 },
};
const zeroJobSummary = {
  total_jobs: 0,
  flaky_jobs: 0,
  suspect_jobs: 0,
  confirmed_flaky_jobs: 0,
  new_flaky_7d: 0,
  job_executions_30d: 0,
  job_failures_30d: 0,
  flake_threshold: 0.5,
  pipelines: [],
};

/** Dashboard reads that answer empty, so a signed-in render is quiet. */
function dashboardMocks(): Mock[] {
  return [
    { match: /^\/api\/repos$/, method: "GET", body: readFixture("repos") },
    { match: /^\/api\/summary$/, body: zeroSummary },
    { match: /^\/api\/tests$/, body: emptyTestsPage },
    { match: /^\/api\/reports\/summary$/, body: { pending: 0, failed: 0 } },
    { match: /^\/api\/jobs\/summary$/, body: zeroJobSummary },
    { match: /^\/api\/jobs$/, body: emptyJobsPage },
  ];
}

/** A solvable ALTCHA v1 challenge: sha256(salt + number), tiny search space. */
function altchaChallenge(): Mock {
  const salt = "ui-spec-salt";
  const number = 21;
  const challenge = createHash("sha256").update(`${salt}${number}`).digest("hex");
  return {
    match: /^\/api\/auth\/captcha$/,
    body: { algorithm: "SHA-256", challenge, maxnumber: 100, salt, signature: "ui-spec" },
  };
}

test.describe("auth: the first call decides the page", () => {
  test("setup_required shows /setup and requests nothing else", async ({ page, apiFailures }) => {
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/auth\/state$/,
        body: { setup_required: true, user: null, totp_available: false, captcha_available: true },
      },
    ]);
    await page.goto("/account");
    await expect(page.getByRole("heading", { name: "Set up FlakeRadar" })).toBeVisible();
    await expect(page.getByText("flakeradar admin create <username>")).toBeVisible();
    await expect(page.getByText(/prompts for a password/)).toBeVisible();
    // The address bar moved to the setup path.
    expect(page.url()).toMatch(/\/setup$/);
    // And nothing of the dashboard was asked for: the only call was the state.
    await expect(page.getByText("Set up FlakeRadar")).toBeVisible();
    await shot(page, "01-setup");
    mocks.assertNoUnmocked();
  });

  test("no user shows /login, and a deep link becomes the return target", async ({
    page,
    apiFailures,
  }) => {
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/auth\/state$/,
        body: { setup_required: false, user: null, totp_available: true, captcha_available: true },
      },
    ]);
    await page.goto("/account");
    await expect(page.getByRole("heading", { name: "Sign in" })).toBeVisible();
    expect(page.url()).toMatch(/\/login\?next=%2Faccount$/);
    await expect(page.getByText(/username and password an admin set/)).toBeVisible();
    await shot(page, "02-login");
    mocks.assertNoUnmocked();
  });
});

test.describe("auth: login flows", () => {
  test("login returns to the deep-linked page, dashboard links included", async ({
    page,
    apiFailures,
  }) => {
    let signedIn = false;
    const loginBodies: unknown[] = [];
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/auth\/state$/,
        bodyFn: () =>
          signedIn
            ? { setup_required: false, user: writer, totp_available: true, captcha_available: true }
            : { setup_required: false, user: null, totp_available: true, captcha_available: true },
      },
      {
        match: /^\/api\/auth\/login$/,
        status: 200,
        onCall: (req) => {
          loginBodies.push(req.postDataJSON());
          signedIn = true;
        },
        bodyFn: () => ({ status: "ok", user: writer }),
      },
      { match: /^\/api\/repos$/, method: "GET", body: readFixture("repos") },
      { match: /^\/api\/summary$/, body: zeroSummary },
      { match: /^\/api\/tests$/, body: emptyTestsPage },
      { match: /^\/api\/reports\/summary$/, body: { pending: 0, failed: 0 } },
      { match: /^\/api\/jobs\/summary$/, body: zeroJobSummary },
      { match: /^\/api\/account\/mcp-clients$/, body: { items: [] } },
      { match: /^\/api\/jobs$/, body: emptyJobsPage },
      { match: /^\/api\/account\/sessions$/, body: { items: [] } },
      { match: /^\/api\/account\/activity/, body: { items: [], total: 0 } },
    ]);
    // A dashboard link a colleague pasted into an issue, followed signed out.
    await page.goto("/?repo=demo/shop&view=jobs");
    await expect(page.getByRole("heading", { name: "Sign in" })).toBeVisible();
    expect(page.url()).toMatch(/\/login\?next=%2F%3Frepo%3Ddemo%2Fshop%26view%3Djobs$/);
    await page.getByLabel("Username").fill("bob");
    await page.getByLabel("Password").fill("correct horse");
    await page.getByRole("button", { name: "Sign in" }).click();
    // Back to the page the visitor followed the link to, query included.
    await expect(page).toHaveURL(/\/\?repo=demo\/shop&view=jobs$/);
    await expect(page.getByRole("heading", { name: "Flakiness leaderboard" })).toBeVisible();
    expect(loginBodies[0]).toEqual({ username: "bob", password: "correct horse" });
    mocks.assertNoUnmocked();

    // An account deep link behaves the same.
    signedIn = false;
    await page.goto("/account");
    await expect(page.getByRole("heading", { name: "Sign in" })).toBeVisible();
    await page.getByLabel("Username").fill("bob");
    await page.getByLabel("Password").fill("correct horse");
    await page.getByRole("button", { name: "Sign in" }).click();
    await expect(page.getByRole("heading", { name: "Account", exact: true })).toBeVisible();
    expect(page.url()).toMatch(/\/account$/);
    mocks.assertNoUnmocked();
  });

  test("a 401 mid-session goes to /login with this page and query, and login returns to it", async ({
    page,
    apiFailures,
  }) => {
    let signedIn = true;
    let jobsCalls = 0;
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/auth\/state$/,
        bodyFn: () =>
          signedIn
            ? { setup_required: false, user: writer, totp_available: true, captcha_available: true }
            : { setup_required: false, user: null, totp_available: true, captcha_available: true },
      },
      {
        match: /^\/api\/auth\/login$/,
        status: 200,
        onCall: () => {
          signedIn = true;
        },
        bodyFn: () => ({ status: "ok", user: writer }),
      },
      {
        match: /^\/api\/repos$/,
        method: "GET",
        body: readFixture("repos"),
      },
      { match: /^\/api\/summary$/, body: zeroSummary },
      { match: /^\/api\/tests$/, body: emptyTestsPage },
      { match: /^\/api\/reports\/summary$/, body: { pending: 0, failed: 0 } },
      { match: /^\/api\/jobs\/summary$/, body: zeroJobSummary },
      {
        // The session dies between the first jobs read and the user's return.
        match: /^\/api\/jobs$/,
        statusFn: () => (jobsCalls === 0 ? 401 : 200),
        onCall: () => {
          jobsCalls++;
        },
        bodyFn: () => emptyJobsPage,
      },
    ]);
    await page.goto("/?repo=demo/shop&view=jobs");
    // The 401 sends the user straight to /login carrying this page and query.
    await expect(page).toHaveURL(/\/login\?next=%2F%3Frepo%3Ddemo%2Fshop%26view%3Djobs$/);
    await expect(page.getByRole("heading", { name: "Sign in" })).toBeVisible();
    await page.getByLabel("Username").fill("bob");
    await page.getByLabel("Password").fill("correct horse");
    await page.getByRole("button", { name: "Sign in" }).click();
    await expect(page).toHaveURL(/\/\?repo=demo\/shop&view=jobs$/);
    await expect(page.getByRole("heading", { name: "Flakiness leaderboard" })).toBeVisible();
    mocks.assertNoUnmocked();
  });

  test("a wrong password announces the detail, and the captcha unblocks the retry", async ({
    page,
    apiFailures,
  }) => {
    let signedIn = false;
    let loginCalls = 0;
    const loginBodies: unknown[] = [];
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/auth\/state$/,
        bodyFn: () =>
          signedIn
            ? { setup_required: false, user: writer, totp_available: true, captcha_available: true }
            : { setup_required: false, user: null, totp_available: true, captcha_available: true },
      },
      {
        match: /^\/api\/auth\/login$/,
        statusFn: () => (loginCalls === 0 ? 401 : 200),
        onCall: (req) => {
          loginCalls++;
          loginBodies.push(req.postDataJSON());
          if (loginCalls > 1) signedIn = true;
        },
        bodyFn: (url) => {
          void url;
          return loginCalls === 1
            ? { detail: "Too many failed attempts — prove you are human.", captcha_required: true }
            : { status: "ok", user: writer };
        },
      },
      altchaChallenge(),
      ...dashboardMocks(),
    ]);
    // The challenge is held back until the blocked button has been seen: the
    // widget solves it in well under a second.
    let release = () => {};
    const held = new Promise<void>((resolve) => (release = resolve));
    await page.route("**/api/auth/captcha", async (route) => {
      await held;
      await route.fallback();
    });
    await page.goto("/login");
    await page.getByLabel("Username").fill("bob");
    await page.getByLabel("Password").fill("wrong guess");
    await page.getByRole("button", { name: "Sign in" }).click();
    await expect(page.getByRole("alert")).toContainText("prove you are human");
    // The widget appeared and is solving; sign-in stays blocked until it has.
    const captcha = page.getByTestId("captcha");
    await expect(captcha).toBeVisible();
    await expect(captcha.locator("altcha-widget")).toBeVisible();
    await expect(page.getByRole("button", { name: "Sign in" })).toBeDisabled();
    release();
    await page.getByRole("button", { name: "Sign in" }).click({ timeout: 15_000 });
    await expect(page.getByRole("heading", { name: "Flakiness leaderboard" })).toBeVisible();
    // The retry carried the solved proof.
    expect((loginBodies[1] as { captcha?: string }).captcha).toBeTruthy();
    await shot(page, "03-login-captcha");
    mocks.assertNoUnmocked();
  });

  test("a 429 names the wait and disables the form for it", async ({ page, apiFailures }) => {
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/auth\/state$/,
        body: { setup_required: false, user: null, totp_available: true, captcha_available: true },
      },
      {
        match: /^\/api\/auth\/login$/,
        status: 429,
        headers: { "Retry-After": "2" },
        body: { detail: "Too many attempts." },
      },
    ]);
    await page.goto("/login");
    await page.getByLabel("Username").fill("bob");
    await page.getByLabel("Password").fill("correct horse");
    await page.getByRole("button", { name: "Sign in" }).click();
    await expect(page.getByRole("alert")).toContainText("Try again in 2 seconds");
    await expect(page.getByRole("button", { name: /Wait 2s/ })).toBeDisabled();
    mocks.assertNoUnmocked();
  });

  test("the second step takes a TOTP code, or a recovery code", async ({ page, apiFailures }) => {
    let signedIn = false;
    let totpBodies: unknown[] = [];
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/auth\/state$/,
        bodyFn: () =>
          signedIn
            ? { setup_required: false, user: writer, totp_available: true, captcha_available: true }
            : { setup_required: false, user: null, totp_available: true, captcha_available: true },
      },
      {
        match: /^\/api\/auth\/login$/,
        status: 200,
        body: { status: "totp_required", ticket: "ticket-9" },
      },
      {
        match: /^\/api\/auth\/login\/totp$/,
        status: 200,
        onCall: (req) => {
          totpBodies.push(req.postDataJSON());
          signedIn = true;
        },
        bodyFn: () => ({ status: "ok", user: writer }),
      },
      ...dashboardMocks(),
    ]);
    await page.goto("/login");
    await page.getByLabel("Username").fill("bob");
    await page.getByLabel("Password").fill("correct horse");
    await page.getByRole("button", { name: "Sign in" }).click();
    await expect(page.getByRole("heading", { name: "Two-factor authentication" })).toBeVisible();
    await expect(page.getByText(/6-digit code/)).toBeVisible();
    await page.getByLabel("Authenticator code").fill("654321");
    await page.getByRole("button", { name: "Verify" }).click();
    await expect(page.getByRole("heading", { name: "Flakiness leaderboard" })).toBeVisible();
    expect(totpBodies[0]).toEqual({ ticket: "ticket-9", code: "654321" });

    // Again, this time with a recovery code.
    signedIn = false;
    totpBodies = [];
    await page.goto("/login");
    await page.getByLabel("Username").fill("bob");
    await page.getByLabel("Password").fill("correct horse");
    await page.getByRole("button", { name: "Sign in" }).click();
    await expect(page.getByRole("heading", { name: "Two-factor authentication" })).toBeVisible();
    await page.getByRole("checkbox").check();
    await page.getByRole("textbox", { name: "Recovery code" }).fill("abcd-1234");
    await page.getByRole("button", { name: "Verify" }).click();
    await expect(page.getByRole("heading", { name: "Flakiness leaderboard" })).toBeVisible();
    expect(totpBodies[0]).toEqual({ ticket: "ticket-9", recovery_code: "abcd-1234" });
    mocks.assertNoUnmocked();
  });

  test("a forced password change gates everything, then releases", async ({
    page,
    apiFailures,
  }) => {
    let changed = false;
    const state = () => ({
      setup_required: false,
      user: changed
        ? { ...writer, must_change_password: false }
        : { ...writer, must_change_password: true },
      totp_available: true,
      captcha_available: true,
    });
    const mocks = mockApi(page, apiFailures, [
      { match: /^\/api\/auth\/state$/, bodyFn: () => state() },
      {
        match: /^\/api\/account\/password$/,
        status: 204,
        onCall: () => {
          changed = true;
        },
      },
      ...dashboardMocks(),
    ]);
    await page.goto("/");
    await expect(page.getByRole("heading", { name: "Choose your own password" })).toBeVisible();
    // The rules are spelled out before anything is sent.
    for (const rule of [
      "At least 12 characters",
      "Contains a letter",
      "Contains a digit",
      "Contains a special character",
    ]) {
      await expect(page.getByText(rule)).toBeVisible();
    }
    await page.getByLabel("Current password").fill("Initial-password-1!");
    await page.getByLabel("New password", { exact: true }).fill("Initial-password-1!");
    await page.getByLabel("Repeat new password").fill("Initial-password-1!");
    await expect(page.getByText(/must be different from your current password/)).toBeVisible();
    await expect(page.getByRole("button", { name: "Change password" })).toBeDisabled();
    await page.getByLabel("New password", { exact: true }).fill("my own long 1!");
    await page.getByLabel("Repeat new password").fill("my own long 1!");
    await page.getByRole("button", { name: "Change password" }).click();
    await expect(page.getByRole("heading", { name: "Flakiness leaderboard" })).toBeVisible();
    await shot(page, "04-change-password");
    mocks.assertNoUnmocked();
  });
});

test.describe("auth: the account page", () => {
  test("sessions, own activity, and turning 2FA on with recovery codes once", async ({
    page,
    apiFailures,
  }) => {
    let totpOn = false;
    let sessionsCalls = 0;
    const sessions = [
      {
        id: 1,
        created_at: "2026-07-20T08:00:00Z",
        last_seen_at: "2026-07-21T08:00:00Z",
        ip: "10.0.0.2",
        user_agent: "curl/8",
        current: false,
      },
      {
        id: 2,
        created_at: "2026-07-21T07:00:00Z",
        last_seen_at: "2026-07-21T09:00:00Z",
        ip: "10.0.0.1",
        user_agent: "Chromium",
        current: true,
      },
    ];
    const qrSvg =
      '<svg xmlns="http://www.w3.org/2000/svg" width="120" height="120"><rect width="120" height="120"/></svg>';
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/auth\/state$/,
        bodyFn: () => ({
          setup_required: false,
          user: { ...writer, totp_enabled: totpOn },
          totp_available: true,
          captcha_available: true,
        }),
      },
      {
        match: /^\/api\/account\/sessions\/1$/,
        status: 204,
        onCall: () => {
          sessionsCalls++;
        },
      },
      {
        match: /^\/api\/account\/sessions$/,
        bodyFn: () => ({ items: sessionsCalls === 0 ? sessions : sessions.slice(1) }),
      },
      { match: /^\/api\/account\/mcp-clients$/, body: { items: [] } },
      {
        match: /^\/api\/account\/activity/,
        body: {
          items: [
            {
              id: 4,
              at: "2026-07-21T09:00:00Z",
              caller_kind: "user",
              caller_name: "bob",
              client_name: null,
              action: "login",
              outcome: "ok",
              ip: "10.0.0.1",
            },
            {
              id: 3,
              at: "2026-07-20T09:00:00Z",
              caller_kind: "user",
              caller_name: "bob",
              client_name: "mcp-agent",
              action: "mcp.approve",
              outcome: "ok",
              ip: "10.0.0.9",
            },
          ],
          total: 2,
        },
      },
      {
        match: /^\/api\/account\/totp\/confirm$/,
        onCall: () => {
          totpOn = true;
        },
        body: { recovery_codes: ["aaaa-bbbb-1111", "cccc-dddd-2222"] },
      },
      {
        match: /^\/api\/account\/totp\/start$/,
        body: { secret: "ABCDEF234567", otpauth_uri: "otpauth://totp/x", qr_svg: qrSvg },
      },
    ]);
    await page.goto("/account");
    await expect(page.getByRole("heading", { name: "Account", exact: true })).toBeVisible();

    // Sessions: the current one is marked; ending one goes through a confirm.
    await expect(page.getByText("this session")).toBeVisible();
    await page
      .getByRole("button", { name: /End session signed in at/ })
      .first()
      .click();
    const endDialog = page.getByRole("dialog", { name: "End this session" });
    await expect(endDialog).toBeVisible();
    await endDialog.getByRole("button", { name: "End session" }).click();
    await expect(page.getByText("curl/8")).toHaveCount(0);

    // Own activity.
    await expect(page.getByText("mcp.approve")).toBeVisible();

    // 2FA set-up: QR as an img, the manual key, confirm, codes once.
    const totp = page.getByRole("region", { name: "Two-factor authentication" });
    await totp.getByLabel("Current password").fill("my own long 1!");
    await totp.getByRole("button", { name: "Set up 2FA" }).click();
    const qr = page.getByRole("img", { name: /QR code/ });
    await expect(qr).toBeVisible();
    const src = await qr.getAttribute("src");
    expect(src?.startsWith("blob:")).toBe(true);
    expect(src).not.toContain("data:");
    expect(src).not.toContain("ABCDEF234567");
    await expect(page.getByText("ABCDEF234567")).toBeVisible();
    await page.getByLabel("Code from the app").fill("987654");
    await page.getByRole("button", { name: "Confirm" }).click();
    await expect(page.getByText("Recovery codes")).toBeVisible();
    await expect(page.getByText(/other sessions and MCP clients have ended/i)).toBeVisible();
    await expect(
      page.getByText("Shown once. Store it now — it cannot be displayed again."),
    ).toBeVisible();
    await expect(page.getByText("aaaa-bbbb-1111")).toBeVisible();
    const downloadLink = page.getByRole("link", { name: "Download" });
    await expect(downloadLink).toHaveAttribute("download", "flakeradar-recovery-codes.txt");
    const blobHref = await downloadLink.getAttribute("href");
    expect(blobHref?.startsWith("blob:")).toBe(true);
    expect(blobHref).not.toContain("aaaa-bbbb-1111");
    // No recovery code is carried in any data: or http(s) URL in the page.
    const urls = await page.evaluate(() =>
      [...document.querySelectorAll("[href], [src]")].map(
        (el) => el.getAttribute("href") ?? el.getAttribute("src") ?? "",
      ),
    );
    for (const code of ["aaaa-bbbb-1111", "cccc-dddd-2222"]) {
      expect(urls.filter((url) => url.includes(code))).toEqual([]);
    }
    const downloadPromise = page.waitForEvent("download");
    await downloadLink.click();
    const download = await downloadPromise;
    expect(download.suggestedFilename()).toBe("flakeradar-recovery-codes.txt");
    await page.getByRole("button", { name: "I saved my codes" }).click();
    await expect(page.getByText("On — codes required at sign-in.")).toBeVisible();
    await shot(page, "05-account");
    mocks.assertNoUnmocked();
  });

  test("2FA hides with its reason when the server has no key", async ({ page, apiFailures }) => {
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/auth\/state$/,
        body: {
          setup_required: false,
          user: writer,
          totp_available: false,
          captcha_available: true,
        },
      },
      { match: /^\/api\/account\/sessions$/, body: { items: [] } },
      { match: /^\/api\/account\/activity/, body: { items: [], total: 0 } },
      { match: /^\/api\/account\/mcp-clients$/, body: { items: [] } },
    ]);
    await page.goto("/account");
    await expect(
      page.getByText(/Not available: the server has no encryption key configured/),
    ).toBeVisible();
    await expect(page.getByRole("button", { name: "Set up 2FA" })).toHaveCount(0);
    mocks.assertNoUnmocked();
  });
});

test.describe("auth: the admin pages", () => {
  test("users: list, create, disable, typed delete", async ({ page, apiFailures }) => {
    const users = [
      {
        id: 1,
        username: "ada",
        access_level: "admin",
        all_repos: true,
        repos: [],
        must_change_password: false,
        totp_enabled: true,
        disabled_at: null,
        created_at: "2026-07-01T00:00:00Z",
        created_by_name: "cli",
        last_login_at: "2026-07-21T08:00:00Z",
      },
      {
        id: 2,
        username: "bob",
        access_level: "read",
        all_repos: false,
        repos: ["acme/web"],
        must_change_password: false,
        totp_enabled: false,
        disabled_at: null,
        created_at: "2026-07-01T00:00:00Z",
        created_by_name: "ada",
        last_login_at: null,
      },
    ];
    const createdBodies: unknown[] = [];
    let deleted = 0;
    const mocks = mockApi(page, apiFailures, [
      { match: /^\/api\/admin\/group-mappings$/, method: "GET", body: { rules: [] } },
      {
        match: /^\/api\/admin\/users$/,
        method: "GET",
        bodyFn: () => ({ items: users, total: users.length }),
      },
      {
        match: /^\/api\/admin\/users$/,
        method: "POST",
        onCall: (req) => createdBodies.push(req.postDataJSON()),
        body: users[0],
      },
      {
        // Disable/enable and the delete of bob; the delete counts itself.
        match: /^\/api\/admin\/users\/2(\/(disable|enable))?$/,
        status: 204,
        onCall: (req) => {
          if (req.method() === "DELETE") deleted++;
        },
      },
    ]);
    await page.goto("/admin/users");
    await expect(page.getByRole("heading", { name: "Users", exact: true })).toBeVisible();
    await expect(page.getByText("bob")).toBeVisible();
    await expect(page.getByText("acme/web")).toBeVisible();

    // Create: access level and Scope.
    await page.getByRole("button", { name: "Create user" }).click();
    const dialog = page.getByRole("dialog", { name: "Create user" });
    await dialog.getByLabel("Username").fill("carol");
    await dialog.getByLabel("Initial password").fill("set-by-admin-1!");
    // A new User starts as read with no Scope; Save waits for an explicit Scope.
    await expect(dialog.getByRole("radio", { name: "read" })).toBeChecked();
    await expect(dialog.getByLabel(/All repos/)).not.toBeChecked();
    await expect(dialog.getByRole("button", { name: "Save" })).toBeDisabled();
    await expect(dialog.getByText(/Choose all repos or add at least one repo/)).toBeVisible();
    await dialog.getByRole("radio", { name: "write" }).check();
    await dialog.getByLabel("Repo name to add to the scope").fill("acme/web");
    await dialog.getByRole("button", { name: "Add" }).click();
    await expect(dialog.getByRole("button", { name: "Save" })).toBeEnabled();
    await dialog.getByRole("button", { name: "Save" }).click();
    expect(createdBodies[0]).toEqual({
      username: "carol",
      password: "set-by-admin-1!",
      access_level: "write",
      all_repos: false,
      repos: ["acme/web"],
    });

    // Disable through its confirm.
    const bobRow = page.getByRole("row").filter({ hasText: "bob" });
    await bobRow.getByRole("button", { name: "Disable", exact: true }).click();
    const disableDialog = page.getByRole("dialog", { name: "Disable bob" });
    await expect(disableDialog).toContainText("sessions end");
    await disableDialog.getByRole("button", { name: "Disable" }).click();
    await expect(disableDialog).toHaveCount(0);

    // Delete needs the username typed.
    await bobRow.getByRole("button", { name: "Delete", exact: true }).click();
    const deleteDialog = page.getByRole("dialog", { name: "Delete bob" });
    const confirm = deleteDialog.getByRole("button", { name: "Delete user" });
    await expect(confirm).toBeDisabled();
    await deleteDialog.getByLabel("Type bob to confirm").fill("bob");
    await confirm.click();
    await expect(deleteDialog).toHaveCount(0);
    expect(deleted).toBe(1);
    await shot(page, "06-admin-users");
    mocks.assertNoUnmocked();
  });

  test("tokens: statuses, create with the secret once, rotate overlap, revoke", async ({
    page,
    apiFailures,
  }) => {
    const tokens = [
      {
        id: 7,
        name: "ci / acme-app",
        access_level: "write",
        all_repos: false,
        repos: ["acme/app"],
        created_at: "2026-07-01T00:00:00Z",
        created_by: "ada",
        expires_at: "2027-07-01T00:00:00Z",
        revoked_at: null,
        status: "active",
        secrets: [
          {
            id: 11,
            hint: "9f2a",
            created_at: "2026-07-01T00:00:00Z",
            valid_until: null,
            last_used_at: "2026-07-21T06:00:00Z",
          },
        ],
      },
      {
        id: 8,
        name: "ro",
        access_level: "read",
        all_repos: true,
        repos: [],
        created_at: "2026-07-01T00:00:00Z",
        created_by: "ada",
        expires_at: null,
        revoked_at: null,
        status: "expiring",
        secrets: [],
      },
      {
        id: 9,
        name: "gone",
        access_level: "write",
        all_repos: true,
        repos: [],
        created_at: "2026-07-01T00:00:00Z",
        created_by: "ada",
        expires_at: null,
        revoked_at: "2026-07-10T00:00:00Z",
        status: "revoked",
        secrets: [],
      },
    ];
    const rotateBodies: unknown[] = [];
    const createdBodies: unknown[] = [];
    let revoked = 0;
    const mocks = mockApi(page, apiFailures, [
      { match: /^\/api\/repos$/, method: "GET", body: readFixture("repos") },
      {
        match: /^\/api\/admin\/tokens\/7\/rotate$/,
        onCall: (req) => rotateBodies.push(req.postDataJSON()),
        body: { token: tokens[0], secret: "flkr_rotated_secret" },
      },
      {
        match: /^\/api\/admin\/tokens\/7\/revoke$/,
        status: 204,
        onCall: () => {
          revoked++;
        },
      },
      {
        match: /^\/api\/admin\/tokens$/,
        method: "POST",
        onCall: (req) => createdBodies.push(req.postDataJSON()),
        body: {
          token: { ...tokens[0], id: 12, name: "ci / brand-new", repos: ["acme/never-uploaded"] },
          secret: "flkr_created_secret",
        },
      },
      {
        match: /^\/api\/admin\/tokens$/,
        method: "GET",
        bodyFn: () => ({ items: tokens, total: tokens.length }),
      },
    ]);
    await page.goto("/admin/tokens");
    await expect(page.getByRole("heading", { name: "API tokens" })).toBeVisible();
    await expect(page.getByText("ci / acme-app")).toBeVisible();
    await expect(page.getByText("…9f2a")).toBeVisible();
    await expect(page.getByText("expiring")).toBeVisible();
    await expect(page.getByText("revoked")).toBeVisible();
    // Repo deletion has its own page now.
    await expect(page.getByRole("link", { name: "Repos" })).toBeVisible();

    // Create with a Scope naming a Repo that does not exist yet.
    await page.getByRole("button", { name: "Create token" }).click();
    const dialog = page.getByRole("dialog", { name: "Create token" });
    await dialog.getByLabel("Name", { exact: true }).fill("ci / brand-new");
    // A new token starts as read with no Scope; Create waits for an explicit Scope.
    await expect(dialog.getByRole("radio", { name: "read" })).toBeChecked();
    await expect(dialog.getByLabel(/All repos/)).not.toBeChecked();
    await expect(dialog.getByRole("button", { name: "Create token" })).toBeDisabled();
    await expect(dialog.getByText(/Choose all repos or add at least one repo/)).toBeVisible();
    await dialog.getByLabel("Repo name to add to the scope").fill("acme/never-uploaded");
    await dialog.getByRole("button", { name: "Add" }).click();
    await expect(dialog.getByRole("button", { name: "Create token" })).toBeEnabled();
    await dialog.getByRole("button", { name: "Create token" }).click();
    expect(createdBodies[0]).toMatchObject({
      name: "ci / brand-new",
      access_level: "read",
      all_repos: false,
      repos: ["acme/never-uploaded"],
    });
    await expect(page.getByText(/Secret for/)).toBeVisible();
    await expect(page.getByText("flkr_created_secret")).toBeVisible();
    await page.getByRole("button", { name: "I stored the secret" }).click();
    await expect(page.getByText(/Secret for/)).toHaveCount(0);

    // Rotate with the overlap chosen; the new secret shows once. The actions
    // live in the row of the token they belong to.
    const ciRow = page.getByRole("row").filter({ hasText: "ci / acme-app" });
    await ciRow.getByRole("button", { name: "Rotate" }).click();
    const rotate = page.getByRole("dialog", { name: /Rotate ci \/ acme-app/ });
    await rotate.getByRole("radio", { name: "1 hour" }).check();
    await rotate.getByRole("button", { name: "Rotate" }).click();
    await expect(page.getByText("flkr_rotated_secret")).toBeVisible();
    expect(rotateBodies[0]).toEqual({ overlap_seconds: 3600 });

    // Revoke through its confirm.
    await ciRow.getByRole("button", { name: "Revoke", exact: true }).click();
    const revoke = page.getByRole("dialog", { name: /Revoke ci \/ acme-app/ });
    await expect(revoke).toContainText("permanent");
    await revoke.getByRole("button", { name: "Revoke token" }).click();
    await expect(revoke).toHaveCount(0);
    expect(revoked).toBe(1);
    await shot(page, "07-admin-tokens");
    mocks.assertNoUnmocked();
  });

  test("the Repos page deletes a project only after typing the path", async ({
    page,
    apiFailures,
  }) => {
    const deletes: string[] = [];
    const assignment = (repo: string) => ({
      repo,
      use_default_tracker: true,
      tracker_id: null,
      tracker_name: null,
      effective_tracker_id: 1,
      effective_tracker_name: "main GitHub",
      effective_tracker_kind: "github",
      destination: null,
      effective_destination: repo,
      forge_kind: null,
      forge_address: null,
      upload_forge_kind: null,
      upload_forge_address: null,
      effective_forge_source: null,
    });
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/repos$/,
        method: "GET",
        body: [
          { name: "acme/app", projects: [{ name: "web", root: "web" }] },
          { name: "demo/shop", projects: [{ name: "default", root: "." }] },
        ],
      },
      {
        match: /^\/api\/admin\/repos$/,
        body: { items: [assignment("acme/app"), assignment("demo/shop")], total: 2 },
      },
      {
        match: /^\/api\/admin\/trackers$/,
        body: {
          items: [
            {
              id: 1,
              name: "main GitHub",
              kind: "github",
              address: "https://github.com",
              issue_label: "flakeradar",
              declined_label: "wontfix",
              default_destination: null,
              enabled: true,
              is_default: true,
              has_credential: true,
              link_count: 0,
              assigned_repos: 0,
              credential_state: "ready",
              last_success_at: null,
              last_error_at: null,
              last_error: null,
            },
          ],
          total: 1,
        },
      },
      {
        match: /^\/api\/repos$/,
        method: "DELETE",
        status: 204,
        onCall: (req) => {
          const url = new URL(req.url());
          deletes.push(`${req.method()} ${url.pathname}${url.search}`);
        },
      },
      {
        match: /^\/api\/repos\/projects\/[^/]+$/,
        method: "DELETE",
        status: 204,
        onCall: (req) => {
          const url = new URL(req.url());
          deletes.push(`${req.method()} ${url.pathname}${url.search}`);
        },
      },
    ]);
    await page.goto("/admin/repos");
    await expect(page.getByRole("heading", { name: "Repos", exact: true })).toBeVisible();
    await expect(page.getByText("acme/app", { exact: true }).first()).toBeVisible();
    const webLi = page.getByRole("listitem").filter({ hasText: "web" }).first();
    await webLi.getByRole("button", { name: "Delete project" }).click();
    const dialog = page.getByRole("dialog", { name: "Delete project acme/app / web" });
    const confirm = dialog.getByRole("button", { name: "Delete" });
    await expect(confirm).toBeDisabled();
    await dialog.getByLabel("Type acme/app/web to confirm").fill("acme/app/web");
    await confirm.click();
    await expect(dialog).toHaveCount(0);
    expect(deletes).toEqual(["DELETE /api/repos/projects/web?repo=acme%2Fapp"]);
    mocks.assertNoUnmocked();
  });

  test("audit: filters in the URL, the reads tab, the CSV link", async ({ page, apiFailures }) => {
    const event = {
      id: 1,
      at: "2026-07-21T09:30:00Z",
      caller_kind: "user",
      caller_id: 1,
      caller_name: "ada",
      client_name: null,
      secret_id: null,
      action: "login",
      repo: null,
      target: null,
      outcome: "ok",
      ip: "10.0.0.1",
      detail: null,
    };
    let sawReads = false;
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/admin\/audit\/reads$/,
        onCall: () => {
          sawReads = true;
        },
        body: {
          items: [
            {
              day: "2026-07-21",
              caller_kind: "api_token",
              caller_id: 5,
              caller_name: "ci",
              client_name: null,
              secret_id: 11,
              repo: "acme/app",
              action: "read.tests",
              count: 42,
            },
          ],
          total: 1,
        },
      },
      { match: /^\/api\/admin\/audit$/, body: { items: [event], total: 1 } },
    ]);
    await page.goto("/admin/audit");
    await expect(page.getByRole("heading", { name: "Audit log" })).toBeVisible();
    await expect(page.getByText("login").first()).toBeVisible();
    await expect(page.getByRole("link", { name: "Download CSV" })).toHaveAttribute(
      "href",
      "/api/admin/audit.csv",
    );

    // A filter is a URL change, so an investigation is linkable.
    await page.getByLabel("Outcome").selectOption("denied");
    expect(page.url()).toContain("outcome=denied");
    await expect(page.getByRole("link", { name: "Download CSV" })).toHaveAttribute(
      "href",
      /audit\.csv\?outcome=denied$/,
    );

    // The reads tab counts per day, Caller and action.
    await page.getByRole("button", { name: "Reads" }).click();
    expect(page.url()).toContain("tab=reads");
    await expect(page.getByText("read.tests")).toBeVisible();
    expect(sawReads).toBe(true);
    await shot(page, "08-admin-audit");
    mocks.assertNoUnmocked();
  });
});

test.describe("auth: what the signed-in user sees", () => {
  test("the admin sees the unreadable-key banner with the count and the repair", async ({
    page,
    apiFailures,
  }) => {
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/auth\/state$/,
        body: {
          setup_required: false,
          user: defaultMe,
          totp_available: true,
          captcha_available: true,
          warnings: [{ code: "totp_key_unreadable", affected: 2 }],
        },
      },
      ...dashboardMocks(),
    ]);
    await page.goto("/");
    const banner = page.getByRole("alert");
    await expect(banner).toContainText("2FA secrets cannot be decrypted.");
    await expect(banner).toContainText("2 users have");
    await expect(banner).toContainText("ENCRYPTION_KEY_PREVIOUS");
    await shot(page, "09-totp-banner");
    mocks.assertNoUnmocked();
  });

  test("the admin sees a failing-Tracker banner naming at most five", async ({
    page,
    apiFailures,
  }) => {
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/auth\/state$/,
        body: {
          setup_required: false,
          user: defaultMe,
          totp_available: true,
          captcha_available: true,
          warnings: [
            {
              code: "tracker_failing",
              trackers: ["GitHub", "GitLab", "Forgejo", "Jira", "Linear", "Extra"],
            },
          ],
        },
      },
      ...dashboardMocks(),
    ]);
    await page.goto("/");
    const banner = page.getByRole("alert");
    await expect(banner).toContainText(
      'Trackers "GitHub", "GitLab", "Forgejo", "Jira", "Linear" and 1 more are failing.',
    );
    await expect(banner).not.toContainText("Extra");
    await expect(banner.getByRole("link", { name: "Trackers page" })).toHaveAttribute(
      "href",
      "/admin/trackers",
    );
    await shot(page, "10-tracker-banner");
    mocks.assertNoUnmocked();
  });

  test("a read-only User sees no write controls and no admin links", async ({
    page,
    apiFailures,
  }) => {
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/auth\/state$/,
        body: {
          setup_required: false,
          user: { ...writer, access_level: "read", username: "viewer" },
          totp_available: true,
          captcha_available: true,
        },
      },
      { match: /^\/api\/repos$/, method: "GET", body: readFixture("repos") },
      { match: /^\/api\/summary$/, body: readFixture("summary") },
      { match: /^\/api\/tests$/, body: readFixture("tests") },
      { match: /^\/api\/reports\/summary$/, body: readFixture("reportsSummary") },
    ]);
    await page.goto("/?repo=demo/shop");
    await expect(page.getByRole("columnheader", { name: "Proof" })).toBeVisible();
    await expect(page.getByRole("columnheader", { name: "Quarantine" })).toHaveCount(0);
    await expect(page.getByRole("button", { name: /Quarantine/ })).toHaveCount(0);

    // The user menu: account yes, admin pages no.
    await page.getByRole("button", { name: /viewer/ }).click();
    await expect(page.getByRole("menuitem", { name: "Account" })).toBeVisible();
    await expect(page.getByRole("menuitem", { name: "Users" })).toHaveCount(0);
    await expect(page.getByRole("menuitem", { name: "Audit log" })).toHaveCount(0);
    await page.keyboard.press("Escape");
    await shot(page, "10-readonly-dashboard");

    // Each admin path renders the dashboard with the user menu and no write controls.
    for (const path of [
      "/admin/users",
      "/admin/tokens",
      "/admin/trackers",
      "/admin/repos",
      "/admin/audit",
    ]) {
      await page.goto(path);
      await expect(page.getByRole("heading", { name: "Flakiness leaderboard" })).toBeVisible();
      await expect(
        page.getByRole("heading", { name: /Users|API tokens|Trackers|Repos|Audit log/ }),
      ).toHaveCount(0);
      await expect(page.getByRole("columnheader", { name: "Quarantine" })).toHaveCount(0);
      await expect(page.getByRole("button", { name: /Quarantine/ })).toHaveCount(0);
      await expect(page.getByRole("button", { name: /viewer/ })).toBeVisible();
    }
    mocks.assertNoUnmocked();
  });

  test("log out ends on the sign-in page", async ({ page, apiFailures }) => {
    let signedOut = false;
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/auth\/state$/,
        bodyFn: () => ({
          setup_required: false,
          user: signedOut ? null : writer,
          totp_available: true,
          captcha_available: true,
        }),
      },
      {
        match: /^\/api\/auth\/logout$/,
        status: 204,
        onCall: () => {
          signedOut = true;
        },
      },
      ...dashboardMocks(),
    ]);
    await page.goto("/");
    await expect(page.getByRole("heading", { name: "Flakiness leaderboard" })).toBeVisible();
    await page.getByRole("button", { name: /ada/ }).click();
    await page.getByRole("menuitem", { name: "Log out" }).click();
    await expect(page.getByRole("heading", { name: "Sign in" })).toBeVisible();
    expect(page.url()).toMatch(/\/login$/);
    mocks.assertNoUnmocked();
  });

  test("a non-admin on an admin path gets the dashboard, not the page", async ({
    page,
    apiFailures,
  }) => {
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/auth\/state$/,
        body: {
          setup_required: false,
          user: writer,
          totp_available: true,
          captcha_available: true,
        },
      },
      ...dashboardMocks(),
    ]);
    await page.goto("/admin/users");
    await expect(page.getByRole("heading", { name: "Flakiness leaderboard" })).toBeVisible();
    await expect(page.getByRole("heading", { name: "Users" })).toHaveCount(0);
    mocks.assertNoUnmocked();
  });
});

test.describe("auth: MCP sign-in (PR 3)", () => {
  const authorizeQuery =
    "response_type=code&client_id=cursor-1&scope=mcp%3Awrite&code_challenge=abc";

  /** Moves the pointer inside the approval page and waits for the deliberate
   *  one-second guard to arm the decision buttons. */
  async function armDecision(page: Page, name = "Approve") {
    await page.mouse.move(20, 20);
    await expect(page.getByRole("button", { name })).toBeEnabled({ timeout: 5000 });
  }

  function authorizeMocks(signedIn: () => boolean): Mock[] {
    return [
      {
        match: /^\/api\/auth\/state$/,
        bodyFn: () =>
          signedIn()
            ? { setup_required: false, user: writer, totp_available: true, captcha_available: true }
            : { setup_required: false, user: null, totp_available: true, captcha_available: true },
      },
      {
        match: /^\/api\/oauth\/authorize$/,
        method: "GET",
        bodyFn: () => ({
          request_id: "req-9",
          client: {
            name: "Cursor",
            id: "cursor-1",
            uri: "https://cursor.example/download",
            redirect_host: "cursor://ide.cursor.sh/callback",
            verified_by_metadata: false,
          },
          requested: "write",
          can_write: true,
        }),
      },
    ];
  }

  test("login first, back to the exact query, then the approval page with its warnings", async ({
    page,
    apiFailures,
  }) => {
    let signedIn = false;
    const gets: string[] = [];
    const mocks = mockApi(page, apiFailures, [
      ...authorizeMocks(() => signedIn),
      {
        match: /^\/api\/auth\/login$/,
        status: 200,
        onCall: () => {
          signedIn = true;
        },
        bodyFn: () => ({ status: "ok", user: writer }),
      },
    ]);
    // The client's query arrives percent-encoded (mcp%3Awrite) and must come
    // back through login untouched.
    await page.goto(`/oauth/authorize?${authorizeQuery}`);
    await expect(page.getByRole("heading", { name: "Sign in" })).toBeVisible();
    await page.getByLabel("Username").fill("bob");
    await page.getByLabel("Password").fill("correct horse");
    await page.getByRole("button", { name: "Sign in" }).click();
    await expect(page.getByRole("heading", { name: "Authorize client" })).toBeVisible();
    expect(decodeURIComponent(page.url())).toContain(
      "/oauth/authorize?response_type=code&client_id=cursor-1&scope=mcp:write",
    );
    // Who is signed in, the client, its redirect host.
    // The UI shows the server's identity for the session, whatever name was typed.
    await expect(page.getByText(/Signed in as/)).toContainText("ada");
    await expect(page.getByRole("heading", { name: "Cursor" })).toBeVisible();
    await expect(page.getByText("cursor://ide.cursor.sh/callback")).toBeVisible();
    // The name is unverified: the plain warning shows.
    await expect(page.getByText(/name is unverified/)).toBeVisible();
    // Write requested and possible: the User chooses access, Read only by default.
    await expect(page.getByRole("radio", { name: /Read only/ })).toBeChecked();
    await expect(page.getByRole("radio", { name: /Full access/ })).not.toBeChecked();
    await expect(page.getByText(/read access, plus MCP write tools/)).toBeVisible();
    await shot(page, "12-oauth-authorize");
    void gets;
    mocks.assertNoUnmocked();
  });

  test("a 400 is shown and never redirected", async ({ page, apiFailures }) => {
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/oauth\/authorize$/,
        method: "GET",
        status: 400,
        body: { detail: "redirect_uri does not match the client's registration" },
      },
    ]);
    await page.goto(`/oauth/authorize?${authorizeQuery}`);
    const alert = page.getByRole("alert");
    await expect(alert).toContainText("redirect_uri does not match");
    await expect(page.getByText(/Nothing was approved/)).toBeVisible();
    // Never redirected: no decision button exists to send.
    await expect(page.getByRole("button", { name: "Approve" })).toHaveCount(0);
    expect(page.url()).toContain("/oauth/authorize");
    mocks.assertNoUnmocked();
  });

  test("approve sends one decision and the browser goes to the redirect", async ({
    page,
    apiFailures,
  }) => {
    const posts: unknown[] = [];
    const mocks = mockApi(page, apiFailures, [
      ...authorizeMocks(() => true),
      {
        match: /^\/api\/oauth\/authorize$/,
        method: "POST",
        onCall: (req) => posts.push(req.postDataJSON()),
        // An https redirect: the browser navigates, and the route below
        // catches it so the test can see the destination.
        bodyFn: () => ({ redirect_to: "https://app.example/callback?code=xyz" }),
      },
    ]);
    await page.route("https://app.example/**", (route) =>
      route.fulfill({
        status: 200,
        contentType: "text/html",
        body: "<html><body>app</body></html>",
      }),
    );
    await page.goto(`/oauth/authorize?${authorizeQuery}`);
    await expect(page.getByRole("heading", { name: "Cursor" })).toBeVisible();
    await page.getByRole("radio", { name: /Full access/ }).check();
    await armDecision(page);
    await page.getByRole("button", { name: "Approve" }).click();
    // The browser was handed to the redirect the server answered with.
    await page.waitForURL("https://app.example/callback?code=xyz");
    expect(posts).toEqual([{ request_id: "req-9", decision: "approve", read_only: false }]);
    mocks.assertNoUnmocked();
  });

  test("a deny sends read_only and an app scheme says the page can be closed", async ({
    page,
    apiFailures,
  }) => {
    const posts: unknown[] = [];
    const mocks = mockApi(page, apiFailures, [
      // The specific answer first: mockApi keeps the first matching entry.
      {
        match: /^\/api\/oauth\/authorize$/,
        method: "GET",
        bodyFn: () => ({
          request_id: "req-9",
          client: {
            name: "Cursor",
            id: "cursor-1",
            uri: null,
            redirect_host: "cursor://ide.cursor.sh/callback",
            verified_by_metadata: true,
          },
          requested: "read",
          can_write: true,
        }),
      },
      ...authorizeMocks(() => true),
      {
        match: /^\/api\/oauth\/authorize$/,
        method: "POST",
        onCall: (req) => posts.push(req.postDataJSON()),
        bodyFn: () => ({ redirect_to: "cursor://ide.cursor.sh/callback?denied=1" }),
      },
    ]);
    await page.goto(`/oauth/authorize?${authorizeQuery}`);
    await expect(page.getByRole("heading", { name: "Cursor" })).toBeVisible();
    // Read was requested: Read only is forced on and explained.
    await expect(page.getByRole("radio", { name: /Read only/ })).toBeChecked();
    await expect(page.getByRole("radio", { name: /Read only/ })).toBeDisabled();
    await expect(page.getByRole("radio", { name: /Full access/ })).toBeDisabled();
    await expect(page.getByText(/asked only for read access/)).toBeVisible();
    await armDecision(page, "Deny");
    await page.getByRole("button", { name: "Deny" }).click();
    expect(posts).toEqual([{ request_id: "req-9", decision: "deny", read_only: true }]);
    // The app scheme hands off to the OS and leaves this page open.
    await expect(page.getByText(/This page can be closed/)).toBeVisible();
    await shot(page, "13-oauth-handed-off");
    mocks.assertNoUnmocked();
  });

  test("the decision buttons stay disabled for a second, need a real gesture, and say why", async ({
    page,
    apiFailures,
  }) => {
    const posts: unknown[] = [];
    const mocks = mockApi(page, apiFailures, [
      ...authorizeMocks(() => true),
      {
        match: /^\/api\/oauth\/authorize$/,
        method: "POST",
        onCall: (req) => posts.push(req.postDataJSON()),
        body: { redirect_to: "https://app.example/callback?code=xyz" },
      },
    ]);
    await page.goto(`/oauth/authorize?${authorizeQuery}`);
    await expect(page.getByRole("heading", { name: "Cursor" })).toBeVisible();
    const approve = page.getByRole("button", { name: "Approve" });
    const deny = page.getByRole("button", { name: "Deny" });
    await expect(approve).toBeDisabled();
    await expect(deny).toBeDisabled();
    await expect(approve).toHaveAttribute("aria-describedby", "decision-guard-reason");
    await expect(page.getByText(/visible and focused for one second/)).toBeVisible();
    // A click within 500 ms of load does nothing.
    await page.evaluate(() => {
      const button = [...document.querySelectorAll("button")].find(
        (b) => b.textContent?.trim() === "Approve",
      );
      (button as HTMLButtonElement | undefined)?.click();
    });
    await page.waitForTimeout(300);
    expect(posts).toEqual([]);
    await expect(approve).toBeDisabled();

    // A synthetic pointermove does not count; a real key press does.
    await page.evaluate(() => {
      document.dispatchEvent(new MouseEvent("pointermove", { bubbles: true }));
    });
    await page.waitForTimeout(900);
    await expect(approve).toBeDisabled();
    await page.keyboard.press("Tab");
    await expect(approve).toBeEnabled({ timeout: 2000 });
    await expect(deny).toBeEnabled();
  });

  test("a keyboard-only user can arm the page and approve with Enter", async ({
    page,
    apiFailures,
  }) => {
    const posts: unknown[] = [];
    const mocks = mockApi(page, apiFailures, [
      ...authorizeMocks(() => true),
      {
        match: /^\/api\/oauth\/authorize$/,
        method: "POST",
        onCall: (req) => posts.push(req.postDataJSON()),
        body: { redirect_to: "https://app.example/callback?code=xyz" },
      },
    ]);
    await page.route("https://app.example/**", (route) =>
      route.fulfill({ status: 200, contentType: "text/html", body: "<p>app</p>" }),
    );
    await page.goto(`/oauth/authorize?${authorizeQuery}`);
    await expect(page.getByRole("heading", { name: "Cursor" })).toBeVisible();
    // The first Tab is the real key press that arms the guard after the second.
    await page.keyboard.press("Tab");
    await expect(page.getByRole("button", { name: "Approve" })).toBeEnabled({ timeout: 3000 });
    for (let i = 0; i < 12; i++) {
      const focused = await page.evaluate(() => document.activeElement?.textContent?.trim());
      if (focused === "Approve") break;
      await page.keyboard.press("Tab");
    }
    await expect(page.getByRole("button", { name: "Approve" })).toBeFocused();
    await page.keyboard.press("Enter");
    await page.waitForURL("https://app.example/callback?code=xyz");
    expect(posts).toEqual([{ request_id: "req-9", decision: "approve", read_only: true }]);
  });

  test("a client that names no scope still gets the read-only vs full choice, read-only selected", async ({
    page,
    apiFailures,
  }) => {
    const noScope = "response_type=code&client_id=cursor-1&code_challenge=abc";
    const mocks = mockApi(page, apiFailures, [...authorizeMocks(() => true)]);
    await page.goto(`/oauth/authorize?${noScope}`);
    await expect(page.getByRole("heading", { name: "Cursor" })).toBeVisible();
    await expect(page.getByRole("radio", { name: /Read only/ })).toBeChecked();
    await expect(page.getByRole("radio", { name: /Full access/ })).not.toBeChecked();
    mocks.assertNoUnmocked();
  });

  test("double submission is impossible while the decision is in flight", async ({
    page,
    apiFailures,
  }) => {
    const posts: unknown[] = [];
    const mocks = mockApi(page, apiFailures, [
      ...authorizeMocks(() => true),
      {
        match: /^\/api\/oauth\/authorize$/,
        method: "POST",
        onCall: (req) => posts.push(req.postDataJSON()),
        // Held long enough that the in-flight state is the whole test.
        delayMs: 30_000,
        body: { redirect_to: "cursor://ide.cursor.sh/callback" },
      },
    ]);
    await page.goto(`/oauth/authorize?${authorizeQuery}`);
    await expect(page.getByRole("heading", { name: "Cursor" })).toBeVisible();
    await armDecision(page);
    await page.getByRole("button", { name: "Approve" }).click();
    await expect(page.getByRole("button", { name: "Sending…" })).toBeDisabled();
    await page.getByRole("button", { name: "Deny" }).click({ force: true });
    expect(posts.length).toBe(1);
    mocks.assertNoUnmocked();
  });

  test("the account page lists MCP clients and disconnects with a confirmation", async ({
    page,
    apiFailures,
  }) => {
    let disconnected = 0;
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/account\/mcp-clients\/1$/,
        status: 204,
        onCall: () => {
          disconnected++;
        },
      },
      {
        match: /^\/api\/account\/mcp-clients$/,
        bodyFn: () =>
          disconnected === 0
            ? {
                items: [
                  {
                    id: 1,
                    client_name: "Cursor",
                    read_only: true,
                    created_at: "2026-07-20T08:00:00Z",
                    last_used_at: "2026-07-21T09:00:00Z",
                  },
                ],
              }
            : { items: [] },
      },
      { match: /^\/api\/account\/sessions$/, body: { items: [] } },
      { match: /^\/api\/account\/activity/, body: { items: [], total: 0 } },
      {
        match: /^\/api\/auth\/state$/,
        body: {
          setup_required: false,
          user: writer,
          totp_available: true,
          captcha_available: true,
        },
      },
    ]);
    await page.goto("/account");
    const section = page.getByRole("region", { name: "MCP clients" });
    await expect(section.getByText("Cursor")).toBeVisible();
    await expect(section.getByText("read-only")).toBeVisible();
    await section.getByRole("button", { name: "Disconnect Cursor" }).click();
    const dialog = page.getByRole("dialog", { name: "Disconnect Cursor" });
    await dialog.getByRole("button", { name: "Disconnect" }).click();
    await expect(dialog).toHaveCount(0);
    await expect(section.getByText("No connected clients.")).toBeVisible();
    expect(disconnected).toBe(1);
    await shot(page, "14-account-mcp");
    mocks.assertNoUnmocked();
  });

  test("MCP sign-in unavailable says which setting it needs", async ({ page, apiFailures }) => {
    const mocks = mockApi(page, apiFailures, [
      { match: /^\/api\/account\/mcp-clients$/, status: 404, body: {} },
      { match: /^\/api\/account\/sessions$/, body: { items: [] } },
      { match: /^\/api\/account\/activity/, body: { items: [], total: 0 } },
      {
        match: /^\/api\/auth\/state$/,
        body: {
          setup_required: false,
          user: writer,
          totp_available: true,
          captcha_available: true,
        },
      },
    ]);
    await page.goto("/account");
    await expect(
      page.getByText(
        /MCP sign-in is unavailable: FLAKERADAR_PUBLIC_URL must be set to an https URL/,
      ),
    ).toBeVisible();
    mocks.assertNoUnmocked();
  });
});

const authorizeQuery = "response_type=code&client_id=cursor-1&scope=mcp%3Awrite";

test.describe("auth: provider login and single-use links (issue 432)", () => {
  const provider = { button_label: "Sign in with Keycloak" };
  const signedOut = {
    setup_required: false,
    user: null,
    totp_available: true,
    captcha_available: true,
    provider,
  };

  test("the provider button sits above the password form and starts a provider login", async ({
    page,
    apiFailures,
  }) => {
    const startBodies: unknown[] = [];
    const mocks = mockApi(page, apiFailures, [
      { match: /^\/api\/auth\/state$/, body: signedOut },
      {
        match: /^\/api\/auth\/oidc\/start$/,
        method: "POST",
        onCall: (req) => startBodies.push(req.postDataJSON()),
        body: { authorize_url: "https://idp.example/authorize?state=s1" },
      },
    ]);
    await page.route("https://idp.example/**", (route) =>
      route.fulfill({
        status: 200,
        contentType: "text/html",
        body: "<html><body><h1>Identity provider</h1></body></html>",
      }),
    );
    await page.goto("/login?next=%2Faccount");
    await expect(page.getByRole("heading", { name: "Sign in" })).toBeVisible();
    const button = page.getByRole("button", { name: "Sign in with Keycloak" });
    await expect(button).toBeVisible();
    const username = page.getByLabel("Username");
    await expect(username).toBeVisible();
    await expect(page.getByLabel("Password")).toBeVisible();
    const buttonBox = await button.boundingBox();
    const usernameBox = await username.boundingBox();
    expect(buttonBox!.y).toBeLessThan(usernameBox!.y);
    await shot(page, "15-provider-login");
    await button.click();
    await page.waitForURL("https://idp.example/**");
    expect(startBodies).toEqual([{ next: "/account" }]);
    mocks.assertNoUnmocked();
  });

  test("a link page removes the secret at once, names the User, and posts it only in bodies", async ({
    page,
    apiFailures,
  }) => {
    const linkBodies: unknown[] = [];
    const startBodies: unknown[] = [];
    const urls: string[] = [];
    const mocks = mockApi(page, apiFailures, [
      { match: /^\/api\/auth\/state$/, body: signedOut },
      {
        match: /^\/api\/auth\/link$/,
        method: "POST",
        onCall: (req) => {
          urls.push(req.url());
          linkBodies.push(req.postDataJSON());
        },
        body: { username: "carol" },
      },
      {
        match: /^\/api\/auth\/oidc\/start$/,
        method: "POST",
        onCall: (req) => {
          urls.push(req.url());
          startBodies.push(req.postDataJSON());
        },
        body: { authorize_url: "https://idp.example/authorize?state=s2" },
      },
    ]);
    await page.route("https://idp.example/**", (route) =>
      route.fulfill({
        status: 200,
        contentType: "text/html",
        body: "<html><body><h1>Identity provider</h1></body></html>",
      }),
    );
    await page.goto("/login#link=super-secret-link-token");
    await expect(page).toHaveURL(/\/login$/);
    const pageState = await page.evaluate(() => ({
      href: window.location.href,
      title: document.title,
      storage: window.localStorage.length,
      text: document.body.textContent ?? "",
    }));
    expect(pageState.href).not.toContain("super-secret-link-token");
    expect(pageState.title).not.toContain("super-secret-link-token");
    expect(pageState.storage).toBe(0);
    expect(pageState.text).not.toContain("super-secret-link-token");
    const named = page.getByText(/This link connects the User/);
    await expect(named).toContainText("carol");
    await expect(named).toContainText("It works once.");
    await expect(named).toContainText(
      "If this User has a password, the password and two-factor codes stop working.",
    );
    await expect(named).not.toContainText("Group mapping");
    const providerButton = page.getByRole("button", { name: "Sign in with Keycloak" });
    await expect(providerButton).toBeFocused();
    // While the valid link is open, the password form sits behind its toggle.
    await expect(page.getByLabel("Username")).toHaveCount(0);
    await shot(page, "16-link-page");
    await page.getByRole("button", { name: "Sign in with a password instead" }).click();
    await expect(page.getByLabel("Username")).toBeVisible();
    await expect(page.getByLabel("Username")).toBeFocused();
    await expect(page.getByLabel("Password")).toBeVisible();
    await providerButton.click();
    await page.waitForURL("https://idp.example/**");
    expect(linkBodies).toEqual([{ token: "super-secret-link-token" }]);
    expect(startBodies).toEqual([{ next: "/", link: "super-secret-link-token" }]);
    expect(urls.join(" ")).not.toContain("super-secret-link-token");
    mocks.assertNoUnmocked();
  });

  test("a link pasted into an open login tab reloads into the link page and clears the address bar", async ({
    page,
    apiFailures,
  }) => {
    const linkBodies: unknown[] = [];
    const mocks = mockApi(page, apiFailures, [
      { match: /^\/api\/auth\/state$/, body: signedOut },
      {
        match: /^\/api\/auth\/link$/,
        method: "POST",
        onCall: (req) => linkBodies.push(req.postDataJSON()),
        body: { username: "carol" },
      },
    ]);
    await page.goto("/login");
    await expect(page.getByRole("heading", { name: "Sign in" })).toBeVisible();
    await expect(page.getByLabel("Username")).toBeVisible();
    await page.evaluate(() => {
      setTimeout(() => {
        window.location.hash = "#link=pasted-secret";
      }, 0);
    });
    const named = page.getByText(/This link connects the User/);
    await expect(named).toContainText("carol");
    await expect(page).toHaveURL(/\/login$/);
    expect(linkBodies).toEqual([{ token: "pasted-secret" }]);
    mocks.assertNoUnmocked();
  });

  test("a refused provider login names the reason and who can fix it; an unknown code stays general", async ({
    page,
    apiFailures,
  }) => {
    const mocks = mockApi(page, apiFailures, [{ match: /^\/api\/auth\/state$/, body: signedOut }]);
    await page.goto("/login?provider_error=disabled");
    const alert = page.getByRole("alert");
    await expect(alert).toContainText("This User is disabled. Ask an admin to enable the User.");
    await expect(alert).toBeFocused();
    await expect(page).toHaveURL(/\/login\?provider_error=disabled$/);
    await expect(page.getByLabel("Username")).not.toBeFocused();
    await shot(page, "17-provider-refusal");
    await page.goto("/login?provider_error=no_group_match");
    await expect(alert).toContainText(
      "None of your groups grants access to FlakeRadar. Ask an admin to add your group to the Group mapping.",
    );
    await expect(alert).toBeFocused();
    await expect(page).toHaveURL(/\/login\?provider_error=no_group_match$/);
    await page.goto("/login?provider_error=not-a-real-code");
    await expect(alert).toContainText("Provider login did not complete.");
    await expect(alert).toBeFocused();
    await expect(page).toHaveURL(/\/login\?provider_error=not-a-real-code$/);
    await expect(page.locator("body")).not.toContainText("not-a-real-code");
    mocks.assertNoUnmocked();
  });

  test("admin links a federated User: the URL shows once with its expiry, then replace and cancel work", async ({
    page,
    apiFailures,
  }) => {
    let linked = false;
    let links = 0;
    let cancels = 0;
    const ada = {
      ...defaultMe,
      created_at: "2026-06-01T00:00:00Z",
      created_by_name: "",
      last_login_at: null,
      last_provider_login_at: null,
      provider_groups: null,
      link_expires_at: null,
      second_factor_blocked: false,
      disabled_at: null,
    };
    const carol = {
      id: 2,
      username: "carol",
      access_level: "read",
      all_repos: false,
      repos: ["acme/web"],
      must_change_password: false,
      totp_enabled: false,
      second_factor_blocked: false,
      disabled_at: null,
      created_at: "2026-07-01T00:00:00Z",
      created_by_name: "ada",
      last_login_at: "2026-07-20T08:00:00Z",
      login_method: "federated",
      last_provider_login_at: "2026-07-20T08:00:00Z",
      provider_groups: ["team-a", "team-b"],
      link_expires_at: null,
    };
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/auth\/state$/,
        body: {
          setup_required: false,
          user: defaultMe,
          totp_available: true,
          captcha_available: true,
          provider,
          warnings: [],
        },
      },
      { match: /^\/api\/admin\/group-mappings$/, method: "GET", body: { rules: [] } },
      {
        match: /^\/api\/admin\/users$/,
        method: "GET",
        bodyFn: () => ({
          items: [ada, { ...carol, link_expires_at: linked ? "2026-07-29T12:00:00Z" : null }],
          total: 2,
        }),
      },
      {
        match: /^\/api\/admin\/users\/2\/link$/,
        method: "POST",
        bodyFn: () => {
          links++;
          linked = true;
          return {
            url: `http://127.0.0.1:4173/login#link=secret-${links}`,
            expires_at: "2026-07-29T12:00:00Z",
          };
        },
      },
      {
        match: /^\/api\/admin\/users\/2\/link$/,
        method: "DELETE",
        status: 204,
        onCall: () => {
          cancels++;
          linked = false;
        },
      },
    ]);
    await page.goto("/admin/users");
    const adaRow = page.getByRole("row").filter({ has: page.getByRole("cell", { name: /^ada/ }) });
    await expect(adaRow).toContainText("by —");
    await expect(page.getByText("Invalid Date")).toHaveCount(0);
    const row = page.getByRole("row").filter({ hasText: "carol" });
    await expect(row).toContainText("federated");
    await expect(row).toContainText("team-a, team-b");
    await expect(row).toContainText(formatWhen("2026-07-20T08:00:00Z"));
    await row.getByRole("button", { name: "Send link" }).click();
    const confirm = page.getByRole("dialog", { name: "Send link for carol" });
    await expect(confirm).toContainText("replaces the provider identity of carol");
    await confirm.getByRole("button", { name: "Create link" }).click();
    const dialog = page.getByRole("dialog", { name: "Single-use link for carol" });
    const firstUrl = "http://127.0.0.1:4173/login#link=secret-1";
    await expect(dialog).toContainText(firstUrl);
    await expect(dialog).toContainText("replaces the provider identity of carol");
    await expect(dialog).toContainText(`expires ${formatExpiry("2026-07-29T12:00:00Z")}`);
    await expect(dialog.getByRole("button", { name: "Copy link" })).toBeVisible();
    await shot(page, "18-admin-link-dialog");
    await dialog.getByRole("button", { name: "Done" }).click();
    await expect(dialog).toHaveCount(0);
    await expect(page.getByText(firstUrl)).toHaveCount(0);
    await expect(row.getByRole("button", { name: "Replace link" })).toBeFocused();
    await row.getByRole("button", { name: "Replace link" }).click();
    await page
      .getByRole("dialog", { name: "Replace link for carol" })
      .getByRole("button", { name: "Create link" })
      .click();
    const replaceDialog = page.getByRole("dialog", { name: "Single-use link for carol" });
    await expect(replaceDialog).toContainText("replaces the previous link");
    await replaceDialog.getByRole("button", { name: "Done" }).click();
    await expect(replaceDialog).toHaveCount(0);
    await row.getByRole("button", { name: "Cancel link" }).click();
    await expect(row.getByRole("button", { name: "Send link" })).toBeVisible();
    expect(links).toBe(2);
    expect(cancels).toBe(1);
    mocks.assertNoUnmocked();
  });

  test("admin sees the Local User conversion warning and the last local admin warning before a link exists", async ({
    page,
    apiFailures,
  }) => {
    let linkPosts = 0;
    const root = {
      id: 3,
      username: "root",
      access_level: "admin",
      all_repos: true,
      repos: [],
      must_change_password: false,
      totp_enabled: false,
      second_factor_blocked: false,
      disabled_at: null,
      created_at: "2026-06-01T00:00:00Z",
      created_by_name: "cli",
      last_login_at: null,
      login_method: "local",
      last_provider_login_at: null,
      provider_groups: null,
      link_expires_at: null,
    };
    const fedAdmin = {
      ...root,
      id: 4,
      username: "fed-admin",
      created_by_name: "ada",
      login_method: "federated",
      last_provider_login_at: "2026-07-20T08:00:00Z",
    };
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/auth\/state$/,
        body: {
          setup_required: false,
          user: defaultMe,
          totp_available: true,
          captcha_available: true,
          provider,
          warnings: [],
        },
      },
      { match: /^\/api\/admin\/group-mappings$/, method: "GET", body: { rules: [] } },
      {
        match: /^\/api\/admin\/users$/,
        method: "GET",
        body: { items: [root, fedAdmin], total: 2 },
      },
      {
        match: /^\/api\/admin\/users\/3\/link$/,
        method: "POST",
        onCall: () => {
          linkPosts++;
        },
        body: {
          url: "http://127.0.0.1:4173/login#link=local-root-1",
          expires_at: "2026-07-29T12:00:00Z",
        },
      },
    ]);
    await page.goto("/admin/users");
    const rootRow = page.getByRole("row").filter({ hasText: "root" });
    await rootRow.getByRole("button", { name: "Send link" }).click();
    const dialog = page.getByRole("dialog", { name: "Send link for root" });
    await expect(dialog).toContainText("converts root to a Federated User");
    await expect(dialog).toContainText("password, 2FA and recovery codes are removed");
    await expect(dialog).toContainText("sessions and MCP connections end");
    await expect(dialog).toContainText("root is the last active local admin");
    await expect(dialog).toContainText("The server refuses this link when it is used");
    expect(linkPosts).toBe(0);
    await shot(page, "19-local-link-warning");
    await dialog.getByRole("button", { name: "Create link" }).click();
    const linkDialog = page.getByRole("dialog", { name: "Single-use link for root" });
    await expect(linkDialog).toContainText("http://127.0.0.1:4173/login#link=local-root-1");
    expect(linkPosts).toBe(1);
    mocks.assertNoUnmocked();
  });

  test("two admin banners show together without overlap", async ({ page, apiFailures }) => {
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/auth\/state$/,
        body: {
          setup_required: false,
          user: defaultMe,
          totp_available: true,
          captcha_available: true,
          provider: null,
          warnings: [
            { code: "totp_key_unreadable", affected: 2 },
            { code: "no_local_admin", affected: 0 },
          ],
        },
      },
      ...dashboardMocks(),
    ]);
    await page.goto("/");
    const alerts = page.getByRole("alert");
    await expect(alerts).toHaveCount(2);
    await expect(alerts.nth(0)).toContainText("2FA secrets cannot be decrypted.");
    await expect(alerts.nth(1)).toContainText("No active local admin exists.");
    const first = await alerts.nth(0).boundingBox();
    const second = await alerts.nth(1).boundingBox();
    expect(second!.y).toBeGreaterThanOrEqual(first!.y + first!.height);
    expect(second!.x).toBeCloseTo(first!.x, 0);
    expect(second!.width).toBeCloseTo(first!.width, 0);
    await shot(page, "20-two-banners");
    mocks.assertNoUnmocked();
  });
});
test.describe("auth: Group mapping page (issue 432 PR 2)", () => {
  const provider = { button_label: "Sign in with Keycloak" };

  test("rules, add, edit, remove, preview counts, confirm warnings and the saved result", async ({
    page,
    apiFailures,
  }) => {
    let rules = [
      { group: "team-a", access_level: "read", all_repos: true, repos: [] },
      { group: "team-b", access_level: "write", all_repos: false, repos: ["acme/web"] },
    ];
    const previewBodies: unknown[] = [];
    const saveBodies: unknown[] = [];
    const preview = {
      gain: 2,
      lose: 1,
      change: 3,
      unknown_groups: 1,
      admins_local: 0,
      admins_after: 1,
      admins_unknown_groups: 1,
      actor_loses_access: true,
    };
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/auth\/state$/,
        body: {
          setup_required: false,
          user: defaultMe,
          totp_available: true,
          captcha_available: true,
          provider,
          warnings: [],
        },
      },
      {
        match: /^\/api\/admin\/group-mappings$/,
        method: "GET",
        bodyFn: () => ({ rules }),
      },
      {
        match: /^\/api\/admin\/group-mappings\/preview$/,
        method: "POST",
        onCall: (req) => previewBodies.push(req.postDataJSON()),
        body: preview,
      },
      {
        match: /^\/api\/admin\/group-mappings$/,
        method: "PUT",
        onCall: (req) => saveBodies.push(req.postDataJSON()),
        bodyFn: (url) => {
          void url;
          return {
            rules,
            gain: 4,
            lose: 5,
            change: 6,
            unknown_groups: 7,
          };
        },
      },
    ]);
    await page.goto("/admin/group-mappings");
    await expect(page.getByRole("heading", { name: "Group mapping" })).toBeVisible();
    await expect(
      page.getByRole("navigation", { name: "Admin pages" }).getByText("Group mapping"),
    ).toHaveAttribute("aria-current", "page");
    await expect(page.getByRole("row").filter({ hasText: "team-a" })).toBeVisible();
    await expect(page.getByRole("row").filter({ hasText: "team-b" })).toContainText("acme/web");
    await expect(page.getByRole("link", { name: "Users" })).toBeVisible();
    await expect(page.getByRole("button", { name: "Save", exact: true })).toBeDisabled();
    await expect(page.getByText("Unsaved changes")).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Save", exact: true })).toBeVisible();
    await shot(page, "21-group-mapping-rules");

    // Add a rule: the group name, a non-admin Repo list and Save rule.
    await page.getByRole("button", { name: "Add rule" }).click();
    const addDialog = page.getByRole("dialog", { name: "Add rule" });
    await addDialog.getByLabel("Group").fill("team-c");
    await expect(
      addDialog.getByText("Only the provider's administrators may change this group."),
    ).toBeVisible();
    await addDialog.getByLabel("Access level").selectOption("write");
    await addDialog.getByLabel("Repo name to add to the scope").fill("acme/api");
    await addDialog.getByRole("button", { name: "Add" }).click();
    await addDialog.getByRole("button", { name: "Save rule" }).click();
    await expect(page.getByRole("row").filter({ hasText: "team-c" })).toBeVisible();

    // Edit team-a to admin: the Repo list disappears and all Repos is forced.
    await page.getByRole("button", { name: "Edit rule for team-a" }).click();
    const editDialog = page.getByRole("dialog", { name: "Edit rule for team-a" });
    await editDialog.getByLabel("Access level").selectOption("admin");
    await expect(editDialog.getByText("An admin always has all Repos.")).toBeVisible();
    await editDialog.getByRole("button", { name: "Save rule" }).click();
    rules = [
      { group: "team-a", access_level: "admin", all_repos: true, repos: [] },
      { group: "team-b", access_level: "write", all_repos: false, repos: ["acme/web"] },
      { group: "team-c", access_level: "write", all_repos: false, repos: ["acme/api"] },
    ];
    await page.getByRole("button", { name: "Remove rule for team-b" }).click();
    await expect(page.getByRole("row").filter({ hasText: "team-b" })).toHaveCount(0);
    await expect(page.getByRole("row").filter({ hasText: "team-a" })).toContainText("admin");
    rules = rules.filter((rule) => rule.group !== "team-b");
    await expect.poll(() => previewBodies.length).toBeGreaterThan(0);
    expect(previewBodies.at(-1)).toEqual({ rules });
    await expect(page.getByText("Unsaved changes")).toBeVisible();
    await expect(page.getByText("2 Users gain access.")).toBeVisible();
    await expect(page.getByText("1 User loses access completely.")).toBeVisible();
    await expect(page.getByText("3 Users get less or different access.")).toBeVisible();
    await expect(
      page.getByText(
        "1 User has not signed in through the provider since groups were set up, or it sent none. They keep their access until their next login.",
      ),
    ).toBeVisible();
    await expect(
      page.getByText("Users with unknown groups keep their access until their next login."),
    ).toHaveCount(0);
    await expect(
      page.getByText("After this save, 1 admin can sign in: 0 local, 1 through the provider."),
    ).toBeVisible();
    await shot(page, "22-group-mapping-preview");

    await page.getByRole("button", { name: "Save", exact: true }).click();
    const dialog = page.getByRole("dialog", { name: "Save Group mapping" });
    const dialogLines = await dialog.locator("p").allTextContents();
    expect(dialogLines).toEqual([
      "This save ends your own session and MCP connections. You must sign in again through the provider.",
      "No local admin exists. When the provider is down or sends no groups, nobody can sign in as admin.",
      "1 admin has unknown groups and cannot sign in until the provider sends groups.",
      "1 User loses access completely: they are signed out, their MCP connections end, and they cannot sign in until a rule matches one of their groups.",
      "After this save, 1 admin can sign in: 0 local, 1 through the provider.",
    ]);
    expect(await dialog.locator("p").first().getAttribute("class")).toContain("border-critical/60");
    await shot(page, "23-group-mapping-confirm");
    await dialog.getByRole("button", { name: "Save changes" }).click();
    await expect.poll(() => saveBodies.length).toBe(1);
    expect(saveBodies[0]).toEqual({
      rules,
      expected: preview,
      expected_before: [
        { group: "team-a", access_level: "read", all_repos: true, repos: [] },
        { group: "team-b", access_level: "write", all_repos: false, repos: ["acme/web"] },
      ],
    });
    const saved = page.getByRole("status").filter({ hasText: "Group mapping saved." });
    await expect(saved).toContainText("Group mapping saved.");
    await expect(saved).toContainText("4 Users gain access.");
    await expect(saved).toContainText("5 Users lose access completely.");
    await expect(saved).toContainText("6 Users get less or different access.");
    await expect(saved).toContainText(
      "7 Users have not signed in through the provider since groups were set up, or it sent none. They keep their access until their next login.",
    );
    await expect(page.getByText("Unsaved changes")).toHaveCount(0);
    await shot(page, "24-group-mapping-saved");
    mocks.assertNoUnmocked();
  });

  test("an admin can make a rule with Sign-in only, no Repos", async ({ page, apiFailures }) => {
    const previewBodies: unknown[] = [];
    const mocks = mockApi(page, apiFailures, [
      { match: /^\/api\/auth\/state$/, body: { ...defaultAuthState, provider } },
      {
        match: /^\/api\/admin\/group-mappings$/,
        method: "GET",
        body: { rules: [] },
      },
      {
        match: /^\/api\/admin\/group-mappings\/preview$/,
        method: "POST",
        onCall: (req) => previewBodies.push(req.postDataJSON()),
        body: {
          gain: 0,
          lose: 0,
          change: 0,
          unknown_groups: 0,
          admins_local: 1,
          admins_after: 1,
          admins_unknown_groups: 0,
          actor_loses_access: false,
        },
      },
    ]);
    await page.goto("/admin/group-mappings");
    await page.getByRole("button", { name: "Add rule" }).click();
    const dialog = page.getByRole("dialog", { name: "Add rule" });
    await dialog.getByLabel("Group").fill("team-only");
    await expect(dialog.getByRole("button", { name: "Save rule" })).toBeDisabled();
    await dialog.getByLabel("Sign-in only, no Repos").check();
    await expect(dialog.getByRole("button", { name: "Save rule" })).toBeEnabled();
    await dialog.getByRole("button", { name: "Save rule" }).click();
    const row = page.getByRole("row").filter({ hasText: "team-only" });
    await expect(row).toContainText("Sign-in only, no Repos");
    expect(previewBodies.at(-1)).toEqual({
      rules: [{ group: "team-only", access_level: "read", all_repos: false, repos: [] }],
    });
    await row.getByRole("button", { name: "Edit rule for team-only" }).click();
    const edit = page.getByRole("dialog", { name: "Edit rule for team-only" });
    await expect(edit.getByLabel("Sign-in only, no Repos")).toBeChecked();
    await shot(page, "27-group-mapping-signin-only");
    await edit.getByRole("button", { name: "Cancel" }).click();
    mocks.assertNoUnmocked();
  });

  test("the page stays inside a phone-width viewport", async ({ page, apiFailures }) => {
    const mocks = mockApi(page, apiFailures, [
      { match: /^\/api\/auth\/state$/, body: { ...defaultAuthState, provider } },
      {
        match: /^\/api\/admin\/group-mappings$/,
        method: "GET",
        body: {
          rules: [
            {
              group: "a-very-long-provider-group-name-that-needs-to-wrap-on-a-phone",
              access_level: "write",
              all_repos: false,
              repos: ["acme/a-long-repository-name-for-the-scope-column"],
            },
          ],
        },
      },
      {
        match: /^\/api\/admin\/group-mappings\/preview$/,
        method: "POST",
        body: {
          gain: 1,
          lose: 2,
          change: 3,
          unknown_groups: 1,
          admins_local: 1,
          admins_after: 2,
          admins_unknown_groups: 1,
          actor_loses_access: false,
        },
      },
    ]);
    await page.setViewportSize({ width: 375, height: 720 });
    await page.goto("/admin/group-mappings");
    await expect(page.getByRole("heading", { name: "Group mapping" })).toBeVisible();
    await expect(page.getByText("1 User gains access.")).toBeVisible();
    await expect(page.getByRole("button", { name: "Add rule" })).toBeVisible();
    await expect(page.getByRole("button", { name: "Save", exact: true })).toBeVisible();
    const overflow = await page.evaluate(
      () => document.documentElement.scrollWidth - window.innerWidth,
    );
    expect(overflow).toBeLessThanOrEqual(0);
    await shot(page, "25-group-mapping-phone");
    mocks.assertNoUnmocked();
  });

  test("Users under rules: read-only federated access, hidden create fields and the delete warning", async ({
    page,
    apiFailures,
  }) => {
    const carol = {
      id: 2,
      username: "carol",
      access_level: "read",
      all_repos: false,
      repos: ["acme/web"],
      must_change_password: false,
      totp_enabled: false,
      second_factor_blocked: false,
      disabled_at: null,
      created_at: "2026-07-01T00:00:00Z",
      created_by_name: "identity provider",
      last_login_at: "2026-07-20T08:00:00Z",
      login_method: "federated",
      last_provider_login_at: "2026-07-20T08:00:00Z",
      provider_groups: ["team-a"],
      link_expires_at: null,
    };
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/auth\/state$/,
        body: { ...defaultAuthState, provider },
      },
      {
        match: /^\/api\/admin\/group-mappings$/,
        method: "GET",
        body: {
          rules: [{ group: "team-a", access_level: "read", all_repos: true, repos: [] }],
        },
      },
      { match: /^\/api\/admin\/users$/, method: "GET", body: { items: [carol], total: 1 } },
    ]);
    await page.goto("/admin/users");
    const row = page.getByRole("row").filter({ hasText: "carol" });
    await expect(row).toContainText("by identity provider");
    await expect(row.getByRole("link", { name: "Set by Group mapping" })).toHaveAttribute(
      "href",
      "/admin/group-mappings",
    );
    await row.getByRole("button", { name: "Edit" }).click();
    const edit = page.getByRole("dialog", { name: "Edit carol" });
    await expect(edit.getByRole("link", { name: "Set by Group mapping" })).toBeVisible();
    await expect(edit.getByRole("radio", { name: "read" })).toHaveCount(0);
    await expect(edit.getByRole("button", { name: "Save" })).toHaveCount(0);
    await edit.getByRole("button", { name: "Cancel" }).click();

    await page.getByRole("button", { name: "Create user" }).click();
    const create = page.getByRole("dialog", { name: "Create user" });
    await create.getByRole("radio", { name: "Federated User" }).check();
    await expect(create.getByText("Access level", { exact: true })).toHaveCount(0);
    await expect(create.getByText("Scope", { exact: true })).toHaveCount(0);
    await expect(create.getByText(/Group mapping sets a Federated User/)).toBeVisible();
    await create.getByRole("button", { name: "Cancel" }).click();

    await row.getByRole("button", { name: "Delete" }).click();
    const del = page.getByRole("dialog", { name: "Delete carol" });
    await expect(del).toContainText(
      "A deleted federated User is created again, with a new User ID, at their next login if the Group mapping allows it. Disable the User instead to keep the User ID.",
    );
    await shot(page, "26-users-group-mapping-delete");
    await del.getByRole("button", { name: "Cancel" }).click();

    await row.getByRole("button", { name: "Send link" }).click();
    const linkConfirm = page.getByRole("dialog", { name: "Send link for carol" });
    await expect(linkConfirm).toContainText(
      "When rules exist, the Group mapping then sets their Access level and Scope.",
    );
    await linkConfirm.getByRole("button", { name: "Cancel" }).click();
    mocks.assertNoUnmocked();
  });
});
