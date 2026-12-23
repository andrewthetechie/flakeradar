// MCP sign-in (issue 430), end to end against the real binary. A scripted MCP
// client discovers the server from a 401, registers, and takes the callback on a
// loopback port, while the browser signs in and decides on the approval page.
//
// Each test registers a client of its own name, so the grants do not mix.
import { createHash, randomBytes } from "node:crypto";
import { createServer, type Server } from "node:http";
import type { AddressInfo } from "node:net";
import { expect, type Page } from "@playwright/test";
import { ADMIN, ORIGIN, signInAsAdmin } from "./install";
import { test } from "./sharedFixture";

const PROTOCOL = "2026-07-28";
const patiently = expect.configure({ timeout: 45_000 });

// CI runs a debug binary, whose Argon2 takes seconds per password.
test.describe.configure({ mode: "serial", timeout: 180_000 });

interface Reply {
  status: number;
  text: string;
}

/** The loopback listener a native MCP client opens for its redirect. */
class Callback {
  private constructor(
    private readonly server: Server,
    readonly uri: string,
    private readonly seen: URL[],
  ) {}

  static async listen(): Promise<Callback> {
    const seen: URL[] = [];
    const server = createServer((request, response) => {
      const url = new URL(request.url ?? "/", "http://127.0.0.1");
      if (url.pathname === "/callback") seen.push(url);
      response.writeHead(200, { "content-type": "text/html" });
      response.end('<!doctype html><link rel="icon" href="data:,"><p>Back in the client.</p>');
    });
    await new Promise<void>((done) => server.listen(0, "127.0.0.1", done));
    const { port } = server.address() as AddressInfo;
    return new Callback(server, `http://127.0.0.1:${port}/callback`, seen);
  }

  async answer(): Promise<URLSearchParams> {
    await expect.poll(() => this.seen.length, { timeout: 45_000 }).toBeGreaterThan(0);
    return this.seen[0].searchParams;
  }

  /** How many callbacks the browser reached (0 proves nothing was approved). */
  get hits(): number {
    return this.seen.length;
  }

  close(): void {
    this.server.closeAllConnections();
    this.server.close();
  }
}

/** One JSON-RPC request to `/mcp/`. */
async function mcp(token: string | null, method: string, params: object = {}): Promise<Response> {
  const name = (params as { name?: string }).name;
  return fetch(`${ORIGIN}/mcp/`, {
    method: "POST",
    headers: {
      "content-type": "application/json",
      accept: "application/json, text/event-stream",
      "mcp-protocol-version": PROTOCOL,
      "mcp-method": method,
      ...(name ? { "mcp-name": name } : {}),
      ...(token ? { authorization: `Bearer ${token}` } : {}),
    },
    body: JSON.stringify({
      jsonrpc: "2.0",
      id: 1,
      method,
      params: {
        ...params,
        _meta: {
          "io.modelcontextprotocol/protocolVersion": PROTOCOL,
          "io.modelcontextprotocol/clientCapabilities": {},
        },
      },
    }),
  });
}

async function tool(token: string, name: string, args: object = {}): Promise<Reply> {
  const reply = await mcp(token, "tools/call", { name, arguments: args });
  return { status: reply.status, text: await reply.text() };
}

