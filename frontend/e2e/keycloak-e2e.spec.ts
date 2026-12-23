// The `e2e` project's provider login flows against a real Keycloak container
// and the real FlakeRadar binary. Keycloak is pinned by digest in
// `start-mock-install.mjs`, which also imports the realm fixture and starts the
// server with the OIDC settings. The tests share one install and change the
// provider user's group, so they run in order.
import { execFileSync } from "node:child_process";
import { expect, type BrowserContext, type Page } from "@playwright/test";
import { ADMIN, ORIGIN, signInAsAdmin } from "./install";
import { test } from "./sharedFixture";

const KEYCLOAK_PORT = Number(process.env.E2E_KEYCLOAK_PORT ?? 18080);
const KEYCLOAK = `http://localhost:${KEYCLOAK_PORT}`;
const KEYCLOAK_ORIGIN = new URL(KEYCLOAK).origin;
const KEYCLOAK_CONTAINER = process.env.E2E_KEYCLOAK_CONTAINER ?? "fr432-keycloak";
const KEYCLOAK_ADMIN_PASSWORD =
  process.env.E2E_KEYCLOAK_ADMIN_PASSWORD ?? "Keycloak-admin-1!";
const REALM = "flakeradar";
const PROVIDER_PASSWORD = "Keycloak-password-1!";
const PROVIDER_BUTTON = "Sign in with Keycloak";
const RULES = [
  { group: "team-a", access_level: "write", all_repos: true, repos: [] },
  { group: "team-b", access_level: "read", all_repos: true, repos: [] },
];

const patiently = expect.configure({ timeout: 45_000 });
test.describe.configure({ mode: "serial", timeout: 180_000 });

let adminContext: BrowserContext;

async function keycloakAdminToken(): Promise<string> {
  const reply = await fetch(`${KEYCLOAK}/realms/master/protocol/openid-connect/token`, {
    method: "POST",
    headers: { "content-type": "application/x-www-form-urlencoded" },
    body: new URLSearchParams({
      grant_type: "password",
      client_id: "admin-cli",
      username: "admin",
      password: KEYCLOAK_ADMIN_PASSWORD,
    }),
  });
  if (!reply.ok) throw new Error(`Keycloak admin token -> ${reply.status}`);
  const body = (await reply.json()) as { access_token: string };
  return body.access_token;
}

async function keycloakAdmin(
  token: string,
  path: string,
  init: { method?: string; body?: unknown } = {},
): Promise<unknown> {
  const reply = await fetch(`${KEYCLOAK}/admin/realms/${REALM}${path}`, {
    method: init.method ?? "GET",
    headers: {
      authorization: `Bearer ${token}`,
      ...(init.body === undefined ? {} : { "content-type": "application/json" }),
    },
    body: init.body === undefined ? undefined : JSON.stringify(init.body),
  });
  if (!reply.ok) throw new Error(`${init.method ?? "GET"} ${path} -> ${reply.status}`);
  const text = await reply.text();
  return text === "" ? undefined : JSON.parse(text);
}

async function keycloakUser(token: string, username: string): Promise<{ id: string }> {
  const users = (await keycloakAdmin(
    token,
    `/users?username=${encodeURIComponent(username)}&exact=true`,
  )) as { id: string; username: string }[];
  const found = users.find((user) => user.username === username);
  if (!found) throw new Error(`Keycloak user ${username} not found`);
  return found;
}

async function moveProviderUser(token: string, username: string, groupName: string) {
  const user = await keycloakUser(token, username);
  const current = (await keycloakAdmin(token, `/users/${user.id}/groups`)) as {
    id: string;
    name: string;
  }[];
  for (const group of current) {
    await keycloakAdmin(token, `/users/${user.id}/groups/${group.id}`, { method: "DELETE" });
  }
  const groups = (await keycloakAdmin(token, "/groups")) as { id: string; name: string }[];
  const target = groups.find((group) => group.name === groupName);
  if (!target) throw new Error(`Keycloak group ${groupName} not found`);
  await keycloakAdmin(token, `/users/${user.id}/groups/${target.id}`, { method: "PUT" });
}

