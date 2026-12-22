# Upgrading to 0.5

Version 0.5 is the enforcement release: **every request now needs a
credential**. The shared server token (`FLAKERADAR_API_TOKEN`) and its
`FLAKERADAR_ALLOW_INSECURE` opt-in are gone, and MCP takes OAuth only. An
install upgraded without preparation refuses every request, so follow the
order below.

All commands assume docker compose from this repository's root, with the
`.env` from the previous install. The upgrade keeps the database: every
Report, Test and Job survives.

## Before you stop the old version

1. **Check the version you are on.** The steps below upgrade a 0.4 install.

2. **Plan the tokens you need.** Look at everyone who sends
   `FLAKERADAR_API_TOKEN` today — CI systems, scripts, Prometheus, the
   quarantine filters. Each becomes its own API token with the narrowest
   access level and Scope that fits:

   | Old use | New token |
   |---|---|
   | CI uploads (`/api/ingest`, `/api/ingest/pipeline`) | one **write** token per CI system, scoped to its Repos |
   | Quarantine filters (`/api/quarantine`) | one **read** token per CI system |
   | Prometheus (`/metrics`) | one **read** token, kept in a token file |
   | Issue link automation | one **write** token |

   Nothing needs to change in the CI configs' *variable names* —
   `FLAKERADAR_TOKEN`, `FR_TOKEN` and friends keep their names. You only
   change the secret's value.

3. **Decide the https origin.** MCP sign-in needs `PUBLIC_URL` set (https,
   or http on localhost only). If the install is reachable beyond loopback,
   arrange TLS on the proxy now, and note the proxy's IP for
   `TRUSTED_PROXIES`.

4. **Decide on 2FA** (optional, per User): generate the encryption key now so
   Users can enroll right after the upgrade.

   ```bash
   openssl rand -base64 32
   ```

## The upgrade, in order

1. **Update `.env`.** Remove `FLAKERADAR_API_TOKEN` and
   `FLAKERADAR_ALLOW_INSECURE` — the server ignores them no longer; they are
   gone. Set the new settings:

   ```bash
   # in .env
   PUBLIC_URL=https://flakeradar.example.com
   TRUSTED_PROXIES=10.0.0.5            # your proxy's IP/CIDR, if any
   TOTP_KEY=<base64-of-32-bytes>       # optional, enables 2FA
   ```

2. **Stop the old containers.**

   ```bash
   docker compose down
   ```

3. **Start the new version.** Pull this repository's 0.5 tag and build:

   ```bash
   git fetch --tags
   git checkout v0.5.0
   docker compose up --build -d
   ```

   The database schema migrates itself on first start. At this point every
   request answers `401` — that is the enforcement, not an outage.

4. **Create the first admin and the first token.** The bootstrap script
   generates the admin's passwords, signs in, answers the forced password
   change, mints the token and prints the secret on stdout:

   ```bash
   scripts/bootstrap-auth.sh --base-url https://flakeradar.example.com \\
     --container-cmd "docker compose exec -T flakeradar" \\
     --admin-user admin --token-name bootstrap --access write
   ```

   The admin signs in at `https://flakeradar.example.com` and must replace
   the generated password at first sign-in. Sign in now and confirm you can
   see the dashboard.

5. **Create the per-CI-system tokens.** On `/admin/tokens`, or scripted:

   ```bash
   scripts/bootstrap-auth.sh --base-url https://flakeradar.example.com \\
     --container-cmd "docker compose exec -T flakeradar" \\
     --admin-user admin --token-name "ci / acme-app" --access write --repo acme/app
   ```

   Repeat per CI system. Copy each secret into that system's secret store
   under the variable name it already uses.

6. **Point Prometheus at its token.** Write the read token to a file and add
   the bearer file to the scrape job ([Monitoring](monitoring.md#metrics)):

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

7. **Update the CI systems' secrets** with the new `flkr_…` values, one per
   system, then watch the next runs' uploads land (the Reports queue on
   `/account`'s activity, or `/admin/audit`).

8. **MCP clients sign in again, once.** The old shared token no longer opens
   `/mcp/`. Each MCP client goes through [OAuth](mcp.md) in the browser as a
   User; approve it there (read-only is the safer choice). Disconnects and
   grants live on `/account`.

## If something goes wrong

- **`401` everywhere after the upgrade** — no credential was sent. The
  bootstrap step above is missing or failed; run it and read its stderr.
- **`403 "This credential does not cover that Repo."`** — the token's Scope is
  too narrow; widen it on `/admin/tokens` (Edit) or use the right token.
- **`404` for a Repo that exists** — outside the Caller's Scope; same fix.
- **MCP clients cannot connect** — `PUBLIC_URL` is unset or not https (or the
  install is not on localhost). Set it and restart.
- **The bootstrap script says the admin exists** — you already ran it; sign in
  with that admin, or pick another name with `--admin-user`.
- **Rolling back**: `git checkout v0.4.0 && docker compose up --build -d`
  brings the old version back on the same database. The 0.5 schema migration
  is additive; nothing is deleted. The tokens you minted under 0.5 mean
  nothing to 0.4, which expects `FLAKERADAR_API_TOKEN` in `.env` again.
