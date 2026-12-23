# Upgrading to 0.5

Version 0.5 makes every request for Repo data need a credential. `FLAKERADAR_API_TOKEN` and `FLAKERADAR_ALLOW_INSECURE` no longer exist. MCP clients sign in through OAuth. An install that starts 0.5 with no User refuses protected requests until you create an admin. Follow the order below.

All commands assume Docker Compose from this repository's root, with the `.env` from the previous install. The upgrade keeps the database: every Report, Test, Job and Repo survives.

If FlakeRadar uses a PostgreSQL server you run instead of the Compose `db` service, skip the new compose volume and restore steps. Back up that database with your PostgreSQL tools before the upgrade, keep `FLAKERADAR_DATABASE_URL` as it is, and restore with your procedure.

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

3. Decide the public HTTPS origin. MCP sign-in needs `FLAKERADAR_PUBLIC_URL` set to an `https://` URL, or an `http://` URL on `localhost`, `127.0.0.1` or `[::1]`. If the install is reachable beyond loopback, arrange TLS on the proxy now. Note the proxy IP address or CIDR for `FLAKERADAR_TRUSTED_PROXIES`. For Docker Compose with a proxy on the host, the peer is the Compose bridge gateway. That gateway is `172.18.0.1` on a host with only the default Docker network.

4. Decide on 2FA, which is optional per User. Generate the encryption key now if Users should enroll after the upgrade:

   ```bash
   openssl rand -base64 32
   ```

5. Save a copy of the old `.env` outside the repository. Rollback needs its `FLAKERADAR_API_TOKEN`:

   ```bash
   cp .env ~/flakeradar-env-before-0.5
   ```

## The upgrade, in order

1. Stop the old server container. Leave the database container running for the backup:

   ```bash
   docker compose stop flakeradar
   ```

2. Mandatory backup. Do not recreate the old `db` container before this step. The Compose files of 0.3.0 and 0.4.0 mount the old volume at `/var/lib/postgresql/data`. PostgreSQL 19 refuses that mount, also when the volume is empty. To run the old version, use the PostgreSQL image with the major version that created the volume. Read the major version from the `PG_VERSION` file in the old volume, then use `postgres:<major>-alpine`. For example:

   ```bash
   docker run --rm --entrypoint cat -v <project>_flakeradar-pg:/vol postgres:19-alpine /vol/PG_VERSION
   ```

   Run this after the server stops and before 0.5 starts. The command writes the dump to a file on the host:

   ```bash
   mkdir -p ~/flakeradar-backup
   docker compose exec -T db sh -c 'pg_dump -U flakeradar -d "$POSTGRES_DB" --clean --if-exists' > ~/flakeradar-backup/before-0.5.sql
   test -s ~/flakeradar-backup/before-0.5.sql
   ```

   If `test -s` fails, the file is empty. Do not continue. Keep the backup file until 0.5 runs as expected.

3. Update `.env`. Delete `FLAKERADAR_API_TOKEN` and `FLAKERADAR_ALLOW_INSECURE`. Set the new settings with the full variable names:

   ```bash
   # in .env
   FLAKERADAR_PUBLIC_URL=https://flakeradar.example.com
   FLAKERADAR_TRUSTED_PROXIES=10.0.0.5              # your proxy IP or CIDR, if any
   FLAKERADAR_ENCRYPTION_KEY=PASTE_BASE64_KEY_HERE        # optional, encrypts authenticator secrets for 2FA
   ```

4. Stop the old containers. The old `flakeradar-pg` volume stays untouched:

   ```bash
   docker compose down
   ```

5. Download the tags and check out v0.5.0. The new `docker-compose.yml` mounts a new empty volume `flakeradar-db` at `/var/lib/postgresql` with PostgreSQL 19. Start only the new database container:

   ```bash
   git fetch --tags
   git checkout v0.5.0
   docker compose up -d db
   ```

6. Restore the backup from step 2 into the new, empty database before 0.5 starts. This works whatever PostgreSQL version the old install used:

   ```bash
   docker compose exec -T db sh -c 'psql -U flakeradar -d "$POSTGRES_DB" -v ON_ERROR_STOP=1' < ~/flakeradar-backup/before-0.5.sql
   ```

7. Start the new version:

   ```bash
   docker compose up --build -d
   ```

   The database schema migrates itself on the first start. Until the first admin exists, protected routes answer `401` and the web UI shows the `Set up FlakeRadar` page at `/setup`.

   The old `flakeradar-pg` volume remains untouched. The new install uses `flakeradar-db`. After you check the restored data in 0.5, delete the old volume with `docker volume rm <project>_flakeradar-pg`. Replace `<project>` with the Compose project name, which is the repository directory name by default.

