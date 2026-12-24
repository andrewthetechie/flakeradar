# Upgrading to 0.6

Version 0.6 moves Issue links and remembered closes to Trackers and replaces the
`github_issue_*` response fields with an `issue` object. It also adds identity
provider login through one OIDC provider and Group mapping rules.

## Before you start

Run the Docker Compose commands on this page in the directory that holds
`docker-compose.yml` and `.env`. Run them in the order shown.

1. Stop every FlakeRadar server that runs 0.5.0 or older. The migration drops
   columns that those servers read. With Docker Compose, stop only the server,
   because the backup needs the database:

   ```bash
   docker compose stop flakeradar
   ```

2. Back up the database and the old `.env`. These two files are the only
   rollback path. The old `.env` holds the old setting names and the GitHub
   token. With Docker Compose the database runs in the `db` service:

   ```bash
   mkdir -p ~/flakeradar-backup
   chmod 700 ~/flakeradar-backup
   test -e ~/flakeradar-backup/env-before-0.6 || cp .env ~/flakeradar-backup/env-before-0.6
   docker compose up -d --wait db
   test ! -e ~/flakeradar-backup/before-0.6.sql &&
     docker compose exec -T db sh -c 'pg_dump -U flakeradar -d "$POSTGRES_DB" --clean --if-exists' > ~/flakeradar-backup/before-0.6.sql.part &&
     tail -n 10 ~/flakeradar-backup/before-0.6.sql.part | grep -q 'PostgreSQL database dump complete' &&
     mv ~/flakeradar-backup/before-0.6.sql.part ~/flakeradar-backup/before-0.6.sql &&
     echo 'backup complete'
   ```

   Continue only when the last command prints `backup complete`. The command
   does not replace an existing `before-0.6.sql`. If that file is from an
   earlier attempt, move it to a different name first. Do not make this backup
   after 0.6 started.

   With a release binary and your own PostgreSQL, save your environment file.
   The release-binary commands need `pg_dump` and `psql` of the same major
   version as your server, or newer, on the host. Create the backup directory,
   then run the dump with your database URL:

   ```bash
   mkdir -p ~/flakeradar-backup
   chmod 700 ~/flakeradar-backup
   test ! -e ~/flakeradar-backup/before-0.6.sql &&
     pg_dump "$FLAKERADAR_DATABASE_URL" --clean --if-exists > ~/flakeradar-backup/before-0.6.sql.part &&
     tail -n 10 ~/flakeradar-backup/before-0.6.sql.part | grep -q 'PostgreSQL database dump complete' &&
     mv ~/flakeradar-backup/before-0.6.sql.part ~/flakeradar-backup/before-0.6.sql &&
     echo 'backup complete'
   ```

   See [Back up and restore the database](runbooks/backup-restore.md).

3. Set `FLAKERADAR_ENCRYPTION_KEY` and back up the key. FlakeRadar encrypts
   Tracker credentials and 2FA secrets with it. The server starts and runs the
   migrations without the key, but no Tracker credential can be saved (`409`)
   and no User can turn on 2FA. Set the key before you enter the Tracker
   credential. Keep the key that the 0.5 install uses, when the install has one.

   With Docker Compose, the key must be in `.env`. An `export` on the host does
   not reach the container. This command adds a key only when `.env` has none:

   ```bash
   grep -qE '^[[:space:]]*(export )?FLAKERADAR_ENCRYPTION_KEY(_FILE)?[[:space:]]*=[[:space:]]*[^[:space:]]' .env ||
     printf '\nFLAKERADAR_ENCRYPTION_KEY=%s\n' "$(openssl rand -base64 32)" >> .env
   cp .env ~/flakeradar-backup/env-with-key
   ```

   With a release binary, when 0.5 has no key yet, add the output of this
   command to the environment file of the server as
   `FLAKERADAR_ENCRYPTION_KEY`:

   ```bash
   openssl rand -base64 32
   ```

