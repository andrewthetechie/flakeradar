# API reference

This page lists each HTTP endpoint of FlakeRadar. The server also serves the
OpenAPI specification at `/openapi.json`, and a read-only reference at `/docs`.
The `/docs` page renders the specification with Redoc and sends requests only
to this server. It has no interactive "try it" console.

## Authentication

Every protected request needs a credential. [Who may do what](access.md#who-may-do-what)
lists the open routes and each action by Caller kind. [Users, tokens and Scopes reference](access-reference.md)
defines the Callers, Access levels, Scopes, and response rules.

- A **User** signs in with a password or through the configured identity provider. The answer sets the session cookie
  `flakeradar_session`, or `__Host-flakeradar_session` when
  `FLAKERADAR_PUBLIC_URL` is an `https` origin. The dashboard UI, `/account`,
  and the admin endpoints need a User session. MCP clients sign in as Users
  through [OAuth](mcp.md). See [Identity provider login](access.md#identity-provider-login).
- Send an **API token** in the `X-API-Key` header, or in `Authorization:
  Bearer`. The Auth column states the minimum Access level. `read` needs a
  Scope that contains the Repo. `write` needs `write` access and a Scope that
  contains the Repo. API tokens never administer.
- `/mcp/` accepts only an OAuth access token of a User. It refuses API tokens
  and session cookies.

Create an API token on `/admin/tokens`. See
[API tokens](access.md#api-tokens). For example:

```bash
curl -H "X-API-Key: $FLAKERADAR_TOKEN" \
  "https://flakeradar.example.com/api/quarantine?repo=acme/app&project=backend"
```

Without a valid credential an endpoint answers `401`. A valid credential
without the required level answers `403`. A by-id read or write of an existing
row outside the Caller's Scope answers `404`, as a missing id does. A list,
count or search covers only the Repos in the Scope. A query that names a Repo
outside the Scope returns no rows or zero counts. The failures endpoint answers
`404` for a Repo outside the Scope. An upload outside the Scope answers `403`.

## Authentication, account and admin endpoints

| Endpoint | Auth | Purpose |
|---|---|---|
| `GET /api/auth/state` | open | The signed-in User, setup state, 2FA and captcha availability, the provider button when configured, and admin warnings |
| `POST /api/auth/login` | open | Sign in with a username and password. Answers `totp_required` when the User has 2FA |
| `POST /api/auth/login/totp` | open | Exchange a login ticket and an authenticator code or recovery code for a session |
| `POST /api/auth/link` | open | Name the User of a single-use link without using it. The body is `{"token": str}`. Answers `404` when the link is unknown, used, or expired, and `429` over the limit |
| `POST /api/auth/oidc/start` | open | Start a provider login. The body is `{"next"?: str, "link"?: str}`. Answers `{authorize_url}` and sets the browser-binding cookie. Answers `404` when provider login is off or the link is unusable, `502` or `503` when the provider fails, and `429` over the limit |
| `GET /api/auth/oidc/callback` | open | Complete a provider login and set the session cookie. Refusals redirect to `/login?provider_error=<code>`. Answers `429` over the limit |
| `GET /api/auth/captcha` | open | An ALTCHA challenge after repeated failures on HTTPS |
| `POST /api/auth/logout` | User session | End the current session |
| `POST /api/telemetry/browser` | User session and matching `Origin` | Send one batch of dashboard telemetry. The body is limited to 64 KiB and each User and the process have a rate limit. Answers `204`, also when dashboard telemetry is off, `403` for an API token or another `Origin`, `413` over the size limit and `429` over a limit. See [Dashboard telemetry](telemetry.md#dashboard-telemetry) |
| `POST /api/account/password` | User session | Change the User's password and end other sessions. A federated User answers `409` |
| `POST /api/account/totp/start`, `/confirm`, `/disable` | User session | Start, confirm, or turn off 2FA for the User. A federated User answers `409` |
| `GET /api/account/sessions`, `DELETE /api/account/sessions/{id}` | User session | List or end the User's sessions |
| `GET /api/account/activity` | User session | The User's sign-ins, sign-outs, and MCP events |
| `GET /api/account/mcp-clients`, `DELETE /api/account/mcp-clients/{id}` | User session | List or disconnect the User's MCP clients |
| `GET /api/admin/users`, `POST /api/admin/users` | admin User session | List or create Users. A create without `password` makes a federated User waiting for a link |
| `GET`, `PATCH`, `DELETE /api/admin/users/{id}` | admin User session | Read, update, or delete a User |
| `POST /api/admin/users/{id}/disable`, `/enable` | admin User session | Disable or enable a User |
| `POST /api/admin/users/{id}/link` | admin User session | Create or replace the User's single-use sign-in link and answer `{url, expires_at}`. Answers `409` when provider login is not configured |
| `DELETE /api/admin/users/{id}/link` | admin User session | Cancel the User's unused sign-in link. Answers `204`, or `404` when no link is active |
| `POST /api/admin/users/{id}/password`, `/totp/reset` | admin User session | Set a User's password or reset their 2FA. Setting a password on a federated User converts it to a local User. A 2FA reset for a federated User answers `409` |
| `GET /api/admin/tokens`, `POST /api/admin/tokens` | admin User session | List or create API tokens |
| `GET`, `PATCH /api/admin/tokens/{id}` | admin User session | Read or update an API token |
| `POST /api/admin/tokens/{id}/rotate`, `/revoke` | admin User session | Add a new token secret or revoke the token |
| `GET /api/admin/audit`, `/api/admin/audit/reads` | admin User session | List Audit entries or daily read counts |
| `GET /api/admin/audit.csv` | admin User session | Download matching Audit entries as CSV |
| `GET`, `PUT /api/admin/group-mappings` | admin User session | List the Group mapping rules, or save the rules with the preview and the earlier rules they replace. A save applies the rules to every Federated User. See [Group mapping](access.md#group-mapping) |
| `POST /api/admin/group-mappings/preview` | admin User session | Count the Users and admins that saving these rules changes. A rule field problem answers `422` |
| `GET /api/admin/trackers`, `POST /api/admin/trackers` | admin User session | List Trackers with counts or create one |
| `GET`, `PATCH`, `DELETE /api/admin/trackers/{id}` | admin User session | Read, change, or delete one Tracker |
| `PUT /api/admin/trackers/{id}/credential` | admin User session | Replace the Tracker credential |
| `POST /api/admin/trackers/{id}/disable`, `/enable`, `/test` | admin User session | Disable, enable, or test the Tracker connection |
| `GET /api/admin/repos` | admin User session | List Repo Tracker assignments |
| `PUT /api/admin/repos/assignment?repo=` | admin User session | Choose a Repo's Tracker, Destination and Source forge. See [Repo assignment](#repo-assignment). |

## Ingest

| Endpoint | Auth | Purpose |
|---|---|---|
| `POST /api/ingest?repo=&project=&root=&line_base=&commit_sha=&branch=&ci_run_id=&ci_run_attempt=&ci_job_id=&pipeline=&default_branch=&forge_kind=&forge_address=` | `write` | Put a JUnit XML report in the queue. The body is the raw XML or a multipart `report` field, 20 MB maximum. The optional Forge pair names the Forge for source links: `forge_kind` is `github`, `gitlab` or `forgejo`, and `forge_address` is an absolute `http://` or `https://` web address without a username, password, query or fragment, at most 2048 characters. A blank value counts as absent. Send both or neither: a kind without an address, or an address without a kind, answers `422` and stores nothing. The newest upload that names a Forge wins for the Repo. An upload without one leaves the stored upload Forge. The server checks the credential, the Access level, and the Scope before it reads the body. Returns `202` with `{report_id, status, duplicate}`. `duplicate` is `true` when an identical upload with the same identity was already stored. The response then gives that report, and FlakeRadar stores no new one. See [Retried uploads](ci-integration.md#retried-uploads). |
| `POST /api/ingest/pipeline` | `write` | Put a pipeline report (JSON) with `jobs` in the queue. The server checks the credential and Access level before it reads the body. Returns `202`. See [Other CI providers](ci-integration.md#other-ci-providers). |

[CI integration](ci-integration.md#other-ci-systems) describes each ingest
parameter.

## Reports

For refused or failed reports, see the
[runbook](runbooks/failed-reports.md).

| Endpoint | Auth | Purpose |
|---|---|---|
| `GET /api/reports/{id}` | `read` | The status of one report (`pending`, `processed` or `failed`), its counts, and its error. |
| `GET /api/reports?status=&limit=` | `read` | Recent reports, newest first. |
| `GET /api/reports/summary` | `read` | `{pending, failed}` |
| `POST /api/reports/{id}/retry` | `write` | Put a failed report back in the queue with a new automatic-retry budget. `retry_count` goes back to `0`, whatever the earlier retries were. `409` for a report that has not failed. `404` when it does not exist. |
| `DELETE /api/reports/{id}` | `write` | Dismiss a failed report by deleting it. Returns `204`. `409` for a report that has not failed. `404` when it does not exist. |

## Tests

| Endpoint | Auth | Purpose |
|---|---|---|
| `GET /api/tests?repo=&project=&include_stable=&sort=&page=&page_size=&file=&category=&q=&quarantined=&acknowledged=&has_issue=&new_within_days=&new=` | `read` | The paginated leaderboard. See [Leaderboard filters](#leaderboard-filters). |
| `GET /api/tests/{id}/history?limit=` | `read` | One Test: its location, source permalink on the Repo's Forge when known, last failing commit, executions with failure details, jobs from its runs, `score_history` (90 days), `clean_streak` and `trend`. |
| `GET /api/summary?repo=&project=` | `read` | Dashboard tiles for tests. `executions_30d` and `failures_30d` are the sums of score history over the last 30 days. `total_runs` counts each CI run ingested. `category_counts` gives the number of flaky and suspect tests for each likely cause. |
| `POST /api/tests/{id}/quarantine` | `write`, User session | Set or clear quarantine. The body is `{"quarantined": bool, "reason"?: str (max 500), "expires_in_days"?: int (1 to 365)}`. The response is the test, with `quarantine_reason` and `quarantine_expires_at`. Removing the quarantine clears the reason and the expiry. |
| `POST /api/tests/{id}/acknowledge` | `write`, User session | Set or clear an acknowledgement. The body is `{"acknowledged": bool, "reason"?: str (max 500), "days"?: int (1 to 30)}`. When `acknowledged` is `true`, the request must include `days`. When it is `false`, the server ignores `reason` and `days`. The response is the test, with `acknowledged_until` and `acknowledge_reason`. `acknowledged` `false` clears both. `404` for a test that does not exist. |
| `GET /api/quarantine?repo=&project=` | `read` | The quarantined tests of one repo and project, for the test runner. Each item has `reason` and `expires_at`. See [Quarantine](concepts.md#quarantine). |
| `PUT /api/tests/{id}/issue?replace=` | `write` | Link an issue filed elsewhere. The body is `{"key"?: str, "url"?: str, "number"?: int}`: pass a key (such as `#12`) or a URL, or the legacy numeric `number`. The issue must be on the Repo's Tracker, in the Repo itself or in its Destination. A credentialled Tracker reads the issue before storing the link; when it cannot answer the route answers `503` and stores nothing. The request answers `409` when a different issue has a link and `replace` is not `true`. See [Issues filed elsewhere](github-issues.md#issues-filed-elsewhere). |
| `DELETE /api/tests/{id}/issue` | `write` | Unlink the issue of a test. |

Each test execution has `attempt` and `failure_category`. `attempt` is 0 for
the first try in its run.

### Leaderboard filters

These parameters of `GET /api/tests` filter and sort the leaderboard:

- `sort` is `score` (the default), `last_seen`, `proven` or `impact`. `impact`
  lists the tests that broke the most CI runs first.
- `category` filters by likely cause.
- `q` (200 characters maximum) filters by a literal substring of the name,
  classname or file. It includes stable tests.
- `quarantined=true` lists each quarantined test, including stable tests.
- `acknowledged=true` lists each acknowledged test, including stable tests.
- `has_issue` filters by live Issue link.
- `new_within_days` (1 to 90) lists only new flaky tests, which are tests that
  became flaky in the last N days. It shows only flaky tests.
- `new=true` lists each test first seen within `NEW_TEST_DAYS` days. Listed tests
  carry `first_seen_at`, and report `new` when that timestamp is within the
  window. It includes stable tests. This is not `new_within_days`, which lists
  tests that became flaky recently and shows only flaky ones.

A `project` filter needs `repo`.

### Impact fields

Every answer that returns a test carries them: the leaderboard, a search hit, the
history, and the test of a quarantine, acknowledgement or issue-link response. All
three count the last 30 days only.

- `impacted_runs` is the number of distinct CI runs with a `failed` or `error`
  execution of the test in the window. Runs with no CI run id do not add to it.
- `impacted_branches` is the number of those runs' branches other than the repo's
  default branch. It is `0` while the default branch is unknown.
- `time_lost_seconds` is the total duration of those failing executions, in seconds.

An execution in a run flagged as
[suspected infrastructure](concepts.md#suspected-infrastructure) counts in none of
the three, because such a run is not the test's cost. `sort=impact` ranks by
`impacted_runs`, and then by score.

## Jobs

| Endpoint | Auth | Purpose |
|---|---|---|
| `GET /api/jobs?repo=&include_stable=&sort=&page=&page_size=&q=&pipeline=&has_issue=&acknowledged=&new_within_days=` | `read` | The jobs leaderboard for a repo, worst first. `q` (200 characters maximum) filters by a literal substring of the job or pipeline name and includes stable jobs. `pipeline` filters by the exact pipeline name. `has_issue` filters by live Issue link. `acknowledged=true` lists each acknowledged job, including stable jobs. `acknowledged=false` lists jobs with no live acknowledgement. `new_within_days` (1 to 90) lists only new flaky jobs, those that became flaky in the last N days. It shows only flaky jobs. `sort` is `score` (the default), `last_seen`, `proven` or `impact`, which lists the jobs that broke the most CI runs first. Every job answer also carries `impacted_runs`, `impacted_branches` and `time_lost_seconds`, defined as [for a test](#impact-fields). The counts cover the last 30 days, from the job's unexplained failed executions only. That is the same rule the job score uses, so a failure that a failing test explains costs the job nothing. Its `time_lost_seconds` sums `completed_at - started_at` over those executions that have both timestamps. |
| `GET /api/jobs/summary?repo=` | `read` | Job summary tiles, and `pipelines`: the sorted, distinct pipeline names of the scope. The scope is that repo, or all repos without `repo`. `job_executions_30d` and `job_failures_30d` are the sums of job score history over the last 30 days. |
| `GET /api/jobs/{id}/history?limit=` | `read` | One job: recent job executions, each marked `passed`, `failed`, `explained` or `skipped`, with the tests that explain them, `score_history` (90 days), `clean_streak` and `trend`. |
| `POST /api/jobs/{id}/acknowledge` | `write`, User session | Set or clear an acknowledgement. The body is `{"acknowledged": bool, "reason"?: str (max 500), "days"?: int (1 to 30)}`. When `acknowledged` is `true`, the request must include `days`. When it is `false`, the server ignores `reason` and `days`. The response is the job, with `acknowledged_until` and `acknowledge_reason`. `acknowledged` `false` clears both. `404` for a job that does not exist. |
| `PUT /api/jobs/{id}/issue?replace=`, `DELETE /api/jobs/{id}/issue` | `write` | The same as for a test, for a Job of any CI provider. |

## CI runs

| Endpoint | Auth | Purpose |
|---|---|---|
| `GET /api/ci-runs/{ci_run_id}/failures?repo=&ci_run_attempt=` | `read` | The failing tests and failed jobs of one CI run attempt, with the current tier of each and the report counts of the attempt. See [Failures of one CI run](ci-integration.md#failures-of-one-ci-run). |

## Repos and admin

| Endpoint | Auth | Purpose |
|---|---|---|
| `GET /api/repos` | `read` | Repos with their projects. |
| `DELETE /api/repos?repo=` | admin User session | Delete a repo and all its data. See [Delete a repo or a project](#delete-a-repo-or-a-project). |
| `DELETE /api/repos/projects/{project}?repo=` | admin User session | Delete one project of a repo and its data. |

### Repo assignment

`GET /api/admin/repos` lists each Repo's choice, effective Tracker and
Destination, manual Source forge and newest upload Forge. It also gives the
effective Source forge and its `effective_forge_source` (`manual`, `tracker`,
`upload` or `pipeline`). The answer carries `forge_kind`, `forge_address`,
`upload_forge_kind`, `upload_forge_address`, `effective_forge_kind`,
`effective_forge_address` and `effective_forge_source`.
`PUT /api/admin/repos/assignment?repo=` takes a body with
`use_default_tracker`, `tracker_id`, `destination`, `forge_kind`,
`forge_address` and `clear_upload_forge`.

Every PUT replaces `use_default_tracker`, `tracker_id` and `destination`; send
the current choice as well as any change. `destination` may not contain a `.`,
`..` or empty path part. A Tracker's `default_destination` follows the same
rule. The Forge pair is `github`, `gitlab` or `forgejo` with an
absolute `http://` or `https://` web address, without a username, password,
query or fragment. Send both Forge fields to set them, both as `null` to clear
them, or omit both to keep them. Any other combination answers `422` with
`forge_kind and forge_address must be set or cleared together`.
`clear_upload_forge: true` clears the upload Forge pair; the next JUnit upload
that names a Forge sets it again. The response carries the stored `forge_kind`
and `forge_address`, the newest upload Forge, and the `effective_forge_kind`,
`effective_forge_address` and `effective_forge_source` that
[Source links](github-issues.md#source-links) use.

### Delete a repo or a project

FlakeRadar creates a repo or a project on its first upload, and deletes one
only through these admin endpoints. They need an admin User session, never an
API token. The admin UI at `/admin/repos` has a `Delete repo` button for each
Repo and a `Delete project` button for each Project, each behind a typed
confirmation.

A repo delete clears these rows in one transaction:

- all its projects, tests, runs, executions and score history.
- its pipelines, jobs and job executions.
- its reports in any status, `pending` and `failed` included.
- its Issue links and remembered closes.

Both delete routes take the Repo name in the required `repo` query parameter,
percent-encoded when it has more than one part, such as
`group%2Fsub%2Fapp`. A nested Repo name works raw or encoded. Missing or
invalid `repo` answers `422`. FlakeRadar normalizes the name, so `ACME/App`
deletes `acme/app`. An unknown repo gives `404`. The response is
`{repo, deleted: {tests, executions, jobs, reports}, issue_keys}`.

A project delete clears the tests, runs, executions, score history and
reports of that project, in any status. The repo, its other projects, and its
pipelines and jobs stay. Thus `jobs` is always `0`, and `issue_keys` lists only
the issues of the deleted tests, never the issue of a job. An unknown project
gives `404`. The response is
`{repo, project, deleted: {tests, executions, jobs, reports}, issue_keys}`.

`issue_keys` lists each live Issue link key that the deleted tests and jobs
point at. It is empty when the deleted rows had no link. FlakeRadar treats the
two kinds of link differently:

- An issue that FlakeRadar filed would otherwise stay open, with source links
  that now give 404. Through each affected Tracker, FlakeRadar comments on the
  issue and then closes it after the delete commits. This is best effort.
  FlakeRadar logs a Tracker failure, does not report it, and does not change the
  response.
- An issue that a person linked is never changed. FlakeRadar does not comment
  on it or close it. It only lists the issue, so that you can close it.

A disabled Tracker or one without a readable credential makes no call. You must
then close all the issues yourself, also the issues that FlakeRadar filed.

The admin UI at `/admin/repos` has the delete buttons. The MCP server has no
delete tool. Deleting data is an admin task.

## Health and metrics

| Endpoint | Auth | Purpose |
|---|---|---|
| `GET /api/health` | open | Liveness probe. |
| `GET /api/health/ready` | open | Readiness. `200` with `{database, processor_leader, pending_reports, oldest_pending_age_seconds}` when `SELECT 1` succeeds. `503` with `{"database": false}` when the database is not available. `processor_leader` is `true` when any database session holds the report processor lock, including a session that is not FlakeRadar. A missing report processor leader shows in the body, not as `503`. |
| `GET /metrics` | `read`, Scope all Repos | Prometheus gauges for the report queue, processor leadership, test and job tiers, and the last processed report. See [Monitoring](monitoring.md). |

## OAuth (MCP sign-in)

| Endpoint | Auth | Purpose |
|---|---|---|
| `GET /.well-known/oauth-protected-resource` | open | Protected Resource Metadata for `/mcp/`. The `/mcp` suffix form also answers. |
| `GET /.well-known/oauth-authorization-server` | open | Authorization Server Metadata for the issuer. |
| `POST /oauth/register` | open | Dynamic Client Registration for a public client. The body is JSON (`Content-Type: application/json`). Rate limited. |
| `POST /oauth/token` | open | Exchange an authorization code with PKCE, or rotate a refresh token. Form encoded. A refresh for a federated User after the provider-login age answers `400` with `invalid_grant`. The connection works again after that User signs in through the provider |
| `POST /oauth/revoke` | open | Revoke an OAuth access or refresh token. Form encoded. |
| `GET /api/oauth/authorize` | User session | Read one authorization request for the approval page. The page shows its `400` detail and never redirects. |
| `POST /api/oauth/authorize` | User session | Approve or deny the request. The answer carries `{redirect_to}`. |

These endpoints answer `404` when `FLAKERADAR_PUBLIC_URL` cannot be an issuer. See [MCP server for agents](mcp.md).

## MCP

| Endpoint | Auth | Purpose |
|---|---|---|
| `/mcp/` | OAuth access token | The MCP server. See [MCP server for agents](mcp.md). |