8. Create the first admin. The CLI prompts for the password twice, or reads one line from standard input:

   ```bash
   docker compose run --rm flakeradar admin create admin
   ```

   Sign in at `https://flakeradar.example.com` with the username and password. Check that the dashboard opens. For a scripted install, `scripts/bootstrap-auth.sh` creates the admin and one token in one run. See [Scripted bootstrap](access.md#scripted-bootstrap).

9. Create the per-CI-system tokens. Open `/admin/tokens` and click `Create token` for each CI system. Choose `read` or `write`, set the Scope to the Repos that system needs, and copy the secret shown once.

   For a scripted install, the API endpoint also creates a token from an admin User session. The [API reference](api.md) lists it.

10. Create the Prometheus token and point Prometheus at it. On `/admin/tokens`, create a token with `read` access and a Scope of all Repos. Write its secret to a file that only Prometheus can read, and add the bearer file to the scrape job ([Monitoring](monitoring.md#metrics)):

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

11. Update each CI system's secret with its new `flkr_…` value. Then watch the next uploads on `/admin/audit` with Action set to `report.upload`, or view the Reports in the dashboard.

12. Have each MCP client sign in again, once. The old shared token no longer opens `/mcp/`. Each client goes through the browser sign-in in [MCP server for agents](mcp.md) as a User. Approve the client on `/oauth/authorize`, and choose read-only when the client only needs to read. Connected clients and `Disconnect` are on `/account`.

13. Optionally, ask Users to enroll 2FA on `/account`. See [Turn on 2FA](access.md#turn-on-2fa).

## Issue links and API fields

The upgrade moves each existing Issue link and remembered close to a default
GitHub Tracker. It creates that Tracker only when an Issue link or a remembered
close already exists. The GitHub token, label and filing settings keep their
names, and the token still comes from the environment.

The API and MCP answers carry the link as an `issue` object with `tracker`,
`tracker_kind`, `key`, `url` and `state`. The `github_issue_number`,
`github_issue_url` and `github_issue_closed` fields no longer exist. The Repo
and Project delete answers carry `issue_keys` instead of `github_issue_numbers`.

## If something goes wrong

- `401` on API calls after the upgrade: the request has no valid credential. Send `X-API-Key` with a token, or sign in.
- `/setup` remains visible: no User exists yet. Run step 8.
- `403` with `This credential does not cover that Repo.`: the token's Scope is too narrow. Widen it on `/admin/tokens` with `Edit`, or use the token for that Repo.
- `404` for a Test, Job or Report id that exists: the row is outside the Caller's Scope. Use the same fix. An empty list or a zero count for a Repo that has data also means the Repo is outside the Scope. The failures endpoint also answers `404` for a Repo outside the Scope.
- `403` with `An admin User session is required`: admin endpoints take a signed-in admin, not an API token. Sign in as an admin on `/admin/users`.
- MCP clients cannot connect: `FLAKERADAR_PUBLIC_URL` is unset, or it is not HTTPS (or HTTP on a loopback host). Set it and restart.
- `flakeradar admin create admin` says the username exists: sign in with that User, create another username, or reset its password with `flakeradar admin reset-password <username>`.

### Roll back to 0.4

v0.4.0 cannot start on a database that 0.5 migrated. It refuses the database because `seaql_migrations` names migrations such as `0008_auth` that its code does not have. Restore the backup from step 2 into an empty database, or use the old `flakeradar-pg` volume with the PostgreSQL image that created it. Then start v0.4.0 with the old `.env`.

Reports received after the upgrade are lost. Tests, Jobs, Users, tokens and Audit entries created after the backup are lost too. The backup holds only the state at the time of the dump.

#### Roll back with the backup

1. Stop the 0.5 containers:

   ```bash
   docker compose down
   ```

2. Start only the new database container, which mounts the new `flakeradar-db` volume:

   ```bash
   docker compose up -d db
   ```

3. Replace the database with an empty database and restore the backup:

   ```bash
   docker compose exec -T db sh -c 'psql -U flakeradar -d postgres -v ON_ERROR_STOP=1 -c "DROP DATABASE IF EXISTS \"$POSTGRES_DB\" WITH (FORCE);" -c "CREATE DATABASE \"$POSTGRES_DB\" OWNER flakeradar;"'
   docker compose exec -T db sh -c 'psql -U flakeradar -d "$POSTGRES_DB" -v ON_ERROR_STOP=1' < ~/flakeradar-backup/before-0.5.sql
   ```

4. Put the old `.env` back. It holds `FLAKERADAR_API_TOKEN`:

   ```bash
   cp ~/flakeradar-env-before-0.5 .env
   ```

5. Check out v0.4.0. Keep the v0.5 `docker-compose.yml` database service, because the v0.4.0 file has the old broken volume mount:

   ```bash
   git checkout v0.4.0
   git checkout v0.5.0 -- docker-compose.yml
   docker compose up --build -d
   ```

#### Roll back with the old volume

If the backup is missing, use the old `flakeradar-pg` volume with the PostgreSQL image that created it. Read the major version from the `PG_VERSION` file in the volume, then use `postgres:<major>-alpine`. An install from before commit `65f8860` used `postgres:17-alpine` and mounted that volume at `/var/lib/postgresql/data`. Do not mount the old volume with `postgres:19-alpine`: it starts an empty database beside the old files.

1. Stop the 0.5 containers and put the old `.env` back:

   ```bash
   docker compose down
   cp ~/flakeradar-env-before-0.5 .env
   ```

2. Check out v0.4.0 and start the database with the image that created the old volume. For the earlier `postgres:17-alpine` install:

   ```bash
   git checkout v0.4.0
   cat > docker-compose.rollback.yml <<'EOF'
   services:
     db:
       image: postgres:17-alpine
   EOF
   docker compose -f docker-compose.yml -f docker-compose.rollback.yml up --build -d
   ```

   Replace `postgres:17-alpine` if the old install used a different PostgreSQL image tag.

The tokens minted under 0.5 mean nothing to 0.4.
