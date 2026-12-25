# Deploy FlakeRadar

FlakeRadar is one binary plus a PostgreSQL database. One process holds the
API, the report processor, the dashboard and the MCP server. On first start,
the binary creates its whole schema, so you do not seed or migrate anything.

You can run FlakeRadar in three ways:

- [Docker Compose](#docker-compose) runs FlakeRadar and PostgreSQL together.
- [The release binary](#the-release-binary) runs with a PostgreSQL database
  that you supply, and it must be the supported major. That is PostgreSQL 19,
  the version `.github/postgres-version` states and the one Compose ships.
- [From source](#from-source) is for development.

After you deploy, read [Configuration](configuration.md) and
[Monitoring](monitoring.md). Set up a
[database backup](runbooks/backup-restore.md). If the server stops at start-up,
follow [The server does not start](runbooks/server-does-not-start.md).

## Network access

Every request needs a credential: a signed-in User or an API token. Read
[Users, tokens and Scopes](access.md) first. It explains how to create the
first admin, Users, API tokens, and Scopes.

The bare binary binds `127.0.0.1:8000`. Set `FLAKERADAR_HOST` and
`FLAKERADAR_PORT` to change the address. The container image binds
`0.0.0.0:8000`. When the install is reachable beyond loopback, set
`FLAKERADAR_PUBLIC_URL` to its HTTPS origin. Cookies are `Secure` only when it
is HTTPS, and MCP clients cannot sign in without it. Behind a proxy, also set
`FLAKERADAR_TRUSTED_PROXIES` so rate limits and Audit entries see the real
client addresses. In Docker Compose with a proxy on the host, that peer is the
Compose bridge gateway. On a host with only the default Docker network, the
gateway is `172.18.0.1`. Without the right value, all clients share one login
limit and one Audit log `ip`. One client can then make every sign-in answer
`429` or ask for a captcha ([HTTPS, proxies, and MCP](access-reference.md#https-proxies-and-mcp)).

## Docker Compose

Run these commands in a clone of this repository:

```bash
cp .env.example .env   # set FLAKERADAR_PUBLIC_URL and POSTGRES_PASSWORD
docker compose up --build -d
docker compose run --rm flakeradar admin create admin
```

The last command prompts for the first admin's password. The app, the API and
the MCP server are on `http://localhost:8000`. Compose publishes the port on
`127.0.0.1` only. For a scripted first admin and token, see
[Scripted bootstrap](access.md#scripted-bootstrap).

Compose runs two services:

- `db` is PostgreSQL 19, the supported major `.github/postgres-version` states.
  Its data is in the named volume `flakeradar-db`, mounted at `/var/lib/postgresql`.
- `flakeradar` is the API, the report processor and the built dashboard, in
  one process.

Compose builds `FLAKERADAR_DATABASE_URL` from `POSTGRES_PASSWORD` and
`POSTGRES_DB` in `.env`. It ignores a `FLAKERADAR_DATABASE_URL` in `.env`.
`POSTGRES_DB` is `flakeradar` by default.

To load demo data, sign in at `http://localhost:8000` and open `/admin/tokens`.
Create a token with write access, then run the sample script with its secret
(Python and the `httpx` package):

```bash
FLAKERADAR_TOKEN="<token secret>" python samples/simulate_ci.py http://localhost:8000
```

The script sends 14 CI runs of the repo `demo/shop`. Open
`http://localhost:8000/?repo=demo/shop` to see the result.

## The release binary

Each release has a binary for five targets:

| Target | Runs on | Archive |
|---|---|---|
| `x86_64-unknown-linux-musl` | Linux x86-64 (statically linked) | `.tar.gz` |
| `aarch64-unknown-linux-musl` | Linux ARM64 (statically linked) | `.tar.gz` |
| `x86_64-apple-darwin` | macOS on Intel | `.tar.gz` |
| `aarch64-apple-darwin` | macOS on Apple silicon | `.tar.gz` |
| `x86_64-pc-windows-msvc` | Windows x86-64 (static CRT) | `.zip` |

Windows on ARM64 is not a target. Its GitHub runner image has no PostgreSQL
for the smoke test, so no Windows ARM binary is built or released.

```bash
# 1. A database, if you do not have one. The port is published on loopback only,
#    with a password generated here for the next commands.
PG_PASSWORD="$(openssl rand -hex 24)"
docker run -d --name flakeradar-pg -p 127.0.0.1:5432:5432 \
  -e POSTGRES_USER=flakeradar -e POSTGRES_PASSWORD="$PG_PASSWORD" -e POSTGRES_DB=flakeradar \
  postgres:19-alpine
DATABASE_URL="postgresql://flakeradar:$PG_PASSWORD@127.0.0.1:5432/flakeradar"

# 2. The binary for your platform, from the newest release (0.6.1 here).
TARGET=aarch64-apple-darwin      # your target, from the table above
gh release download v0.6.1 --repo andrewthetechie/flakeradar \
  --pattern "flakeradar-0.6.1-$TARGET.tar.gz"
tar -xzf "flakeradar-0.6.1-$TARGET.tar.gz"

# 3. Create the first admin. The CLI connects to the database and applies
#    migrations itself, so it can run before the server. It prompts for a
#    password.
FLAKERADAR_DATABASE_URL="$DATABASE_URL" \
  ./flakeradar admin create admin

# 4. Run it. The app, the API and the MCP server are on http://127.0.0.1:8000.
#    Sign in and create API tokens on /admin/tokens.
FLAKERADAR_DATABASE_URL="$DATABASE_URL" \
  ./flakeradar
```

### Verify the download

Each archive has a `.sha256` file beside it. Each archive also has a build
provenance attestation. Check both, to prove that the file is intact and that
GitHub Actions built it from this repository:

```bash
gh attestation verify flakeradar-0.6.1-x86_64-unknown-linux-musl.tar.gz \
  --repo andrewthetechie/flakeradar
sha256sum -c flakeradar-0.6.1-x86_64-unknown-linux-musl.tar.gz.sha256
# macOS: shasum -a 256 -c ...
```

### The first run on macOS and Windows

The binaries are not code-signed. The operating system shows a warning the
first time that you run one:

- macOS Gatekeeper: the browser marks a downloaded binary with a quarantine
  attribute. The first run stops with "Apple could not verify ... is free of
  malware". Allow the file one time in System Settings → Privacy & Security →
  "Open Anyway", or remove the attribute with
  `xattr -d com.apple.quarantine ./flakeradar`. Both methods apply to one file.
  You need one of them because the binary is not notarised.
- Windows SmartScreen: the first run shows "Windows protected your PC". Choose
  "More info" → "Run anyway". SmartScreen remembers the file after that.

Neither prompt replaces the attestation and checksum check. The check proves
that GitHub Actions built the file from this repository. The prompt only lets
you run it.

## From source

To build and run FlakeRadar from source, you need PostgreSQL, Cargo and Node:

```bash
# PostgreSQL listens on loopback only, with a password generated for this container.
PG_PASSWORD="$(openssl rand -hex 24)"
docker run -d --name flakeradar-pg -p 127.0.0.1:5432:5432 \
  -e POSTGRES_USER=flakeradar -e POSTGRES_PASSWORD="$PG_PASSWORD" -e POSTGRES_DB=flakeradar \
  postgres:19-alpine
DATABASE_URL="postgresql://flakeradar:$PG_PASSWORD@127.0.0.1:5432/flakeradar"

# The server embeds frontend/dist when it exists. Build the frontend first if
# you want the binary to serve the dashboard.
(cd frontend && npm install && npm run build)
FLAKERADAR_DATABASE_URL="$DATABASE_URL" \
  cargo run -p flakeradar -- admin create admin   # prompts for a password
FLAKERADAR_DATABASE_URL="$DATABASE_URL" \
  cargo run -p flakeradar     # http://127.0.0.1:8000

# Or run the frontend dev server, with hot reload. It sends /api requests to :8000.
cd frontend
npm run dev            # http://localhost:5173
```

[CONTRIBUTING.md](../CONTRIBUTING.md) has the test gate, the migration recipe
and the crate layout.

## Stop the server

At a stop, FlakeRadar finishes the current requests for up to 25 seconds. It
then stops the report processor and the gauge reader and closes the database
pool. With the [OpenTelemetry export](telemetry.md) on, it sends the queued
records for up to 5 seconds. Give the process 40 seconds before you end it by
force:

- Docker Compose: `stop_grace_period: 40s`, which `docker-compose.yml` sets.
- Kubernetes: `terminationGracePeriodSeconds: 40`.
- systemd: `TimeoutStopSec=40`.

## More than one replica

You can run more than one replica against one database. Only the process that
holds the advisory lock of the report processor processes reports. Each
Report-processing transaction and each retention prune round also takes the
transaction-scoped lock `726300005`, so when every replica runs 0.6.1 a replica
whose processor-lock session died cannot commit processing work next to the new
leader. The MCP server is stateless, so no sticky routing is necessary.

## Use an empty database

Give FlakeRadar a database of its own. It creates its schema on the first start.
It does not start on a database that holds FlakeRadar table names and no
`seaql_migrations` table, and it changes nothing there.
