# Upgrading to 0.5

Version 0.5 makes every request need a credential. `FLAKERADAR_API_TOKEN` and `FLAKERADAR_ALLOW_INSECURE` no longer exist. MCP clients sign in through OAuth. An install that starts 0.5 with no User refuses protected requests until you create an admin. Follow the order below.

All commands assume Docker Compose from this repository's root, with the `.env` from the previous install. The upgrade keeps the database: every Report, Test, Job and Repo survives.

## Before you stop the old version

1. Check the version you run. These steps upgrade a 0.4 install.

2. Plan the tokens you need. Look at each system that sends `FLAKERADAR_API_TOKEN` today: CI systems, scripts, Prometheus, and quarantine filters. Give each system an API token with the narrowest Access level and Scope that works:

   | Old use | New credential |
   |---|---|
   | CI uploads (`/api/ingest`, `/api/ingest/pipeline`) | One **write** token per CI system, scoped to its Repos |
   | Quarantine filters (`/api/quarantine`) | One **read** token per CI system |
   | Prometheus (`/metrics`) | One **read** token with a Scope of all Repos, kept in a token file |
   | Issue link automation | One **write** token |
   | MCP clients (`/mcp/`) | OAuth sign-in as a User. API tokens cannot sign in |

   Variable names in the CI configs do not change. `FLAKERADAR_TOKEN`, `FR_TOKEN`, and similar names keep their names. You change only the secret value.

3. Decide the public HTTPS origin. MCP sign-in needs `FLAKERADAR_PUBLIC_URL` set to an `https://` URL, or an `http://` URL on localhost only. If the install is reachable beyond loopback, arrange TLS on the proxy now. Note the proxy IP address or CIDR for `FLAKERADAR_TRUSTED_PROXIES`.

4. Decide on 2FA, which is optional per User. Generate the encryption key now if Users should enroll after the upgrade:

   ```bash
   openssl rand -base64 32
   ```

## The upgrade, in order

1. Update `.env`. Delete `FLAKERADAR_API_TOKEN` and `FLAKERADAR_ALLOW_INSECURE`. Set the new settings with the full variable names:

   ```bash
   # in .env
   FLAKERADAR_PUBLIC_URL=https://flakeradar.example.com
   FLAKERADAR_TRUSTED_PROXIES=10.0.0.5              # your proxy IP or CIDR, if any
   FLAKERADAR_TOTP_KEY=PASTE_BASE64_KEY_HERE        # optional, enables 2FA
   ```

2. Stop the old containers:

   ```bash
   docker compose down
   ```

3. Start the new version. Download the tags and build:

   ```bash
   git fetch --tags
   git checkout v0.5.0
   docker compose up --build -d
   ```

   The database schema migrates itself on the first start. Until the first admin exists, protected routes answer `401` and the web UI shows the `Set up FlakeRadar` page at `/setup`.

4. Create the first admin. The CLI prompts for the password twice, or reads one line from standard input:

   ```bash
   docker compose run --rm flakeradar admin create admin
   ```

   Sign in at `https://flakeradar.example.com` with the username and password. Check that the dashboard opens.

5. Create the per-CI-system tokens. Open `/admin/tokens` and click `Create token` for each CI system. Choose `read` or `write`, set the Scope to the Repos that system needs, and copy the secret shown once.

   For a scripted install, the API endpoint also creates a token from an admin User session. The [API reference](api.md) lists it.

6. Create the Prometheus token and point Prometheus at it. On `/admin/tokens`, create a token with `read` access and a Scope of all Repos. Write its secret to a file that only Prometheus can read, and add the bearer file to the scrape job ([Monitoring](monitoring.md#metrics)):

   ```bash
   install -m 600 /dev/stdin /etc/prometheus/flakeradar-token <<'EOF'
   flkr_your-read-token
   EOF
   ```

   ```yaml
   scrape_configs:
     - job_name: flakeradar
       authorization:
         type: Bearer
         credentials_file: /etc/prometheus/flakeradar-token
       static_configs:
         - targets: ["flakeradar.internal:8000"]
   ```

7. Update each CI system's secret with its new `flkr_…` value. Then watch the next uploads on `/admin/audit` with Action set to `report.upload`, or view the Reports in the dashboard.

8. Have each MCP client sign in again, once. The old shared token no longer opens `/mcp/`. Each client goes through the browser sign-in in [MCP server for agents](mcp.md) as a User. Approve the client on `/oauth/authorize`, and choose read-only when the client only needs to read. Connected clients and `Disconnect` are on `/account`.

9. Optionally, ask Users to enroll 2FA on `/account`. See [Turn on 2FA](access.md#turn-on-2fa).

## If something goes wrong

- `401` on API calls after the upgrade: the request has no valid credential. Send `X-API-Key` with a token, or sign in.
- `/setup` remains visible: no User exists yet. Run step 4.
- `403` with `This credential does not cover that Repo.`: the token's Scope is too narrow. Widen it on `/admin/tokens` with `Edit`, or use the token for that Repo.
- `404` for a Repo that exists: the Repo is outside the Caller's Scope. Use the same fix.
- `403` with `An admin User session is required`: admin endpoints take a signed-in admin, not an API token. Sign in as an admin on `/admin/users`.
- MCP clients cannot connect: `FLAKERADAR_PUBLIC_URL` is unset, or it is not HTTPS (or HTTP on localhost). Set it and restart.
- `flakeradar admin create admin` says the username exists: sign in with that User, create another username, or reset its password with `flakeradar admin reset-password <username>`.
- Rolling back: `git checkout v0.4.0 && docker compose up --build -d` brings the old version back on the same database. The 0.5 schema migration is additive and loses no data. Put `FLAKERADAR_API_TOKEN` back in `.env`. The tokens minted under 0.5 mean nothing to 0.4.