4. Rename the filing settings in the environment or `.env`:

   | Old name | New name |
   |---|---|
   | `FLAKERADAR_GITHUB_ISSUE_MIN_SCORE` | `FLAKERADAR_ISSUE_MIN_SCORE` |
   | `FLAKERADAR_GITHUB_ISSUE_MIN_PROVEN_FLAKES` | `FLAKERADAR_ISSUE_MIN_PROVEN_FLAKES` |
   | `FLAKERADAR_GITHUB_ISSUE_MIN_FAILURES` | `FLAKERADAR_ISSUE_MIN_FAILURES` |
   | `FLAKERADAR_GITHUB_SYNC_BATCH` | `FLAKERADAR_SYNC_BATCH` |
   | `FLAKERADAR_GITHUB_FIXED_STREAK` | `FLAKERADAR_FIXED_STREAK` |
   | `FLAKERADAR_GITHUB_CLOSE_FIXED` | `FLAKERADAR_CLOSE_FIXED` |
   | `FLAKERADAR_GITHUB_REOPEN_DAYS` | `FLAKERADAR_REOPEN_DAYS` |

   `FLAKERADAR_SYNC_BUDGET_SECONDS` is new in 0.6 and defaults to `20`. It
   limits how many seconds one slice of an issue-state sync pass may spend on
   one Tracker. Leave it unset for the default. See
   [Configuration](configuration.md).

5. Delete `FLAKERADAR_GITHUB_TOKEN` and `FLAKERADAR_GITHUB_ISSUE_LABEL` from
   `.env` and from the environment. A line that is still present with an empty
   value also stops start-up. The error names the replacement setting or the
   Trackers page. FlakeRadar does not import the old token.

6. Start the 0.6 server. With Docker Compose, get the 0.6 source first:

   ```bash
   git fetch --tags &&
     git checkout v0.6.0 &&
     docker compose up -d --build
   ```

   The server runs migrations `0011_oidc`, `0012_trackers`,
   `0013_group_mappings`, `0014_tracker_write_keys`, `0015_upload_forge` and
   `0016_report_trace_context` in one transaction. If a migration fails, the
   database keeps the 0.5 schema and rows. The migration creates a default GitHub
   Tracker only when a legacy Issue link or remembered close exists. An install
   with neither has no Tracker yet. `0015_upload_forge` adds nullable upload
   Forge columns to `repos`; `0016_report_trace_context` adds one nullable column
   to `reports`. Neither needs action, and every Report is kept.

7. Enter the GitHub token on the default GitHub Tracker on the Trackers page.
   Add a GitHub Tracker first when the list is empty (the first Tracker becomes
   the default Tracker). A Tracker can also use the GitLab, Forgejo or plugin
   kind. Until you enter the token, links are kept, and nothing is filed or
   checked.

8. Set the label on that Tracker when the old label was not `flakeradar`.

## Identity provider login and Group mapping

Identity provider login is optional in 0.6. An install that sets no
`FLAKERADAR_OIDC_*` variable keeps password login only, and the migration keeps
every local User, password and 2FA secret. To connect a provider after the
upgrade, follow [Set up an identity provider](oidc/index.md).

Set `FLAKERADAR_PUBLIC_URL` and the `FLAKERADAR_OIDC_*` variables in the
environment or `.env`, then restart the server. With Docker Compose, change
`.env` and create the container again. An `export` on the host does not reach
the container. Register `<FLAKERADAR_PUBLIC_URL>/api/auth/oidc/callback` as the
redirect URI at the provider. A partial or invalid provider configuration stops
start-up and names the missing or invalid variable.

