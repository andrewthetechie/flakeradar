// Start (and stop) the `e2e` Playwright project's mock install: a throwaway
// Postgres container whose image tag comes from `.github/postgres-version`, the
// real `flakeradar` binary with the built dashboard embedded, and the data
// `samples/simulate_ci.py` seeds. Nothing here reaches outside the machine — no
// GitHub token, so no issue filing; no Webhook URL, so no Notifications. The
// public origin is the localhost URL the browser uses, and the encryption key is a
// fixed test value. It leaves no User: `e2e/auth-e2e.spec.ts` starts from none
// and the seed data waits behind a write token whose temporary admin is removed.
//
// Playwright calls the default export as `globalSetup`, so the install is up and
// FULLY SEEDED before the first test navigates: the seeder posts 44 Reports and
// waits for the queue to drain, and `waitForSeeded` re-reads the counts the
// tests then assert. The returned function stops the binary and removes the
// container. A pinned Keycloak container is started from the realm fixture,
// waited for with a time limit, and removed with the install.
//
// Run it as a command to hold the same install for writing tests by hand:
//
//   node e2e/scripts/start-mock-install.mjs    # then Ctrl-C to stop
//
//   FLAKERADAR_BIN    the binary to run (default: newest build under target/)
//   E2E_CORE_PORT     the dashboard's port (default 8543)
//   E2E_PG_PORT       postgres's host port (default 15432)
//   E2E_KEYCLOAK_PORT Keycloak's host port (default 18080)
//   E2E_DATABASE_URL  Postgres to use instead of starting a container, for the
//                     database CI's test-postgres action starts. The database
//                     must be empty: a second seed would double every count the
//                     tests then assert.
//   E2E_VERBOSE       also echo the binary's own log while the install runs
import { spawn, spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { request } from "node:http";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const FRONTEND = join(HERE, "..", "..");
const ROOT = join(FRONTEND, "..");
const PORT = Number(process.env.E2E_CORE_PORT ?? 8543);
const PG_PORT = Number(process.env.E2E_PG_PORT ?? 15432);
const HOST = "127.0.0.1";
/** Thirty-two "A"s: an encryption key for a throwaway database. */
const ENCRYPTION_KEY = "QUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUE=";
/** The public origin the browser uses, and the issuer for MCP sign-in. */
const PUBLIC_URL = `http://localhost:${PORT}`;
const PG_CONTAINER = "fr-e2e-pg";
// The supported major is stated once, in the file the whole stack reads; this
// script derives its image tag from it rather than naming a version of its own.
const PG_MAJOR = readFileSync(join(ROOT, ".github", "postgres-version"), "utf8").trim();
if (!/^[0-9]+$/.test(PG_MAJOR)) {
  throw new Error(
    `.github/postgres-version must hold a bare major, found ${JSON.stringify(PG_MAJOR)}`,
  );
}
const PG_IMAGE = `postgres:${PG_MAJOR}-alpine`;
// Pinned by digest so a tag change cannot move the provider under the test.
const KEYCLOAK_IMAGE =
  "quay.io/keycloak/keycloak:26.4@sha256:9409c59bdfb65dbffa20b11e6f18b8abb9281d480c7ca402f51ed3d5977e6007";
const KEYCLOAK_CONTAINER = "fr432-keycloak";
const KEYCLOAK_PORT = Number(process.env.E2E_KEYCLOAK_PORT ?? 18080);
const KEYCLOAK_ADMIN_PASSWORD = "Keycloak-admin-1!";
const KEYCLOAK_ISSUER = `http://localhost:${KEYCLOAK_PORT}/realms/flakeradar`;
const OTLP_PORT = Number(process.env.E2E_OTEL_PORT ?? 14318);
const OTLP_FILE = join(FRONTEND, "test-results", "e2e-otel.jsonl");
const KEYCLOAK_REALM = join(FRONTEND, "e2e", "fixtures", "keycloak-realm.json");
const REPO = "demo/shop";
/** Set when CI's test-postgres action provides Postgres instead of this script
 *  owning a container; the database it names must be empty. */
const DATABASE_URL = process.env.E2E_DATABASE_URL;

function requireInstall() {
  const bin =
    process.env.FLAKERADAR_BIN ??
    [
      join(ROOT, "target", "debug", "flakeradar"),
      join(ROOT, "target", "release", "flakeradar"),
    ].find((p) => existsSync(p));
  if (!bin) throw new Error("no flakeradar binary under target/ — run `cargo build` first");
  if (!existsSync(join(FRONTEND, "dist", "index.html"))) {
    throw new Error("frontend/dist has no index.html — run `npm run build` in frontend/ first");
  }
  return bin;
}

/** Run one program to completion; its stdout comes back trimmed. */
function run(program, args, { print = false, env } = {}) {
  const result = spawnSync(program, args, {
    encoding: "utf8",
    stdio: print ? "inherit" : "pipe",
    env: env ? { ...process.env, ...env } : process.env,
  });
  if (result.error) throw new Error(`${program}: ${result.error.message}`);
  if (result.status !== 0) {
    throw new Error(`${program} ${args.join(" ")} exited ${result.status}: ${result.stderr ?? ""}`);
  }
  return (result.stdout ?? "").trim();
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

/** Wait until `check` answers truthy, or give up naming what it waited for. */
async function waitFor(check, label, attempts = 240) {
  for (let n = 0; n < attempts; n++) {
    // A server that is not ready yet reports a failed command, so anything
    // `check` throws is an answer of "not ready" and not a reason to give up.
    let ready = false;
    try {
      ready = Boolean(await check());
    } catch {
      ready = false;
    }
    if (ready) return;
    await sleep(500);
  }
  throw new Error(`timed out waiting for ${label}`);
}

function getJson(path, token = "") {
  return new Promise((resolve, reject) => {
    const headers = token ? { "x-api-key": token } : {};
    const req = request({ host: HOST, port: PORT, path, method: "GET", headers }, (res) => {
      let body = "";
      res.setEncoding("utf8");
      res.on("data", (chunk) => (body += chunk));
      res.on("end", () =>
        res.statusCode === 200
          ? resolve(JSON.parse(body))
          : reject(new Error(`${path} -> ${res.statusCode}`)),
      );
    });
    req.on("error", reject);
    req.end();
  });
}

async function startPostgres() {
  if (DATABASE_URL) {
    // CI's test-postgres action already owns the database, and it waited for
    // the container to become healthy; there is no container of ours to remove.
    return;
  }
  try {
    run("docker", ["rm", "-f", PG_CONTAINER]);
  } catch {
    // Nothing of ours to remove.
  }
  run("docker", [
    "run",
    "-d",
    "--name",
    PG_CONTAINER,
    "-e",
    "POSTGRES_USER=flakeradar",
    "-e",
    "POSTGRES_PASSWORD=flakeradar",
    "-e",
    "POSTGRES_DB=flakeradar",
    "-p",
    `127.0.0.1:${PG_PORT}:5432`,
    PG_IMAGE,
  ]);
  await waitFor(
    () =>
      spawnSync(
        "docker",
        ["exec", PG_CONTAINER, "pg_isready", "-U", "flakeradar", "-h", HOST, "-p", "5432"],
        { encoding: "utf8" },
      ).stdout?.includes("accepting connections"),
    `${PG_IMAGE} to accept connections`,
  );
}

async function startKeycloak() {
  if (PORT !== 8543) {
    throw new Error(
      `keycloak-realm.json registers the redirect URI on port 8543; unset E2E_CORE_PORT (got ${PORT}) or change the fixture`,
    );
  }
  try {
    run("docker", ["rm", "-f", KEYCLOAK_CONTAINER]);
  } catch {
    // Nothing of ours to remove.
  }
  run("docker", [
    "run",
    "-d",
    "--name",
    KEYCLOAK_CONTAINER,
    "--env",
    "KC_BOOTSTRAP_ADMIN_USERNAME=admin",
    "--env",
    `KC_BOOTSTRAP_ADMIN_PASSWORD=${KEYCLOAK_ADMIN_PASSWORD}`,
    "--env",
    "KC_HOSTNAME_STRICT=false",
    "--publish",
    `127.0.0.1:${KEYCLOAK_PORT}:8080`,
    "--mount",
    `type=bind,source=${KEYCLOAK_REALM},destination=/opt/keycloak/data/import/flakeradar-realm.json,readonly`,
    KEYCLOAK_IMAGE,
    "start-dev",
    "--import-realm",
    "--http-port=8080",
  ]);
  // 240 half-second checks: two minutes for the realm import and first start
  // on a shared runner.
  await waitFor(
    async () => {
      const reply = await fetch(`${KEYCLOAK_ISSUER}/.well-known/openid-configuration`);
      if (!reply.ok) return false;
      const metadata = await reply.json();
      return metadata.issuer === KEYCLOAK_ISSUER;
    },
    `${KEYCLOAK_IMAGE} to import the flakeradar realm`,
    240,
  );
}

function stopContainer(name) {
  try {
    run("docker", ["rm", "-f", name]);
  } catch {
    // Already gone.
  }
}

/** The Postgres this install writes to. */
function databaseUrl() {
  return DATABASE_URL ?? `postgresql://flakeradar:flakeradar@${HOST}:${PG_PORT}/flakeradar`;
}

/** The seeded state every test asserts: 10 Tests in the demo Repo, nothing queued. */
async function seeded(token) {
  const [summary, queue] = await Promise.all([
    getJson(`/api/summary?repo=${REPO}`, token),
    getJson("/api/reports/summary", token),
  ]);
  return summary.total_tests === 10 && queue.pending === 0 && queue.failed === 0;
}

/**
 * Create a temporary admin, sign in, answer the forced password change, and
 * mint one write API token for the seeder. The admin and its session are
 * removed after seeding, so the test specs still meet an install with no Users
 * and the seeded data is already present; the token outlives its creator.
 */
async function bootstrapAuth(bin) {
  const username = "e2e-seed-admin";
  // Generated here and removed with the User after the seed.
  let password = `Br0k3n-R4dar-${Math.random().toString(36).slice(2)}x!7`;
  const jsonHeaders = { "Content-Type": "application/json", Origin: PUBLIC_URL };
  const post = async (path, body, cookie) => {
    const res = await fetch(`${PUBLIC_URL}${path}`, {
      method: "POST",
      headers: cookie ? { ...jsonHeaders, Cookie: cookie } : jsonHeaders,
      body: JSON.stringify(body),
    });
    return res;
  };

  // `flakeradar admin create` reads the password from standard input.
  const created = spawnSync(bin, ["admin", "create", username], {
    input: `${password}\n`,
    encoding: "utf8",
    env: { ...process.env, FLAKERADAR_DATABASE_URL: databaseUrl() },
  });
  if (created.status !== 0) {
    throw new Error(`flakeradar admin create exited ${created.status}: ${created.stderr ?? ""}`);
  }

  let login = await post("/api/auth/login", { username, password });
  if (!login.ok) throw new Error(`login -> ${login.status}`);
  let cookie = login.headers.get("set-cookie")?.split(";")[0] ?? "";
  const answer = await login.json();

  if (answer.user?.must_change_password) {
    const changedPassword = `Br0k3n-R4dar-Changed-${Math.random().toString(36).slice(2)}x!7`;
    const changed = await post(
      "/api/account/password",
      { current_password: password, new_password: changedPassword },
      cookie,
    );
    if (!changed.ok) throw new Error(`the forced password change -> ${changed.status}`);
    password = changedPassword;
    login = await post("/api/auth/login", { username, password });
    if (!login.ok) throw new Error(`re-login -> ${login.status}`);
    cookie = login.headers.get("set-cookie")?.split(";")[0] ?? "";
  }

  const minted = await post(
    "/api/admin/tokens",
    { name: "e2e-seed", access_level: "write", all_repos: true, repos: [], expires_at: null },
    cookie,
  );
  if (!minted.ok) throw new Error(`POST /api/admin/tokens -> ${minted.status}`);
  const { secret: token } = await minted.json();
  return token;
}

/** Remove every User after seeding, keeping the seed token and its data. */
function clearUsers() {
  if (!DATABASE_URL) {
    run("docker", [
      "exec",
      PG_CONTAINER,
      "psql",
      "-U",
      "flakeradar",
      "-d",
      "flakeradar",
      "-q",
      "-c",
      "DELETE FROM users",
    ]);
    return;
  }
  const url = new URL(DATABASE_URL);
  const port = url.port || "5432";
  const container = run("docker", ["ps", "--filter", `publish=${port}`, "--format", "{{.ID}}"])
    .split("\n")
    .filter(Boolean)[0];
  if (!container) {
    throw new Error(`no Postgres container publishes port ${port}; cannot clear the seed admin`);
  }
  run("docker", [
    "exec",
    container,
    "psql",
    "-U",
    decodeURIComponent(url.username),
    "-d",
    decodeURIComponent(url.pathname.replace(/^\//, "")),
    "-q",
    "-c",
    "DELETE FROM users",
  ]);
}

/** Boot the install, seed it, and answer the function that stops it again. */
export default async function startMockInstall() {
  const bin = requireInstall();
  await startPostgres();
  try {
    await startKeycloak();
  } catch (error) {
    if (!DATABASE_URL) stopContainer(PG_CONTAINER);
    stopContainer(KEYCLOAK_CONTAINER);
    throw error;
  }
  // What the specs' `flakeradar admin create` runs against.
  const otlp = spawn(process.execPath, [join(HERE, "otlp-receiver.mjs"), OTLP_FILE, String(OTLP_PORT)], {
    stdio: "ignore",
  });
  await waitFor(async () => {
    const reply = await fetch(`http://127.0.0.1:${OTLP_PORT}/health`);
    return reply.status === 204;
  }, "the OTLP receiver to listen");
  process.env.E2E_BIN = bin;
  process.env.E2E_CLI_DATABASE_URL = databaseUrl();
  process.env.E2E_KEYCLOAK_PORT = String(KEYCLOAK_PORT);
  process.env.E2E_KEYCLOAK_CONTAINER = KEYCLOAK_CONTAINER;
  process.env.E2E_KEYCLOAK_ADMIN_PASSWORD = KEYCLOAK_ADMIN_PASSWORD;
  process.env.E2E_OTEL_FILE = OTLP_FILE;

  const core = spawn(bin, [], {
    cwd: ROOT,
    env: {
      ...process.env,
      FLAKERADAR_DATABASE_URL: databaseUrl(),
      FLAKERADAR_HOST: HOST,
      FLAKERADAR_PORT: String(PORT),
      FLAKERADAR_PUBLIC_URL: PUBLIC_URL,
      FLAKERADAR_ENCRYPTION_KEY: ENCRYPTION_KEY,
      FLAKERADAR_OIDC_ISSUER: KEYCLOAK_ISSUER,
      FLAKERADAR_OIDC_CLIENT_ID: "flakeradar",
      FLAKERADAR_OIDC_CLIENT_SECRET: "flakeradar-keycloak-secret",
      FLAKERADAR_OIDC_BUTTON_LABEL: "Sign in with Keycloak",
      FLAKERADAR_OIDC_SCOPES: "profile",
      OTEL_EXPORTER_OTLP_ENDPOINT: `http://127.0.0.1:${OTLP_PORT}`,
      FLAKERADAR_OTEL_DASHBOARD: "true",
      OTEL_BSP_SCHEDULE_DELAY: "200",
      OTEL_BLRP_SCHEDULE_DELAY: "200",
      // No GitHub token, so no issue filing; no Webhook URL, so no
      // Notifications — this install cannot reach the network.
      RUST_LOG: process.env.E2E_RUST_LOG ?? "warn",
    },
    stdio: ["ignore", "pipe", "pipe"],
  });
  const lines = [];
  const collect = (where) => (chunk) => {
    lines.push(`[flakeradar] ${chunk}`.trimEnd());
    if (process.env.E2E_VERBOSE) process[where].write(`[flakeradar] ${chunk}`);
  };
  core.stdout.on("data", collect("stdout"));
  core.stderr.on("data", collect("stderr"));

  const stop = async () => {
    if (core.exitCode === null && core.signalCode === null) core.kill("SIGTERM");
    if (otlp.exitCode === null && otlp.signalCode === null) otlp.kill("SIGTERM");
    stopContainer(KEYCLOAK_CONTAINER);
    if (DATABASE_URL) return; // CI's service outlives this process either way.
    stopContainer(PG_CONTAINER);
  };

  try {
    await waitFor(async () => {
      await getJson("/api/health/ready");
      return true;
    }, "the server to answer /api/health/ready");
    const token = await bootstrapAuth(bin);
    // The seed's counts are only the seed's counts on an empty database.
    const repos = await getJson("/api/repos", token);
    if (repos.length > 0) {
      throw new Error(
        `${databaseUrl()} already holds ${repos.map((r) => r.name).join(", ")}: the mock install needs an empty database`,
      );
    }
    // 14 CI runs of demo/shop: 43 Reports, then the worker drains the queue.
    run(
      "python3",
      [join(ROOT, "samples", "simulate_ci.py"), `http://${HOST}:${PORT}`],
      { env: { FLAKERADAR_TOKEN: token } },
    );
    await waitFor(() => seeded(token), `the seed to show 10 Tests of ${REPO} with an empty queue`);
    // The specs meet an install with no Users and already-seeded data.
    clearUsers();
  } catch (error) {
    await stop();
    const log = lines.slice(-20).join("\n");
    throw new Error(`${error instanceof Error ? error.message : error}\n${log}`);
  }
  return stop;
}

// As a command, hold the install open until the terminal interrupts it.
if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const stop = await startMockInstall();
  console.log(`start-mock-install: dashboard ready at http://${HOST}:${PORT} — Ctrl-C to stop`);
  for (const signal of ["SIGINT", "SIGTERM"]) {
    process.on(signal, () => void stop().then(() => process.exit(0)));
  }
  await new Promise(() => {});
}
