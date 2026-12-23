# Upgrading to 0.6

Version 0.6 moves Issue links and remembered closes to Trackers and replaces the
`github_issue_*` response fields with an `issue` object.

## Before you start

1. Stop every FlakeRadar server that runs 0.5.0 or older. The migration drops
   columns that those servers read.

2. Back up the database. The backup is the only rollback path:

   ```bash
   pg_dump -U flakeradar -d flakeradar --clean --if-exists > flakeradar-before-0.6.sql
   test -s flakeradar-before-0.6.sql
   ```

3. Set `FLAKERADAR_ENCRYPTION_KEY` and back up the key. Keep the key that the
   0.5 install already uses for 2FA when one is set. Credentials are stored
   encrypted with it, so set it before the first 0.6 start:

   ```bash
   # only when the 0.5 install has no key yet
   export FLAKERADAR_ENCRYPTION_KEY="$(openssl rand -base64 32)"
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

5. Unset `FLAKERADAR_GITHUB_TOKEN` and `FLAKERADAR_GITHUB_ISSUE_LABEL`. Any old
   name that is still set stops start-up and names its replacement or the
   Trackers page; the old token is not imported.

6. Start the 0.6 server. It runs the migration in one transaction. If the
   migration fails, the database keeps the 0.5 schema and rows.
   The migration creates a default GitHub Tracker only when a legacy Issue link
   or remembered close exists. An install with neither has no Tracker yet.

7. Enter the GitHub token on the default GitHub Tracker on the Trackers page.
   Add a GitHub Tracker first when the list is empty.

8. Set the label on that Tracker when the old label was not `flakeradar`.

A 0.5.0 server does not start against a database that 0.6 migrated:
`sea-orm-migration` stops with `Migration file of version '...' is missing`
when the database has a newer migration than the server knows. Do not start an
older server after 0.6 migrated the database. To roll back, stop 0.6, restore
the backup, and start 0.5.0.

Until you enter the token, links are kept, and nothing is filed or checked.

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
  `forge_kind`, `forge_address`, `effective_forge_kind` and
  `effective_forge_address`.
- Repos that existed keep `github.com`. A Repo created after the upgrade whose
  uploads are JUnit only gets no source link until a forge Tracker is its
  default or its Source forge is set.