async function setProviderUserEnabled(token: string, username: string, enabled: boolean) {
  const user = await keycloakUser(token, username);
  await keycloakAdmin(token, `/users/${user.id}`, { method: "PUT", body: { enabled } });
}

async function keycloakRunning(): Promise<boolean> {
  try {
    const reply = await fetch(`${KEYCLOAK}/realms/${REALM}/.well-known/openid-configuration`);
    if (!reply.ok) return false;
    const metadata = (await reply.json()) as { issuer?: string };
    return metadata.issuer === `${KEYCLOAK}/realms/${REALM}`;
  } catch {
    return false;
  }
}

async function waitForKeycloak() {
  await expect.poll(keycloakRunning, { timeout: 60_000 }).toBe(true);
}

async function stateOf(context: BrowserContext) {
  const reply = await context.request.get(`${ORIGIN}/api/auth/state`);
  expect(reply.ok()).toBe(true);
  return (await reply.json()) as {
    user: {
      id: number;
      username: string;
      access_level: string;
      all_repos: boolean;
      login_method: string;
    } | null;
  };
}

/**
 * Signs in at FlakeRadar's provider button. Keycloak may show its login form,
 * or return straight to FlakeRadar when its own session is still open.
 */
async function providerLogin(page: Page, username: string): Promise<void> {
  await page.getByRole("button", { name: PROVIDER_BUTTON }).click();
  await page.waitForFunction(
    ({ keycloakOrigin, origin }) => {
      if (location.origin === keycloakOrigin) return true;
      return (
        location.origin === origin &&
        (location.pathname !== "/login" || location.search.includes("provider_error"))
      );
    },
    { keycloakOrigin: KEYCLOAK_ORIGIN, origin: ORIGIN },
    { timeout: 15_000 },
  );
  if (new URL(page.url()).origin === KEYCLOAK_ORIGIN) {
    await page.locator("#username").fill(username);
    await page.locator("#password").fill(PROVIDER_PASSWORD);
    await page.getByRole("button", { name: /^Sign In$/i }).click();
    await page.waitForFunction(
      ({ origin }) => location.origin === origin,
      { origin: ORIGIN },
      { timeout: 15_000 },
    );
  }
  await page.waitForLoadState("networkidle");
}

async function createCarolLink(): Promise<{ id: number; url: string }> {
  const created = await adminContext.request.post(`${ORIGIN}/api/admin/users`, {
    headers: { origin: ORIGIN },
    data: {
      username: "kc-carol",
      password: "Carol-password-1!",
      access_level: "read",
      all_repos: true,
      repos: [],
    },
  });
  expect(created.status()).toBe(201);
  const user = (await created.json()) as { id: number };
  const linked = await adminContext.request.post(`${ORIGIN}/api/admin/users/${user.id}/link`, {
    headers: { origin: ORIGIN },
  });
  expect(linked.ok()).toBe(true);
  const body = (await linked.json()) as { url: string };
  return { id: user.id, url: body.url };
}

test.beforeAll(async ({ browser }) => {
  adminContext = await browser.newContext({ baseURL: ORIGIN });
  await signInAsAdmin(adminContext);
  const listed = await adminContext.request.get(`${ORIGIN}/api/admin/group-mappings`);
  expect(listed.ok()).toBe(true);
  const before = ((await listed.json()) as { rules: unknown[] }).rules;
  const preview = await adminContext.request.post(`${ORIGIN}/api/admin/group-mappings/preview`, {
    headers: { origin: ORIGIN },
    data: { rules: RULES },
  });
  expect(preview.ok()).toBe(true);
  const expected = await preview.json();
  const saved = await adminContext.request.put(`${ORIGIN}/api/admin/group-mappings`, {
    headers: { origin: ORIGIN },
    data: { rules: RULES, expected, expected_before: before },
  });
  expect(saved.ok()).toBe(true);
});

test.afterAll(async () => {
  await adminContext.close();
});