/** Finds the server from the refusal and registers, as an MCP client does. */
async function startSignIn(clientName: string, callback: Callback) {
  const refused = await mcp(null, "tools/list");
  expect(refused.status).toBe(401);
  const challenge = refused.headers.get("www-authenticate") ?? "";
  const metadataUrl = /resource_metadata="([^"]+)"/.exec(challenge)?.[1] ?? "";
  const resource = await (await fetch(metadataUrl)).json();
  const server = await (
    await fetch(`${resource.authorization_servers[0]}/.well-known/oauth-authorization-server`)
  ).json();

  const registered = await fetch(server.registration_endpoint, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ client_name: clientName, redirect_uris: [callback.uri] }),
  });
  expect(registered.status).toBe(201);
  const { client_id: clientId } = await registered.json();

  const verifier = randomBytes(32).toString("base64url");
  const state = randomBytes(16).toString("base64url");
  const authorize = new URL(server.authorization_endpoint);
  authorize.search = new URLSearchParams({
    response_type: "code",
    client_id: clientId,
    redirect_uri: callback.uri,
    code_challenge: createHash("sha256").update(verifier).digest("base64url"),
    code_challenge_method: "S256",
    state,
    resource: resource.resource,
  }).toString();

  const exchange = async (code: string): Promise<string> => {
    const reply = await fetch(server.token_endpoint, {
      method: "POST",
      body: new URLSearchParams({
        grant_type: "authorization_code",
        code,
        client_id: clientId,
        redirect_uri: callback.uri,
        code_verifier: verifier,
        resource: resource.resource,
      }),
    });
    expect(reply.status).toBe(200);
    return (await reply.json()).access_token;
  };
  return { authorizeUrl: authorize.href, state, exchange };
}

/** Opens the client's authorization URL and signs in on the way to the page. */
async function openApproval(page: Page, url: string, clientName: string) {
  await page.goto(url);
  await page.getByLabel("Username").fill(ADMIN.username);
  await page.getByLabel("Password", { exact: true }).fill(ADMIN.password);
  await page.getByRole("button", { name: "Sign in", exact: true }).click();
  await patiently(page.getByRole("heading", { name: clientName })).toBeVisible();
}

/** Arms the deliberate approval guard with a real pointer move inside the page. */
async function armDecision(page: Page, name = "Approve") {
  await page.mouse.move(20, 20);
  await patiently(page.getByRole("button", { name })).toBeEnabled();
}

/** Signs a client in through the browser and answers its access token. */
async function connect(page: Page, clientName: string, readOnly: boolean): Promise<string> {
  const callback = await Callback.listen();
  try {
    const client = await startSignIn(clientName, callback);
    await openApproval(page, client.authorizeUrl, clientName);
    // Read only is selected by default; Full access is the explicit choice.
    if (!readOnly) await page.getByRole("radio", { name: /Full access/ }).check();
    await armDecision(page);
    await page.getByRole("button", { name: "Approve" }).click();
    const answer = await callback.answer();
    // The callback has the answer before the browser finishes the redirect, and
    // a navigation started in between is interrupted by it.
    await page.waitForURL((url) => url.href.startsWith(callback.uri));
    expect(answer.get("state")).toBe(client.state);
    expect(answer.get("iss")).toBe(ORIGIN);
    return await client.exchange(answer.get("code") ?? "");
  } finally {
    callback.close();
  }
}

// The first admin: a run of this file alone starts from an install with no Users.
test.beforeAll(async ({ browser }) => {
  const context = await browser.newContext();
  await signInAsAdmin(context);
  await context.close();
});

test("a client signs in, calls a tool, and is refused once the User disconnects it", async ({
  page,
}) => {
  const token = await connect(page, "Scripted agent", false);
  const listed = await tool(token, "list_repos");
  expect(listed.status).toBe(200);
  expect(listed.text).toContain("demo/shop");

  await page.goto("/account");
  const section = page.getByRole("region", { name: "MCP clients" });
  const row = section.getByRole("row").filter({ hasText: "Scripted agent" });
  await patiently(row).toContainText("read + write");
  await row.getByRole("button", { name: "Disconnect Scripted agent" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "Disconnect" }).click();
  await patiently(row).toHaveCount(0);

  expect((await tool(token, "list_repos")).status).toBe(401);
});

