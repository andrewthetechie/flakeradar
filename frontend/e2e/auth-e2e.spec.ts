// The `e2e` project's sign-in and administration flows (issue 430), driven
// against the real binary. The file sorts before `e2e.spec.ts` so that it meets
// the install with no Users; it leaves the seeded data as it found it.
//
// Do not click the provider button here; see `keycloak-e2e.spec.ts`. The
// stopped-provider test needs an empty discovery cache and must run first.
//
// The steps build on each other. One admin context lives through the file, so
// the run stays well under the login limits.
//
// `E2E_SHOTS=<dir>` saves a screenshot after each step.
import { readFile } from "node:fs/promises";
import { expect, type Browser, type BrowserContext, type Page } from "@playwright/test";
import { ADMIN, ORIGIN, createAdmin, totp } from "./install";
import { test } from "./sharedFixture";

const SHOTS = process.env.E2E_SHOTS;
const patiently = expect.configure({ timeout: 45_000 });
const REPO = "demo/shop";
/** A Repo only the upload step writes, deleted by the last step. */
const UPLOADS = "acme/e2e";
const DASH = `/?repo=${REPO}`;
const PAT = { username: "pat", initial: "Initial-password-1!", password: "Pat-password-22!" };
const REPORT = `<testsuite name="s" tests="1"><testcase classname="a.b" name="uploads"/></testsuite>`;

// CI runs a debug binary, whose Argon2 takes seconds per password on a busy
// runner, so these waits are longer than the config's.
test.describe.configure({ mode: "serial", timeout: 180_000 });

let adminContext: BrowserContext;
let admin: Page;
let patSecret = "";
let recoveryCodes: string[] = [];
const broken: string[] = [];

/** A page of its own browser context, watched for script errors and 5xx. */
async function visitor(browser: Browser): Promise<Page> {
  const context = await browser.newContext({ baseURL: ORIGIN, acceptDownloads: true });
  const page = await context.newPage();
  page.on("pageerror", (error) => broken.push(`pageerror: ${error.message}`));
  page.on("response", (response) => {
    if (response.status() >= 500) broken.push(`${response.url()} -> ${response.status()}`);
  });
  return page;
}

async function shot(page: Page, name: string) {
  if (SHOTS) await page.screenshot({ path: `${SHOTS}/${name}.png`, fullPage: true });
}

async function signIn(page: Page, username: string, password: string) {
  await page.getByLabel("Username").fill(username);
  await page.getByLabel("Password", { exact: true }).fill(password);
  await page.getByRole("button", { name: "Sign in", exact: true }).click();
}

const userMenu = (page: Page, username: string) =>
  page.getByRole("button", { name: username, exact: true });

async function logOut(page: Page, username: string) {
  await userMenu(page, username).click();
  await page.getByRole("menuitem", { name: "Log out" }).click();
  await patiently(page.getByRole("heading", { name: "Sign in" })).toBeVisible();
}

async function changePassword(page: Page, from: string, to: string) {
  await page.getByLabel("Current password").fill(from);
  await page.getByLabel("New password", { exact: true }).fill(to);
  await page.getByLabel("Repeat new password").fill(to);
  await page.getByRole("button", { name: "Change password" }).click();
}

/** Creates a User on the Users page; an empty `repos` means all repos. */
async function createUser(username: string, level: "read" | "write", repos: string[] = []) {
  await admin.goto("/admin/users");
  await admin.getByRole("button", { name: "Create user" }).click();
  const dialog = admin.getByRole("dialog", { name: "Create user" });
  await dialog.getByLabel("Username").fill(username);
  await dialog.getByLabel("Initial password").fill(PAT.initial);
  await dialog.getByRole("radio", { name: level }).check();
  if (repos.length === 0) {
    // All repos is an explicit choice on a new User.
    await expect(dialog.getByRole("button", { name: "Save" })).toBeDisabled();
    await dialog.getByLabel("All repos").check();
  } else {
    for (const repo of repos) {
      await dialog.getByLabel("Repo name to add to the scope").fill(repo);
      await dialog.getByRole("button", { name: "Add" }).click();
    }
  }
  await expect(dialog.getByRole("button", { name: "Save" })).toBeEnabled();
  await dialog.getByRole("button", { name: "Save" }).click();
  await patiently(admin.getByRole("row").filter({ hasText: username })).toBeVisible();
}

/** Signs a new User in for the first time, through the forced password change. */
async function firstSignIn(page: Page, username: string) {
  await page.goto("/");
  await signIn(page, username, PAT.initial);
  await patiently(page.getByLabel("Repeat new password")).toBeVisible();
  await changePassword(page, PAT.initial, PAT.password);
  await patiently(userMenu(page, username)).toBeVisible();
}

const upload = (page: Page, secret: string) =>
  page.request.post(`/api/ingest?repo=${UPLOADS}&commit_sha=abc&project=default`, {
    headers: { "x-api-key": secret, "content-type": "application/xml" },
    data: REPORT,
  });

