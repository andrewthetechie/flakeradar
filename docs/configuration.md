# Configuration

FlakeRadar reads its settings from environment variables. Each variable has the
prefix `FLAKERADAR_`, for example `FLAKERADAR_DATABASE_URL`. FlakeRadar also reads a
`.env` file from the working directory. A variable in the process environment
overrides the same variable in `.env`. A missing `.env` file is not an error.
[`.env.example`](../.env.example) lists the common settings with comments.

FlakeRadar checks each value at start-up. A value outside the meaning of its
setting stops the process with an error that names the variable. Examples are a
NaN or out-of-range score decay, a score window below 1, a negative retention
window, and a poll of 0. FlakeRadar does not score with a value that nobody
meant.

## Settings

The table gives each name without the `FLAKERADAR_` prefix.

| Variable | Default | Meaning |
|---|---|---|
| `PUBLIC_URL` | empty | The public origin of this instance, for example `https://flakeradar.example.com`. The server reads it as a URL, so the scheme and host are case-insensitive and it drops a default port. A set value that is not an `http://` or `https://` URL, such as `flake.example.com`, stops start-up. Session cookies are `Secure` on an `https` origin and use the `__Host-` name. Notification and comment links use it. MCP sign-in uses it as the OAuth issuer, so it needs an `https://` URL, or an `http://` URL on `localhost`, `127.0.0.1` or `[::1]`. Identity provider login also needs an `https://` origin, or `http://` on `localhost`, `127.0.0.1` or `[::1]`, with no path. Behind an HTTPS proxy, an unset value leaves cookies without `Secure`, turns off the captcha and makes MCP sign-in answer `404`. Start-up logs a warning when the server listens beyond loopback without an `https` origin. See [HTTPS, proxies, and MCP](access-reference.md#https-proxies-and-mcp). |
| `TRUSTED_PROXIES` | empty | Comma-separated IP addresses or CIDR ranges of proxies in front of FlakeRadar. The server reads `X-Forwarded-For` only from a peer in this list. The client address feeds the Audit log `ip` field and the login rate limits. For Docker Compose with the proxy on the host, use the Compose bridge gateway: `172.18.0.1` on a host with only the default Docker network. A missing or wrong value makes every client share one login limit and one Audit log `ip`. The server logs a warning once for each of the first 8 peers that send `X-Forwarded-For` from outside the list. The warning says to add a peer only if it is your own proxy. See [HTTPS, proxies, and MCP](access-reference.md#https-proxies-and-mcp). |
| `ENCRYPTION_KEY` / `ENCRYPTION_KEY_FILE` | empty | The key that encrypts stored secrets: the authenticator secrets and Tracker credentials. It is 32 bytes in base64, from `openssl rand -base64 32`, or a file that holds that key. Without one, Users are not offered two-factor authentication and no Tracker credential can be saved. Setting both the variable and its `_FILE` form stops start-up. |
| `ENCRYPTION_KEY_PREVIOUS` / `ENCRYPTION_KEY_PREVIOUS_FILE` | empty | The old encryption key during a key change. At start-up, FlakeRadar decrypts each stored secret with this key when the current key did not seal it. It encrypts that secret again under the current key. Setting both the variable and its `_FILE` form stops start-up. See [Two-factor authentication](access-reference.md#two-factor-authentication). |
| `OIDC_ISSUER` | empty (disabled) | The OIDC provider issuer URL, for example `https://id.example.com/realms/main`. Must be `https://`, or `http://` on localhost, with no query or fragment; a path is allowed. Required when any `OIDC_*` variable is set. Partial configuration stops start-up naming the missing variable. |
| `OIDC_CLIENT_ID` | empty | The confidential OIDC client id. |
| `OIDC_CLIENT_SECRET` / `OIDC_CLIENT_SECRET_FILE` | empty | The OIDC client secret, either as the variable or in a file that holds it. Setting both stops start-up. The file form trims line breaks at the end. Never logged. |
| `OIDC_BUTTON_LABEL` | `Sign in with your organization` | The provider button label on `/login`. |
| `OIDC_SCOPES` | empty | Extra space-separated scopes beyond `openid`. Example: `profile email`. |
| `OIDC_USERNAME_CLAIM` | `preferred_username` | The ID-token claim that carries the username. 1 to 128 characters, with no control characters. |
| `OIDC_GROUPS_CLAIM` | `groups` | The ID-token claim that carries the groups list. 1 to 128 characters, with no control characters. |
| `OIDC_LOGIN_MAX_AGE_HOURS` | `24` | Hours between provider logins, a whole number from `1` to `168`. Federated sessions and MCP access stop after this age. |
| `OAUTH_CLIENT_METADATA` | `true` | Allow an MCP client to identify itself with a Client ID Metadata Document at its `https://` `client_id`. `false` disables the outbound document fetch, and such clients must register dynamically. |
| `AUDIT_RETENTION_DAYS` | `90` | How many days FlakeRadar keeps Audit log entries and daily read counts. The minimum is `1`. The retention prune deletes older rows. |
| `DATABASE_URL` | `postgresql://flakeradar:flakeradar@localhost:5432/flakeradar` | PostgreSQL only, spelled `postgresql://` or `postgres://`. The URL takes the libpq query parameters, such as `?sslmode=`. FlakeRadar sets `application_name` to `flakeradar` on every connection, which overrides an `application_name` in the URL or in `PGAPPNAME`. Docker Compose builds this URL itself. |
| `HOST` / `PORT` | `127.0.0.1` / `8000` | The address that the binary binds. The container image sets `FLAKERADAR_HOST=0.0.0.0`. |
| `DB_COMMAND_TIMEOUT_SECONDS` | `30` | The time that one SQL statement can run before PostgreSQL cancels it. |
| `DIGEST` | empty (disabled) | The weekday and the UTC hour at which the [weekly digest](notifications.md#weekly-digest) goes out, spelled `mon@09`. When it is set and `WEBHOOK_URLS` holds at least one URL, FlakeRadar posts the digest to every URL once a week at that hour, and at most once across its replicas. An unset or empty value sends no digest; any other spelling stops the process at start-up. |
| `FLAKE_THRESHOLD` | `0.30` | The score at which a test or job becomes flaky. The `/metrics` gauges count the tier state (`flaky_since`), which `FLAKE_THRESHOLD` and `RECOVER_THRESHOLD` drive. |
| `RECOVER_THRESHOLD` | `0.20` | The score below which a flaky test or job recovers, clearing its flaky state. It must not be greater than `FLAKE_THRESHOLD`: the band between the two is what stops a score that hovers at the flake threshold from changing the tier on every report ([ADR 0012](adr/0012-tier-hysteresis.md)). |
| `SCORE_WINDOW` / `SCORE_DECAY` | `50` / `0.85` | The number of executions to score, and the weight for recent executions. |
| `BROKEN_STREAK` | `5` | The number of consecutive failures on the default branch at which a test is [broken](concepts.md#broken-tests). `0` disables broken detection. |
| `NEW_TEST_DAYS` | `7` | How many days after a test is first seen it still counts as new. A test first seen within the window is reported as `new` in test and CI-run failure answers, so a recently added test can be told apart from an old test that started to flake. |
| `INFRA_FAIL_SHARE` | `0.8` | The share of a run's tests that must fail or error on their last attempt for the run to be [suspected infrastructure](concepts.md#suspected-infrastructure) and left out of scoring. A number above `0` and at most `1`. |
| `INFRA_MIN_TESTS` | `20` | The fewest distinct tests a run must hold for FlakeRadar to judge it at all. A smaller run is always scored, because a suite of 3 that fails entirely has a broken test, not a bad runner. |
| `ISSUE_MIN_SCORE` / `ISSUE_MIN_PROVEN_FLAKES` / `ISSUE_MIN_FAILURES` | `0.30` / `0` / `0` | The [filing gate](github-issues.md#filing-gate) shared by every Tracker. |
| `SYNC_BATCH` | `2000` | How many linked tests, and separately how many linked jobs, the maintenance sync checks in each run for each Tracker. The oldest checks run first. |
| `SYNC_BUDGET_SECONDS` | `20` | How many seconds one slice of an issue-state sync pass may spend on one Tracker. The sync checks the budget before each batch. It also checks the budget between the single issue reads and project probes that a batch makes. A batch that answers no row still makes one single read or probe before the budget stops it. Rows not reached stay due for the next slice. A batch left with unanswered rows goes first in the next slice once. When those rows are unanswered again, they stay due for the next pass and the pass ends. |
| `FIXED_STREAK` | `0` (disabled) | The clean streak at which FlakeRadar comments one time on the linked issue that the fix appears to hold. |
| `CLOSE_FIXED` | `false` | Also close the issue as completed when FlakeRadar posts that comment. |
| `REOPEN_DAYS` | `30` | How many days a completed close is remembered: a flake within the window reopens the issue with a comment instead of filing a new one. `0` disables reopening. |
| `WEBHOOK_URLS` | empty (disabled) | Comma-separated URLs that get [notifications](notifications.md). |
| `WEBHOOK_FORMAT` | `json` | `json` posts a list of event objects. `slack` posts `{"text": ...}` with one line for each event. |
| `WORKER_POLL_SECONDS` | `1.0` | How often the report processor checks an empty queue. |
| `MAX_REPORT_RETRIES` | `3` | How many times FlakeRadar processes a report again after a transient failure. |
| `REPORT_RETENTION_DAYS` | `7` | FlakeRadar deletes processed raw reports after this time. |
| `FAILED_REPORT_RETENTION_DAYS` | `0` | FlakeRadar keeps failed reports until a person retries or dismisses each one. Set this to delete failed reports older than this number of days. |
| `EXECUTION_RETENTION_DAYS` | `90` | FlakeRadar deletes older executions. |
| `SCORE_HISTORY_RETENTION_DAYS` | `365` | FlakeRadar deletes older daily score history rows. |
| `PRUNE_INTERVAL_SECONDS` | `3600` | How often retention runs. |
| `PRUNE_BATCH` | `5000` | How many rows one retention round deletes from each table. |
| `PRUNE_TIME_BUDGET_SECONDS` | `60` | The time limit of one retention run. The next run continues from where the last run stopped. |
| `OTEL_DASHBOARD` | `false` | Turn on [dashboard telemetry](telemetry.md#dashboard-telemetry): the dashboard sends page load, API call and browser error records to this FlakeRadar instance, which checks them and exports them to the collector. It needs trace export (`OTEL_EXPORTER_OTLP_ENDPOINT` or `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`) and `OTEL_TRACES_EXPORTER` not `none`; without trace export it is off, with a warning. A value that is not a boolean stops start-up. The login page sends nothing. |
| `CORS_ORIGINS` | `http://localhost:5173` | The origin of the frontend dev server. |

## Identity provider login

Leave every `OIDC_*` variable empty to keep password login only. When you set any
`FLAKERADAR_OIDC_*` variable, start-up requires `OIDC_ISSUER`,
`OIDC_CLIENT_ID`, and one of `OIDC_CLIENT_SECRET` or `OIDC_CLIENT_SECRET_FILE`.
It also requires a `FLAKERADAR_PUBLIC_URL` that is an `https://` origin or
`http://` on localhost. An incomplete or invalid value stops start-up and names
the variable. The message never includes the client secret. See
[Set up an identity provider](oidc/index.md) for the shared steps, the provider
guides and Group mapping, and [Identity provider login](access.md#identity-provider-login)
for Users and links.

## Encryption key

The encryption key protects the authenticator secrets and the Tracker
credentials. Without `FLAKERADAR_ENCRYPTION_KEY`, users cannot turn on 2FA and no
Tracker credential can be saved. A user who has 2FA on is always asked for the
second step, also when the key is missing or wrong.

If the server cannot read its secrets, follow
[The encryption key is lost or changed](runbooks/encryption-key.md).

To change the key, set the new one as `FLAKERADAR_ENCRYPTION_KEY` and the old one as
`FLAKERADAR_ENCRYPTION_KEY_PREVIOUS`, then restart. FlakeRadar encrypts every secret
and Tracker credential again at start-up, so nobody enrolls again and no credential
is lost. After that start, `FLAKERADAR_ENCRYPTION_KEY_PREVIOUS` is no longer needed.

With more than one server, do not remove the old key after a rolling restart. A
server that still has only the old key can turn on 2FA with it after the other
servers have encrypted the secrets again. Do these steps:

1. Restart all servers with both keys.
2. When no server with only the old key runs, restart all servers one more time
   with both keys.
3. Remove `FLAKERADAR_ENCRYPTION_KEY_PREVIOUS`, then restart.

If FlakeRadar cannot read stored secrets, it logs an error with the number of
users, shows admins a warning and sets the
`flakeradar_totp_unreadable_secrets` metric. Recovery codes still work. To
repair it, give the right key back. If the key is lost, reset 2FA for each user
on the admin page, or with `flakeradar admin reset-password <name> --clear-2fa`.

## Login limits

FlakeRadar limits password, code and recovery code attempts for each client
address, and for each username from one address. Over a limit it answers `429`
with `Retry-After`. The sign-in password, authenticator codes, recovery codes
and the account pages each have their own limits. IPv6 clients are counted by
their /64, and each /48 has a second, higher limit. Making a captcha challenge
is limited by address too.

No limit for a username alone blocks anyone, so one client cannot lock another
out. After 3 failures for a username or an address, a login also needs a
proof-of-work captcha. The captcha needs HTTPS, so it is used only when
`FLAKERADAR_PUBLIC_URL` is an `https` origin. On plain HTTP the address
limits are the only limits, and guesses from many addresses add up.

After 20 wrong authenticator codes for one user in 24 hours, FlakeRadar checks
no more codes for that user until the window passes. A recovery code still
works, sessions that are open stay open, and an admin 2FA reset lifts the block.
The admin page's user data shows it as `second_factor_blocked`, and the Audit
log records `totp.blocked`. This count is in the database.

A server hashes at most 4 passwords at once and holds a short queue. When the
queue is full it answers `503` with `Retry-After`. Captcha challenges have the
same bound.

FlakeRadar holds the other limits in memory in each process and starts empty after a
restart. Link preview, provider login start, and provider login callback each
have a separate one-address limit. Behind a reverse proxy, set
`FLAKERADAR_TRUSTED_PROXIES` to the proxy peer, or all users share one address
limit. One client can then make every sign-in answer `429` or ask for a captcha.

## OpenTelemetry

FlakeRadar exports nothing until you set `OTEL_EXPORTER_OTLP_ENDPOINT`. It
reads the standard `OTEL_` variables, not `FLAKERADAR_` ones. See
[OpenTelemetry](telemetry.md) for the variables and the data that leaves the
server.

## Logs

FlakeRadar writes logs to stdout. The default level is `info`. `RUST_LOG`
overrides it with the filter syntax of `tracing`:

- `RUST_LOG=warn` gives fewer lines.
- `RUST_LOG=debug` adds detail.
- `RUST_LOG=info,sqlx=debug` adds the SQL statements and nothing else.

FlakeRadar logs SQL statements at `debug`, not at the `info` level of the
driver. At `info`, on a demo install with demo data, 1,546 of 1,605 log lines
were SQL statements. The other lines were difficult to find.