test("a stopped provider shows an error while password login still works", async ({
  browser,
}) => {
  const context = await browser.newContext({ baseURL: ORIGIN });
  const page = await context.newPage();
  try {
    await page.goto("/login");
    await patiently(page.getByRole("button", { name: PROVIDER_BUTTON })).toBeVisible();
    execFileSync("docker", ["stop", KEYCLOAK_CONTAINER]);
    await expect.poll(keycloakRunning, { timeout: 30_000 }).toBe(false);

    await page.getByRole("button", { name: PROVIDER_BUTTON }).click();
    const alert = page.getByRole("alert");
    await patiently(alert).toContainText("FlakeRadar could not reach the identity provider.");
    await expect(alert).toContainText("sign in with your password.");

    await page.getByLabel("Username").fill(ADMIN.username);
    await page.getByLabel("Password", { exact: true }).fill(ADMIN.password);
    await page.getByRole("button", { name: "Sign in", exact: true }).click();
    await patiently(page.getByRole("button", { name: ADMIN.username, exact: true })).toBeVisible();
  } finally {
    try {
      execFileSync("docker", ["start", KEYCLOAK_CONTAINER]);
    } catch {
      // The test setup owns the container; keycloakRunning reports a missing one.
    }
    await waitForKeycloak();
    await context.close();
  }
});

test("a first login with a matching group creates the User and returns to the linked page", async ({
  browser,
}) => {
  const context = await browser.newContext({ baseURL: ORIGIN });
  const page = await context.newPage();
  const target = "/?repo=demo%2Fshop&view=jobs";
  await page.goto(target);
  await patiently(page).toHaveURL(/\/login\?next=/);
  await providerLogin(page, "alice");
  expect(new URL(page.url()).pathname + new URL(page.url()).search).toBe(target);
  expect((await stateOf(context)).user).toMatchObject({
    username: "alice",
    access_level: "write",
    all_repos: true,
    login_method: "federated",
  });
  await patiently(page.getByRole("button", { name: "alice", exact: true })).toBeVisible();
  await context.close();
});

test("a group with no matching rule is refused and creates no User", async ({ browser }) => {
  const context = await browser.newContext({ baseURL: ORIGIN });
  const page = await context.newPage();
  await page.goto("/login");
  await providerLogin(page, "nobody");
  await patiently(page).toHaveURL(/\/login\?provider_error=no_group_match$/);
  await expect(page.getByRole("alert")).toContainText(
    "None of your groups grants access to FlakeRadar. Ask an admin to add your group to the Group mapping.",
  );
  expect((await stateOf(context)).user).toBeNull();
  const users = (await (
    await adminContext.request.get(`${ORIGIN}/api/admin/users?page_size=100`)
  ).json()) as { items: { username: string }[] };
  expect(users.items.map((user) => user.username)).not.toContain("nobody");
  await context.close();
});

test("a changed provider group applies on the next login", async ({ browser }) => {
  const token = await keycloakAdminToken();
  await moveProviderUser(token, "alice", "team-b");
  const context = await browser.newContext({ baseURL: ORIGIN });
  const page = await context.newPage();
  await page.goto("/login");
  await providerLogin(page, "alice");
  expect((await stateOf(context)).user).toMatchObject({
    username: "alice",
    access_level: "read",
    all_repos: true,
    login_method: "federated",
  });
  const users = (await (
    await adminContext.request.get(`${ORIGIN}/api/admin/users?page_size=100`)
  ).json()) as { items: { username: string; provider_groups: string[] | null }[] };
  const alice = users.items.find((user) => user.username === "alice");
  expect(alice?.provider_groups).toEqual(["team-b"]);
  await context.close();
});

test("a single-use link to a present User converts that User and keeps the secret out of later URLs", async ({
  browser,
}) => {
  const { id, url } = await createCarolLink();
  const secret = new URL(url).searchParams.get("link") ?? "";
  expect(secret).not.toBe("");
  const context = await browser.newContext({ baseURL: ORIGIN });
  const page = await context.newPage();
  const requests: string[] = [];
  page.on("request", (request) => requests.push(request.url()));
  await page.goto(url);
  await patiently(page).toHaveURL(/\/login$/);
  const note = page.getByText(/This link connects the User/);
  await expect(note).toContainText("kc-carol");
  await expect(note).toContainText("It works once.");
  await providerLogin(page, "bob");
  expect((await stateOf(context)).user).toMatchObject({
    id,
    username: "kc-carol",
    access_level: "read",
    all_repos: true,
    login_method: "federated",
  });
  expect(requests.slice(1).filter((requestUrl) => requestUrl.includes(secret))).toEqual([]);
  await context.close();

  const second = await browser.newContext({ baseURL: ORIGIN });
  const preview = await second.request.post(`${ORIGIN}/api/auth/link`, {
    headers: { origin: ORIGIN },
    data: { token: secret },
  });
  expect(preview.status()).toBe(404);
  await second.close();
});