test("a denied client gets access_denied and no code", async ({ page }) => {
  const callback = await Callback.listen();
  try {
    const client = await startSignIn("Denied agent", callback);
    await openApproval(page, client.authorizeUrl, "Denied agent");
    await armDecision(page, "Deny");
    await page.getByRole("button", { name: "Deny" }).click();
    const answer = await callback.answer();
    // The callback has the answer before the browser finishes the redirect, and
    // a navigation started in between is interrupted by it.
    await page.waitForURL((url) => url.href.startsWith(callback.uri));
    expect(answer.get("error")).toBe("access_denied");
    expect(answer.get("state")).toBe(client.state);
    expect(answer.get("code")).toBeNull();
  } finally {
    callback.close();
  }
  await page.goto("/account");
  const section = page.getByRole("region", { name: "MCP clients" });
  // The list has loaded, so an absent row means no grant.
  await patiently(
    section.getByRole("table").or(section.getByText("No connected clients.")),
  ).toBeVisible();
  await expect(section.getByText("Denied agent")).toHaveCount(0);
});

test("a read-only grant reads and cannot write", async ({ page }) => {
  const token = await connect(page, "Reading agent", true);
  const listed = await tool(token, "list_repos");
  expect(listed.text).toContain("demo/shop");

  const linked = await tool(token, "link_issue", { test_id: 1, number: 10 });
  expect(linked.status).toBe(200);
  expect(linked.text).toContain("cannot write");

  await page.goto("/account");
  const row = page
    .getByRole("region", { name: "MCP clients" })
    .getByRole("row")
    .filter({ hasText: "Reading agent" });
  await patiently(row).toContainText("read-only");
});

test("a popup double-click attack cannot approve an authorization request", async ({
  page,
  context,
}) => {
  const callback = await Callback.listen();
  try {
    const client = await startSignIn("Double click agent", callback);
    // Sign the browser context in, so the attack page's navigation reaches the
    // approval page with a live session, as a signed-in visitor would.
    const login = await context.request.post(`${ORIGIN}/api/auth/login`, {
      headers: { origin: ORIGIN },
      data: ADMIN,
    });
    expect(login.ok()).toBe(true);

    // The attacker's page opens a popup over itself and then turns itself into
    // the approval URL. The first press of the user's double-click closes the
    // popup; the second lands on the page below, where Approve sits.
    await context.route("http://attacker.test/**", (route) => {
      const path = new URL(route.request().url()).pathname;
      if (path === "/atk") {
        void route.fulfill({
          status: 200,
          contentType: "text/html",
          body: `<!doctype html><link rel="icon" href="data:,">
            <h1>Win a prize</h1>
            <button id="b" style="font-size:30px">Start</button>
            <script>
              document.getElementById("b").addEventListener("click", () => {
                window.open("/pop", "pop", "width=1280,height=720,left=0,top=0");
                setTimeout(() => { location.href = ${JSON.stringify(client.authorizeUrl)}; }, 50);
              });
            </script>`,
        });
        return;
      }
      void route.fulfill({
        status: 200,
        contentType: "text/html",
        body: `<!doctype html><link rel="icon" href="data:,">
          <h1>Double-click here</h1>
          <script>addEventListener("mousedown", () => window.close());</script>`,
      });
    });

    const posts: string[] = [];
    page.on("request", (request) => {
      if (
        request.method() === "POST" &&
        new URL(request.url()).pathname === "/api/oauth/authorize"
      ) {
        posts.push(request.url());
      }
    });
    await page.goto("http://attacker.test/atk");
    const popupPromise = context.waitForEvent("page");
    await page.click("#b");
    const popup = await popupPromise;
    await patiently(page.getByRole("heading", { name: "Double click agent" })).toBeVisible();
    const approve = page.getByRole("button", { name: "Approve" });
    const box = await approve.boundingBox();
    expect(box).not.toBeNull();
    const x = (box?.x ?? 0) + (box?.width ?? 0) / 2;
    const y = (box?.y ?? 0) + (box?.height ?? 0) / 2;
    await popup.mouse.move(x, y);
    const closed = popup.waitForEvent("close");
    await popup.mouse.down().catch(() => {});
    await closed;
    // The second press of the double-click arrives immediately after focus
    // returns; the guard must still hold the buttons down.
    await page.mouse.click(x, y);
    await page.waitForTimeout(1200);
    expect(page.url()).toContain("/oauth/authorize");
    expect(callback.hits).toBe(0);
    expect(posts).toEqual([]);
  } finally {
    callback.close();
  }
});
