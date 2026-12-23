# Upgrading to 0.6

Version 0.6 moves Issue links and remembered closes to a default GitHub Tracker
and replaces the `github_issue_*` response fields with an `issue` object.

## Before you start

1. Stop every FlakeRadar server that runs 0.5.0 or older. The migration drops
   columns that those servers read.

2. Back up the database. The backup is the only rollback path:

   ```bash
   pg_dump -U flakeradar -d flakeradar --clean --if-exists > flakeradar-before-0.6.sql
   test -s flakeradar-before-0.6.sql
   ```

3. Start the 0.6 server. It runs the migration in one transaction. If the
   migration fails, the database keeps the 0.5 schema and rows.

A 0.5.0 server does not start on the migrated database. `sea-orm-migration`
stops at start-up with a `Migration file of version ... is missing` error,
because the database holds a migration that the older server does not know.
Do not start an older server after 0.6 migrated the database. To roll back,
stop 0.6, restore the backup, and start 0.5.0.

The migration creates a default GitHub Tracker only when a legacy Issue link or
remembered close exists. On GitHub the Destination is the Repo until an admin
can set one. The GitHub token, label and filing settings keep their names, and
the token still comes from the environment.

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

- `top_flaky_tests`, `search_tests`, `get_test`, `link_issue`, `unlink_issue`
- `top_flaky_jobs`, `search_jobs`, `get_job`, `link_issue`, `unlink_issue`
- `ci_run_failures`