test("a federated User logs out with the provider note and signs in again through the provider", async ({
  browser,
}) => {
  const context = await browser.newContext({ baseURL: ORIGIN });
  const page = await context.newPage();
  await page.goto("/login");
  await providerLogin(page, "alice");
  await patiently(page.getByRole("button", { name: "alice", exact: true })).toBeVisible();
  await page.getByRole("button", { name: "alice", exact: true }).click();
  await page.getByRole("menuitem", { name: "Log out" }).click();
  await patiently(page).toHaveURL(/\/login$/);
  const note = page.getByRole("status").filter({ hasText: "You signed out of FlakeRadar." });
  await expect(note).toContainText("Your session at the identity provider may still be open.");
  expect((await stateOf(context)).user).toBeNull();

  await providerLogin(page, "alice");
  expect((await stateOf(context)).user).toMatchObject({
    username: "alice",
    access_level: "read",
    login_method: "federated",
  });
  await patiently(page.getByRole("button", { name: "alice", exact: true })).toBeVisible();
  await context.close();
});

test("a callback with a wrong issuer is refused", async ({ browser }) => {
  const context = await browser.newContext({ baseURL: ORIGIN });
  const page = await context.newPage();
  await page.route(/login-actions\/authenticate/, async (route) => {
    const response = await route.fetch({ maxRedirects: 0 });
    const headers = { ...response.headers() };
    const location = new URL(headers.location ?? "");
    location.searchParams.set("iss", "http://wrong-issuer.example/realms/flakeradar");
    headers.location = location.toString();
    await route.fulfill({ status: response.status(), headers, body: await response.body() });
  });
  await page.goto("/login");
  await page.getByRole("button", { name: PROVIDER_BUTTON }).click();
  await page.waitForFunction(
    ({ keycloakOrigin }) => location.origin === keycloakOrigin,
    { keycloakOrigin: KEYCLOAK_ORIGIN },
    { timeout: 15_000 },
  );
  await page.locator("#username").fill("alice");
  await page.locator("#password").fill(PROVIDER_PASSWORD);
  await page.getByRole("button", { name: /^Sign In$/i }).click();
  await page.waitForFunction(
    ({ origin }) => location.origin === origin,
    { origin: ORIGIN },
    { timeout: 15_000 },
  );
  await patiently(page).toHaveURL(/\/login\?provider_error=provider_failed$/);
  await expect(page.getByRole("alert")).toContainText(
    "FlakeRadar could not accept the identity provider's answer.",
  );
  expect((await stateOf(context)).user).toBeNull();
  await context.close();
});

test("a person disabled at the provider cannot sign in", async ({ browser }) => {
  const token = await keycloakAdminToken();
  await setProviderUserEnabled(token, "alice", false);
  const context = await browser.newContext({ baseURL: ORIGIN });
  const page = await context.newPage();
  try {
    await page.goto("/login");
    await page.getByRole("button", { name: PROVIDER_BUTTON }).click();
    await page.waitForFunction(
      ({ keycloakOrigin }) => location.origin === keycloakOrigin,
      { keycloakOrigin: KEYCLOAK_ORIGIN },
      { timeout: 15_000 },
    );
    await page.locator("#username").fill("alice");
    await page.locator("#password").fill(PROVIDER_PASSWORD);
    await page.getByRole("button", { name: /^Sign In$/i }).click();
    await expect(page.locator("body")).toContainText("Account is disabled");
    expect(new URL(page.url()).origin).toBe(KEYCLOAK_ORIGIN);
    expect((await stateOf(context)).user).toBeNull();
  } finally {
    await setProviderUserEnabled(token, "alice", true);
    await context.close();
  }
});