| Variable | Default | Meaning |
|---|---|---|
| `FLAKERADAR_OIDC_ISSUER` | none | The provider issuer URL. Required when any `FLAKERADAR_OIDC_*` variable is set. |
| `FLAKERADAR_OIDC_CLIENT_ID` | none | The client id. Required with the issuer. |
| `FLAKERADAR_OIDC_CLIENT_SECRET` or `FLAKERADAR_OIDC_CLIENT_SECRET_FILE` | none | The client secret, directly or in a file. Set one form, not both. |
| `FLAKERADAR_OIDC_BUTTON_LABEL` | `Sign in with your organization` | The label of the provider button on `/login`. |
| `FLAKERADAR_OIDC_SCOPES` | empty | Extra space-separated scopes beyond `openid`, for example `profile email`. |
| `FLAKERADAR_OIDC_USERNAME_CLAIM` | `preferred_username` | The ID-token claim that carries the username. |
| `FLAKERADAR_OIDC_GROUPS_CLAIM` | `groups` | The ID-token claim that carries the groups list. |
| `FLAKERADAR_OIDC_LOGIN_MAX_AGE_HOURS` | `24` | Hours between provider logins, a whole number from `1` to `168`. |

Keep at least one active local admin. A federated admin does not count for the
last-admin rule. Without an active local admin, the server logs an error at
start-up and admins see a banner. Map provider groups to Access levels and
Scopes on `/admin/group-mappings`; see [Group mapping](access.md#group-mapping).
Rules apply to Federated Users only, and local Users keep their access. Only the
provider's administrators may change a mapped group. See
[Before you start](oidc/index.md#before-you-start).

## OpenTelemetry export and the stop time

0.6 can export traces and logs to an OpenTelemetry collector. The export is off
until you set `OTEL_EXPORTER_OTLP_ENDPOINT`. If your environment already sets
that variable for other services, FlakeRadar starts to export. Set
`OTEL_SDK_DISABLED=true` to keep it off. See [OpenTelemetry](telemetry.md).

Give the server 40 seconds to stop. See
[Stop the server](deployment.md#stop-the-server).

## Roll back to 0.5.0

A 0.5.0 server does not start against a database that 0.6 migrated:
`sea-orm-migration` stops with `Migration file of version '...' is missing`
when the database has a newer migration than the server knows. Do not start an
older server on that database. You lose the data that arrived after the backup.

With Docker Compose, run these commands. They put the old `.env` back, replace
the database with the backup, and start 0.5.0. A command that fails stops the
ones after it.

```bash
docker compose stop flakeradar &&
  tail -n 10 ~/flakeradar-backup/before-0.6.sql | grep -q 'PostgreSQL database dump complete' &&
  cp ~/flakeradar-backup/env-before-0.6 .env &&
  git checkout v0.5.0 &&
  docker compose up -d --wait db &&
  docker compose exec -T db sh -c 'psql -U flakeradar -d postgres -v ON_ERROR_STOP=1 -c "DROP DATABASE IF EXISTS \"$POSTGRES_DB\" WITH (FORCE);" -c "CREATE DATABASE \"$POSTGRES_DB\" OWNER flakeradar;"' &&
  docker compose exec -T db sh -c 'psql -U flakeradar -d "$POSTGRES_DB" -q -v ON_ERROR_STOP=1' < ~/flakeradar-backup/before-0.6.sql &&
  docker compose up -d --build flakeradar
```

With a release binary, stop 0.6. Restore `before-0.6.sql` as
[Restore with a release binary](runbooks/backup-restore.md#release-binary)
describes. The release-binary restore needs `psql` on the host. Then start the
0.5.0 binary with the old environment.

## API and MCP changes

Every Test and Job answer carries `issue` as `{tracker, tracker_kind, key, url,
state}` or `null`. The `github_issue_number`, `github_issue_url` and
`github_issue_closed` fields no longer exist. The Repo and Project delete
answers carry `issue_keys` instead of `github_issue_numbers`.

The HTTP answers that carry `issue`:

- `GET /api/tests`
- `GET /api/tests/{id}/history`
- `POST /api/tests/{id}/quarantine`
- `POST /api/tests/{id}/acknowledge`
- `PUT /api/tests/{id}/issue`
- `DELETE /api/tests/{id}/issue`
- `GET /api/jobs`
- `GET /api/jobs/{id}/history`
- `POST /api/jobs/{id}/acknowledge`
- `PUT /api/jobs/{id}/issue`
- `DELETE /api/jobs/{id}/issue`
- `GET /api/ci-runs/{ci_run_id}/failures`

The MCP tools that carry `issue`:

`top_flaky_tests`, `search_tests`, `get_test`, `top_flaky_jobs`,
`search_jobs`, `get_job`, `link_issue` and `unlink_issue` (each for Tests and
for Jobs), and `ci_run_failures`.

New in 0.6 and described on other pages:

- The MCP refusal `provider_login_required` is in the
  [Users, tokens and Scopes reference](access-reference.md#refused-credentials-and-requests).
- The command `flakeradar tracker check` is in
  [Write a Tracker plugin](tracker-plugin-guide.md#what-the-check-runs).
- The gauge `flakeradar_tracker_failing{tracker}` is in
  [Monitoring](monitoring.md#metrics).
- The Tracker, Repo assignment, Group mapping, link and OIDC routes are in the
  [API reference](api.md).
- The bootstrap script re-run and Origin check are in
  [Users, tokens and Scopes](access.md#scripted-bootstrap).
- The summary action prints the issue key without `#` for a non-GitHub Tracker
  kind. See
  [CI integration](ci-integration.md#the-summary-action-github-actions).

Other API changes:

- `DELETE /api/repos/{owner}/{name}` is now `DELETE /api/repos?repo=`, and
  `DELETE /api/repos/{owner}/{name}/projects/{project}` is now
  `DELETE /api/repos/projects/{project}?repo=`. The old URLs answer 404.
  Percent-encode a name of more than two parts: `repo=group%2Fsub%2Fapp`.
- A Repo name has two or more parts, such as `group/subgroup/app`. A part that
  is `.` or `..` is refused. The 422 for a bad name reads `repo must look like
  'owner/name' or 'group/subgroup/name', got …`.
- `location.url` in `GET /api/tests/{id}/history` and MCP `get_test` is `null`
  when no Forge is known, and its host follows the Repo's Forge. It is no
  longer always `github.com`. See
  [Source links](github-issues.md#source-links).
- `GET /api/admin/repos` and `PUT /api/admin/repos/assignment` carry
  `forge_kind`, `forge_address`, `upload_forge_kind`, `upload_forge_address`,
  `effective_forge_kind`, `effective_forge_address` and
  `effective_forge_source`. `PUT /api/admin/repos/assignment` accepts
  `clear_upload_forge` to clear the upload Forge pair.
- `POST /api/ingest` accepts the optional `forge_kind` and `forge_address`
  parameters for source links. The actions and the GitLab sample send them.
- `PUT /api/tests/{id}/issue` and `PUT /api/jobs/{id}/issue` answer `503` when
  the Tracker's credential is refused, and `422` for a key-only link to a
  GitLab issue that moved. A GitLab Tracker refuses a label with a comma.
- An issue title is shortened to 255 characters on GitLab and Forgejo, to
  256 on GitHub and to 512 on a plugin.
- Repos that existed keep `github.com`. A Repo created after the upgrade whose
  uploads are JUnit only gets no source link until an upload names a Forge, a
  forge Tracker is its default, or its Source forge is set.

## Dashboard telemetry

Dashboard telemetry is optional in 0.6 and off by default. To turn it on, set
`OTEL_EXPORTER_OTLP_ENDPOINT` (or a traces endpoint) and
`FLAKERADAR_OTEL_DASHBOARD=true`. Without trace export the dashboard setting has
no effect and start-up logs a warning. No migration is needed. See
[Dashboard telemetry](telemetry.md#dashboard-telemetry).