test.beforeAll(async ({ browser }) => {
  admin = await visitor(browser);
  adminContext = admin.context();
});

test.afterAll(async () => {
  await adminContext.close();
});

test.afterEach(() => {
  expect(broken.splice(0)).toEqual([]);
});

test("a fresh install shows only the first-run page until the CLI makes an admin", async () => {
  await admin.goto("/");
  await patiently(admin.getByRole("heading", { name: "Set up FlakeRadar" })).toBeVisible();
  await patiently(admin).toHaveURL(/\/setup$/);
  await shot(admin, "01-first-run");
  createAdmin();
  await admin.getByRole("link", { name: "Go to sign in" }).click();
  await shot(admin, "02-sign-in");
  await signIn(admin, ADMIN.username, ADMIN.password);
  await patiently(userMenu(admin, ADMIN.username)).toBeVisible();
  await shot(admin, "03-dashboard");
});

test("a User an admin creates must change their password first", async ({ browser }) => {
  await createUser(PAT.username, "write");
  await shot(admin, "04-users");
  const pat = await visitor(browser);
  await pat.goto("/");
  await signIn(pat, PAT.username, PAT.initial);
  await patiently(pat.getByLabel("Repeat new password")).toBeVisible();
  await shot(pat, "05-forced-password-change");
  await changePassword(pat, PAT.initial, PAT.password);
  await patiently(userMenu(pat, PAT.username)).toBeVisible();
  await pat.context().close();
});

test("2FA is set up once, then signs in with a code and with a recovery code", async ({
  browser,
}) => {
  const pat = await visitor(browser);
  await pat.goto("/account");
  await signIn(pat, PAT.username, PAT.password);
  const section = pat.getByRole("region", { name: "Two-factor authentication" });
  await section.getByLabel("Current password").fill(PAT.password);
  await section.getByRole("button", { name: "Set up 2FA" }).click();
  const qr = section.getByRole("img", { name: /QR code/ });
  await patiently(qr).toBeVisible();
  const qrSrc = await qr.getAttribute("src");
  expect(qrSrc?.startsWith("blob:")).toBe(true);
  expect(qrSrc).not.toContain("data:");
  patSecret = ((await section.locator("code").textContent()) ?? "").replace(/[^A-Z2-7]/g, "");
  await shot(pat, "06-2fa-setup");
  await section.getByLabel("Code from the app").fill(totp(patSecret));
  await section.getByRole("button", { name: "Confirm" }).click();
  await patiently(section.getByRole("heading", { name: "Recovery codes" })).toBeVisible();
  await patiently(section.getByText(/other sessions and MCP clients have ended/i)).toBeVisible();
  recoveryCodes = (await section.locator("pre > div").allTextContents()).map((code) =>
    code.replace(/[^a-z0-9-]/g, ""),
  );
  expect(recoveryCodes).toHaveLength(10);
  const downloadHref = await section.getByRole("link", { name: "Download" }).getAttribute("href");
  expect(downloadHref?.startsWith("blob:")).toBe(true);
  expect(downloadHref).not.toContain("data:");
  await section.getByRole("button", { name: "I saved my codes" }).click();
  await logOut(pat, PAT.username);

  await signIn(pat, PAT.username, PAT.password);
  await patiently(pat.getByRole("heading", { name: "Two-factor authentication" })).toBeVisible();
  await shot(pat, "07-second-step");
  // A code works once, and confirming used the current one.
  await pat.getByLabel("Authenticator code").fill(totp(patSecret, 1));
  await pat.getByRole("button", { name: "Verify" }).click();
  await patiently(userMenu(pat, PAT.username)).toBeVisible();
  await logOut(pat, PAT.username);

  await signIn(pat, PAT.username, PAT.password);
  await pat.getByLabel("Use a recovery code instead").check();
  await pat.getByLabel("Recovery code", { exact: true }).fill(recoveryCodes[0]);
  await pat.getByRole("button", { name: "Verify" }).click();
  await patiently(userMenu(pat, PAT.username)).toBeVisible();
  await pat.context().close();
});

test("the Users page resets 2FA, disables and enables", async () => {
  await admin.goto("/admin/users");
  const row = admin.getByRole("row").filter({ hasText: PAT.username });
  await row.getByRole("button", { name: "Reset 2FA" }).click();
  await admin.getByRole("dialog").getByRole("button", { name: "Reset 2FA" }).click();
  await patiently(row.getByRole("button", { name: "Reset 2FA" })).toHaveCount(0);
  await row.getByRole("button", { name: "Disable" }).click();
  await admin.getByRole("dialog").getByRole("button", { name: "Disable" }).click();
  await patiently(row).toContainText("disabled");
  await shot(admin, "08-user-disabled");
  await row.getByRole("button", { name: "Enable" }).click();
  await admin.getByRole("dialog").getByRole("button", { name: "Enable" }).click();
  await patiently(row).toContainText("active");
});

test("an API token is created, uploads, rotates and is revoked", async () => {
  await admin.goto("/admin/tokens");
  await admin.getByRole("button", { name: "Create token" }).click();
  const dialog = admin.getByRole("dialog", { name: "Create token" });
  await dialog.getByLabel("Name", { exact: true }).fill("ci");
  await expect(dialog.getByRole("radio", { name: "read" })).toBeChecked();
  await expect(dialog.getByRole("button", { name: "Create token" })).toBeDisabled();
  await dialog.getByRole("radio", { name: "write" }).check();
  await dialog.getByLabel("All repos").check();
  await dialog.getByRole("button", { name: "Create token" }).click();
  const issued = admin.getByRole("group", { name: "Secret for “ci”" });
  const shown = async () => ((await issued.locator("pre").textContent()) ?? "").trim();
  const first = (await shown()).replace(/\u200b/g, "");
  await shot(admin, "09-token-secret");
  expect((await upload(admin, first)).ok()).toBe(true);
  await issued.getByRole("button", { name: "I stored the secret" }).click();

  const row = admin.getByRole("row").filter({ hasText: "ci" });
  await row.getByRole("button", { name: "Rotate" }).click();
  await admin.getByRole("dialog").getByRole("button", { name: "Rotate" }).click();
  await patiently(issued).toBeVisible();
  const second = (await shown()).replace(/\u200b/g, "");
  expect(second).not.toBe(first);
  expect((await upload(admin, second)).ok()).toBe(true);
  await issued.getByRole("button", { name: "I stored the secret" }).click();

  await row.getByRole("button", { name: "Revoke" }).click();
  await admin.getByRole("dialog").getByRole("button", { name: "Revoke token" }).click();
  await patiently(row).toContainText("revoked");
  await shot(admin, "10-token-revoked");
  expect((await upload(admin, first)).status()).toBe(401);
  expect((await upload(admin, second)).status()).toBe(401);
});

test("the audit log lists what happened and downloads as CSV", async () => {
  await admin.goto("/admin/audit");
  await patiently(admin.getByRole("row").filter({ hasText: "token.revoke" })).toBeVisible();
  await shot(admin, "11-audit");
  const download = admin.waitForEvent("download");
  await admin.getByRole("link", { name: "Download CSV" }).click();
  const csv = await readFile(await (await download).path(), "utf8");
  expect(csv).toContain("token.create");
  expect(csv).toContain("totp.recovery_used");
});

test("a read-only User has no write controls and no admin pages", async ({ browser }) => {
  await createUser("rob", "read");
  const rob = await visitor(browser);
  await firstSignIn(rob, "rob");
  await rob.goto(DASH);
  await patiently(rob.getByRole("row").filter({ hasText: "test_checkout" }).first()).toBeVisible();
  await patiently(rob.getByRole("button", { name: /quarantine/i })).toHaveCount(0);
  await shot(rob, "12-read-only");
  await rob.goto("/admin/users");
  await patiently(rob.getByRole("button", { name: "Create user" })).toHaveCount(0);
  await rob.context().close();
});

test("a limited Scope shows only its Repo", async ({ browser }) => {
  await createUser("lee", "read", [REPO]);
  const lee = await visitor(browser);
  await firstSignIn(lee, "lee");
  const repos = await (await lee.request.get("/api/repos")).json();
  expect(repos.map((repo: { name: string }) => repo.name)).toEqual([REPO]);
  // A Repo outside the Scope reads like one that does not exist.
  const hidden = await lee.request.get(`/api/tests?repo=${UPLOADS}&include_stable=true`);
  expect(await hidden.json()).toMatchObject({ items: [], total: 0 });
  await lee.goto(DASH);
  await patiently(lee.getByRole("row").filter({ hasText: "test_checkout" }).first()).toBeVisible();
  await shot(lee, "13-limited-scope");
  await lee.context().close();
});

test("signing in returns to a deep link, and logging out ends the session", async ({ browser }) => {
  const rob = await visitor(browser);
  const target = `${DASH}&view=jobs`;
  await rob.goto(target);
  await patiently(rob).toHaveURL(/\/login\?next=/);
  await signIn(rob, "rob", PAT.password);
  await patiently(userMenu(rob, "rob")).toBeVisible();
  expect(new URL(rob.url()).pathname + new URL(rob.url()).search).toBe(target);
  await shot(rob, "14-deep-link");
  await logOut(rob, "rob");
  await shot(rob, "15-logged-out");
  const state = await (await rob.request.get("/api/auth/state")).json();
  expect(state.user).toBeNull();
  await rob.goto("/account");
  await patiently(rob).toHaveURL(/\/login\?next=/);
  await rob.context().close();
});

test("the uploaded Repo is deleted again", async () => {
  const reply = await admin.request.delete(`/api/repos?repo=${encodeURIComponent(UPLOADS)}`, {
    headers: { origin: ORIGIN },
  });
  expect(reply.ok()).toBe(true);
});
