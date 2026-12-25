# Users, tokens and Scopes reference

This page defines the Caller kinds, Access levels, Scopes, sessions, login limits, 2FA keys, and Audit entries. [Users, tokens and Scopes](access.md) gives the operator procedures and the action table.

## Caller kinds

One resolver turns each request into a Caller. A Caller carries an identity, an Access level, a Scope, and optional MCP client and token secret fields.

| Caller | Credential | Used by |
|---|---|---|
| User | Session cookie from a password or provider sign-in | Browser sessions |
| API token | `X-API-Key` header, or `Authorization: Bearer` | CI systems, scripts, Prometheus |
| User through MCP | OAuth access token as `Authorization: Bearer` | `/mcp/` only |
| CLI | Direct database connection | `flakeradar admin` commands |
| System | No request | Server tasks, such as a scheduled prune |
| Anonymous | No credential | Open routes only |

The server checks an API token when a request carries `X-API-Key` or `Authorization: Bearer <secret>`. It ignores other `Authorization` schemes, such as the Basic credential that a proxy adds. An invalid, empty, expired, or revoked credential answers `401`.

The session cookie is `flakeradar_session` over HTTP, and `__Host-flakeradar_session` when `FLAKERADAR_PUBLIC_URL` is an `https` origin. The cookie has `HttpOnly`, `SameSite=Lax`, `Path=/`, and `Secure` on HTTPS. A cookie-authenticated request that changes state must carry an `Origin` header. The header must match the origin of `FLAKERADAR_PUBLIC_URL`, or the scheme and `Host` header when `FLAKERADAR_PUBLIC_URL` is empty. A missing or foreign `Origin` answers `403`.

Open routes are `/api/health`, `/api/health/ready`, `/api/auth/state`, `/api/auth/login`, `/api/auth/login/totp`, `/api/auth/logout`, `/api/auth/captcha`, `/api/auth/link`, `/api/auth/oidc/start`, and `/api/auth/oidc/callback`. The static UI pages and assets, `/openapi.json`, `/docs`, and the OAuth discovery documents are also open. The `/setup` page and `/login` page are part of the static UI. The OAuth endpoints answer `404` when `FLAKERADAR_PUBLIC_URL` cannot be an issuer. In that state, `/mcp/` refuses every request with `401`.

## Access levels

| Level | May do |
|---|---|
| `read` | Read Repo data and the quarantine list inside the Scope. Read `/metrics` when the Scope covers all Repos. |
| `write` | All `read` actions. Upload Reports, link and unlink issues, retry and delete failed Reports inside the Scope. A User also quarantines and acknowledges Tests and Jobs inside the Scope. |
| `admin` | All `write` actions. Manage Users and API tokens, manage Trackers and Repo Tracker assignment, read the Audit log, and delete Repos and Projects. An admin always has all Repos. |

An API token has `read` or `write` access, never `admin`. Quarantine and acknowledge need a User session at `write` level or higher. An API token that tries them gets `403` with `This credential cannot make that decision`.

## Scopes

A Scope is `all` or a set of Repo names. `all` includes every Repo, also a Repo created later. A name in a list uses a Repo path of two or more parts, such as `owner/name` or `group/subgroup/name`. FlakeRadar trims spaces, lowercases each name, and keeps one copy of a duplicate.

A Scope entry may name a Repo that has no data yet. The Repo enters the Scope when its first Report arrives.

A User and an API token both use a Scope. A `repos` list without `all_repos` sets `all_repos` to false on create and on PATCH. `all_repos: true` with a non-empty `repos` list answers `422`. An admin User always has a Scope of all Repos. A request that names Repos for an admin answers `422`.

## Response rules

- A request with no valid credential on a protected route answers `401`.
- A valid credential below the required Access level answers `403`.
- A list, count or search covers only the Repos in the Scope. A query that names a Repo outside the Scope returns no rows or zero counts. The failures endpoint answers `404` for a Repo outside the Scope, as it does for an unknown Repo.
- A read or write by id of an existing row outside the Scope answers `404`, as a missing id does. The server then hands the denial to a bounded background path. That path runs the in-memory refusal limit and looks up the Repo. It then writes one `denied` entry. The entry names the Caller, address, action, Repo, and target (`test:<id>` or `job:<id>` for those rows). An id that does not exist leaves no entry of its own. A window can spend all its lookups without finding a row. It then writes one entry without a Repo or a target. That entry names the Caller and, on the next flush, the number of requests counted after it. Work the path drops counts as suppressed.
- An upload for a Repo outside the Scope answers `403` with `This credential does not cover that Repo.`, whether or not the Repo exists.
- `GET /metrics` needs a Scope of all Repos. A narrower Scope answers `403` with `This endpoint requires a Scope of all Repos`.
- A path with a final `/` normally redirects to the path without it. When that redirect could leave the origin, the server answers `404`.
- `/mcp/` accepts only an OAuth access token of a User. It refuses an API token and a session cookie with `401`. It sends a `WWW-Authenticate` header with the resource metadata URL when a valid issuer exists.

## Users and passwords

A username is 1 to 100 characters with no control characters. FlakeRadar trims spaces at either end. Uniqueness ignores case, so `Ada` and `ada` are the same username. There is no email address.

A password has at least 12 characters and at most 1,024 bytes in UTF-8. A character outside ASCII takes two or more bytes. A password needs a letter, a digit, and a special character. A special character is any character that is not alphanumeric and is not a control character. The server hashes passwords with Argon2id. A password never appears in an argument, log line, Debug output, error, or Audit entry.

A User created on `/admin/users`, or given a new password on that page, has `must_change_password` set. Every protected route except `/api/auth/*`, `/api/account/password`, `/api/health`, and `/api/health/ready` answers `403` with `code: "password_change_required"` until the User changes the password. A User created or reset with the CLI has `must_change_password` set to false.

When a User changes the password, the new password must differ from the current one. The server answers `422` otherwise. This rule also applies to the forced change after the first sign-in.

A User id is never reused. A User delete clears the sign-in, sessions, 2FA enrollment, recovery codes, login tickets, and MCP grants. Audit entries remain readable with the User id and the username as it was.

Each User has one login method. A local User has a password. A federated User has one provider identity and no password, 2FA or recovery codes. The database refuses a User with both a password and an identity. A federated User who waits for a first link has neither and cannot sign in. A password attempt for a federated User answers the same `401` as a wrong password. The account password and 2FA routes, and an admin 2FA reset, refuse a federated User with `409` and `This User signs in through the identity provider`. Setting a password, by an admin or the CLI, converts a federated User to local, deletes the provider identity, and ends sessions and MCP connections.

The last active admin rule: the server refuses to delete, disable, or demote an active local admin when no other active local admin exists. It answers `409` with `cannot remove, disable or demote the last active admin`. An active local admin is a User at `admin` access level with a password and `disabled_at` empty. A federated admin does not count. Converting the last active local admin to federated by a link is also refused.

A request that demotes an admin must name the new Scope with `all_repos` or `repos`. The server answers `400` otherwise. A `repos` list alone sets the Scope to those Repos.

## Group mapping

Group mapping rules live in `group_mappings` and `group_mapping_repos`. Each rule holds one provider group name, one Access level, and one Scope. The group name matches exactly and is case-sensitive. A rule with `admin` access always has `all_repos: true` and an empty Repo list. The server stores the group text exactly and does not trim it or change its case.

The admin routes are `/api/admin/group-mappings` (`GET` and `PUT`) and `/api/admin/group-mappings/preview` (`POST`). Only an admin User session may call them. An API token gets `403`.

A rule answers `422` when the group name is empty or holds only whitespace. It also answers `422` when the name has leading or trailing whitespace, a control character, or more than 255 characters. A repeated group name answers `422`. A rule Repo list uses Repo paths of two or more lowercase parts, such as `owner/name` or `group/subgroup/name`. A part that is `.` or `..` answers `422`. `admin` with `all_repos: false` or a non-empty Repo list answers `422`. `all_repos: true` with a non-empty Repo list answers `422`. A preview or save with more than 500 rules answers `422`.

When the provider sends known groups, FlakeRadar keeps only the matching rules at the highest Access level (Read < Write < Admin). FlakeRadar ignores lower levels, even with a broader Scope. An `admin` result covers all Repos. For Read and Write, any matching `all` Scope wins. Otherwise the matching Repo lists combine.

| Matching rules | Result |
|---|---|
| Write on X, Read on all Repos | Write on X only |
| Write on X, Write on Y | Write on X and Y |
| Admin, Read on X | Admin on all Repos |

An empty rule list answers `NoRules`: the Group mapping has no opinion, and federated Users keep their stored Access level and Scope. An unknown group list with at least one rule answers `UnknownGroups`. Known groups with no matching rule answer `NoMatch`.

The preview answers these counters: `gain`, `lose`, `change`, `unknown_groups`, `admins_local`, `admins_after`, `admins_unknown_groups`, and `actor_loses_access`. `lose` counts Users who lose all access. `change` counts Users who keep some access but get less or different access. `unknown_groups` counts Federated Users with unknown groups or no stored identity. `admins_local` counts active local admins. `admins_after` counts those local admins plus active Federated admins who can sign in after the save. With rules, it counts those with known groups that map to admin. With no rules, it counts every active Federated admin. `admins_unknown_groups` counts active Federated admins whose groups are unknown while rules exist. `actor_loses_access` is true when the signed-in federated admin loses all access.

A save takes the advisory lock `726_300_004` exclusively. A login and an admin User change take it shared before any row lock, so a login or change and a save cannot interleave. A save checks `expected_before` against the stored rule list and checks `expected` against the preview it recomputes under the lock. A rule list change answers `409` with `The Group mapping changed since the preview. Preview again.` A User change answers `409` with `The Users changed since the preview. Preview again.` A save with `admins_after` of 0 answers `409` with `This save leaves no admin who can sign in. Add an admin rule or a local admin first.`

A save applies the rules to every Federated User in one transaction. A User with unknown groups or no stored identity stays unchanged and is counted in `unknown_groups`. A User with known groups and a matching rule gets the mapped Access level and Scope. A User with no matching rule gets the placeholder Access level `read`, `all_repos: false`, and an empty Repo list. Each access change writes a `user.update` Audit entry with `source: "group_mapping"`. On complete loss, FlakeRadar also deletes the User's sessions, MCP grants and unused sign-in link. On less or different access, FlakeRadar updates the row and leaves sessions alone. A local User never changes. An empty rule list deletes the rules only.

Creating a Federated User under rules stores the placeholder `read` with no Repo until the first login. When rules exist, `PATCH /api/admin/users/{id}` for a Federated User answers `409` with `This User's access is set by the Group mapping`. Local Users stay editable.

At a provider login, the decision order is: disabled, rules with unknown groups, rules with no match, valid link, known identity, unknown identity. A disabled User is refused with `disabled`. Rules with unknown groups refuse with `unknown_groups` and leave sessions, MCP grants, link, identity, and stored groups unchanged. Rules with no matching group refuse with `no_group_match`. For a known identity, FlakeRadar stores the known groups, writes the placeholder access, ends sessions and MCP grants, and keeps the User and identity. A link target keeps its password, sessions, and link. A valid link applies the mapping after the last-local-admin conversion check. A known identity applies the mapping and updates its stored groups. An unknown identity with a matching rule creates a Federated User with the mapped access. An unknown identity without rules refuses with `unknown_identity`.

A Federated User created at first login needs a username claim that passes the username rule. A missing or invalid claim refuses with `username_missing`. FlakeRadar tries the claimed username and up to 49 numbered variants that fit in 100 characters. Collisions ignore case. After 50 attempts it refuses with `username_missing`. The User records `identity provider` as `created_by_name`. The `user.create` Audit entry stores the provider username as `provider_username`. FlakeRadar does not apply a character set rule to usernames claimed at login yet.

FlakeRadar does not cap how many Users first logins create. The callback per-IP rate limit is the only bound.

The provider groups claim is the trust boundary. If the provider derives the claim from an attribute that a person can edit, that person can grant themselves any mapped group. FlakeRadar cannot detect that change. Only the provider's administrators may change a mapped group.

## Sessions

A sign-in creates a session with a random secret of 32 bytes in unpadded base64url. The server stores only the SHA-256 hash of the secret. The cookie carries the secret.

A session expires after 7 days without use or 30 days in total. The server updates `last_seen_at` at most once a minute. An expired session answers `401`. A federated User's session also ends after the provider-login age (`FLAKERADAR_OIDC_LOGIN_MAX_AGE_HOURS`, default 24, range 1 to 168). A local User's session is not affected by that age.

A provider login stores a login request for 10 minutes with the state, nonce, PKCE verifier, return page and optional link. A separate cookie binds the request to the browser. On HTTP the cookie is `flakeradar_oidc` with `Path=/api/auth/oidc`. On HTTPS it is `__Host-flakeradar_oidc` with `Path=/` and `Secure`. The cookie is `HttpOnly` and `SameSite=Lax`. The first callback uses up the state. A callback with an unknown, used or expired state, or from another browser, redirects to `/login?provider_error=login_expired`.

FlakeRadar caches provider metadata and public keys for 1 hour. A failed refresh serves the cached copy for up to 24 hours and logs `oidc.provider.refresh_failed`. FlakeRadar tries the provider again after 60 seconds while the cached copy serves, or after 5 seconds when no cached copy can serve. A key that the provider withdrew can stay trusted for 1 hour, or up to 24 hours while FlakeRadar cannot reach the provider. A restart drops the cache.

After a provider login, FlakeRadar returns to the same-install page named by `next`. A value that names another origin, holds a backslash or control character, or is longer than 2,048 bytes answers `/`. So does a value that becomes `//host` after dot segments. The web UI applies the same rule.

A session ends at once when:

- the User signs out, or clicks `End` on the session at `/account`.
- the User changes the password. Other sessions end, and the current session stays.
- the User turns on 2FA. Other sessions and MCP clients end, and the current session stays.
- an admin sets the password, or the CLI resets the password. All sessions end.
- an admin resets the User's 2FA, or the CLI resets the password with `--clear-2fa`. All sessions end.
- an admin disables or deletes the User. All sessions end.
- a Group mapping save or a provider login gives the User no matching rule. All sessions and MCP grants end. A Group mapping save also ends the unused sign-in link; a provider login keeps it. A change to less or different access keeps them.

A User who signs in with 2FA first gets a login ticket after the password step. The ticket lives for 5 minutes and accepts 5 attempts. The ticket is spent on a successful code, and the code itself works once.

## Login protection and limits

FlakeRadar applies these rules to the sign-in password, authenticator codes, recovery codes, account routes, the captcha endpoint, and the provider login routes. Each route has a separate set of limiters. Link preview, provider login start and provider callback each use the one-client-address limit.

| Limit | Window |
|---|---|
| One client address | 30 attempts at once, then 1 more every 5 seconds |
| One IPv6 /48 | 120 attempts at once, then 1 more every 1 second |
| One username from one address | 10 attempts at once, then 1 more every 30 seconds |

An IPv6 client counts by its /64 for the address limit, and its /48 has the second limit above. A request over a limit answers `429` with `Retry-After`. The limiters live in memory in each process and start empty after a restart.

After 3 failures for a username or for a client address within 15 minutes, the sign-in password needs an ALTCHA proof-of-work challenge. The server serves the challenge at `/api/auth/captcha`. A challenge lives for 5 minutes and accepts one solution. This needs HTTPS: the server asks for a challenge only when `FLAKERADAR_PUBLIC_URL` is an `https` origin. On plain HTTP, the rate limits are the only login limits.

An unknown username, a wrong password, and a disabled User give the same answer, `Invalid username or password`, in about the same time. The server hashes a dummy password for an unknown username.

After 20 wrong authenticator codes for one User in 24 hours, the server checks no authenticator code for that User. It waits until the window passes or an admin or CLI resets 2FA. The sign-in step answers `Too many wrong codes. Use a recovery code.` A recovery code still works. The Audit log records `totp.blocked` with outcome `denied`.

The other sessions, wrong recovery codes, and sign-in steps do not share a limit with the sign-in password.

A `FLAKERADAR_TRUSTED_PROXIES` value controls which client address these limits and the Audit log see. The server reads the `X-Forwarded-For` header only when the TCP peer is an IP address or CIDR in `FLAKERADAR_TRUSTED_PROXIES`. It reads the header from right to left, skips entries in `FLAKERADAR_TRUSTED_PROXIES`, and uses the first other address. When a header line cannot be read or an entry does not parse, the scan stops and the server keeps the peer address. The server does not read the `Forwarded` header.

## Two-factor authentication

2FA is TOTP: SHA-1, 6 digits, 30-second steps, with one step of tolerance on each side. A code for a step works once. The server refuses that step and every earlier step after a successful sign-in.

An enrollment starts with a pending secret. It turns on after the User enters one code from the authenticator app and the server accepts it. The server then stores ten recovery codes as SHA-256 hashes. Each recovery code works once. A recovery code ignores case, spaces, and dashes.

The server encrypts the authenticator secret with AES-256-GCM under a key from `FLAKERADAR_ENCRYPTION_KEY` or `FLAKERADAR_ENCRYPTION_KEY_FILE`. The same key encrypts Tracker credentials. The server stores the random nonce and a key id with the ciphertext. An authenticator ciphertext is bound to the User id, and a Tracker credential is bound to its Tracker id, so a row moved to another owner does not open.

Without a key, the server does not offer 2FA. A User who has 2FA enabled still gets the second step when the key is missing or wrong. 2FA is never skipped because of a configuration error. A wrong or missing key refuses authenticator codes with `Authenticator codes cannot be checked on this server. Use a recovery code.` Recovery codes still work.

A federated User has no FlakeRadar 2FA or recovery codes. FlakeRadar trusts the identity provider for the second factor.

`FLAKERADAR_ENCRYPTION_KEY_PREVIOUS` and `FLAKERADAR_ENCRYPTION_KEY_PREVIOUS_FILE` hold the old key during a key change. At start-up, the server decrypts every secret whose key id is not the current key with a configured key. It encrypts that secret again under the current key. The server then starts even when some secrets remain unreadable. It logs `stored 2FA secrets cannot be read` with `affected=<n>` and the restore steps, sets the `flakeradar_totp_unreadable_secrets` gauge, and shows admins a banner on every page. The banner names the count of affected Users and the restore steps. A Tracker whose credential cannot be read stays on the list as unreadable, files and checks nothing, and reports the problem on the Trackers page. A failing enabled Tracker shows admins a banner naming it and sets the `flakeradar_tracker_failing{tracker}` gauge; disabling it removes it from both, and no Notification is sent.

To restore unreadable secrets, set `FLAKERADAR_ENCRYPTION_KEY` back to their key, or set the old key as `FLAKERADAR_ENCRYPTION_KEY_PREVIOUS` beside the new key and restart. If the key is lost, reset 2FA for each affected User on `/admin/users`, or run `flakeradar admin reset-password <name> --clear-2fa`.

## Browser protections

Every response carries `X-Content-Type-Options: nosniff` and `Referrer-Policy: no-referrer`. Every HTML page carries `X-Frame-Options: DENY` and a `Content-Security-Policy` that forbids framing.

The policy of the web UI allows scripts, styles, fonts, and connections from this instance. It also allows inline styles, plus images and workers from `blob:` and images from `data:`. One inline script, which sets the theme, is allowed by its hash. The API documentation page at `/docs` has a wider policy, because its renderer needs inline scripts and `eval`. That page also loads one logo image from `cdn.redoc.ly`.

A CI job URL is kept and served only when it is an absolute `http` or `https` URL.

The link URL carries the secret in its fragment (`#link=<secret>`). A browser does not send the fragment to the server. The login page reads it and clears it from the address bar. The secret never reaches a query string to the API or the provider, the request log, the `Referer` header or the Audit log. The browser history of the first visit can still hold it. A leaked link lets whoever uses it become that User. Cancel the link when in doubt.

## Audit log entries

One entry holds these fields. The CSV export uses the same field names.

| Field | Meaning |
|---|---|
| `id` | Entry id |
| `at` | Time of the action |
| `caller_kind` | `user`, `api_token`, `cli`, `system`, or `anonymous` |
| `caller_id` | User id or token id, when there is one |
| `caller_name` | Username, token name, attempted username for an anonymous sign-in, or internal name |
| `client_name` | MCP client name, when the request came from an MCP client |
| `secret_id` | API token secret id, when the request used an API token |
| `action` | Action name, such as `report.upload` or `test.quarantine` |
| `repo` | Repo name, when the action names one |
| `target` | Target id or name, such as `test:42`, `job:7`, or a User id |
| `outcome` | `ok`, `denied`, or `failed` |
| `ip` | Client address after the `FLAKERADAR_TRUSTED_PROXIES` rule |
| `detail` | Extra JSON facts, such as a refusal reason |

No entry holds a password, authenticator code, recovery code, token secret, session cookie, or database URL.

An entry for a change commits in the same transaction as the change. A change whose entry cannot be written rolls back. The server records a refusal best effort, so a failed refusal record does not change the `401` or `403` answer. A read count is also best effort and never fails the read. A refused by-id read or write records its entry after the `404` answer, through the bounded background path.

Common actions:

- Sign-in and account: `login`, `login.second_factor_required`, `login.challenge_failed`, `auth.refused`, `logout`, `password.change`, `password.reset`, `session.end`, `totp.enable`, `totp.disable`, `totp.recovery_used`, `totp.blocked`.
- Users and tokens: `user.create`, `user.update`, `user.disable`, `user.enable`, `user.delete`, `user.convert`, `link.create`, `link.replace`, `link.cancel`, `link.use`, `group_mapping.update`, `token.create`, `token.update`, `token.rotate`, `token.revoke`.
- Trackers and assignments: `tracker.create`, `tracker.update`, `tracker.credential`, `tracker.disable`, `tracker.enable`, `tracker.delete`, `repo.assign`.
- Repo data: `report.upload`, `report.retry`, `report.delete`, `test.quarantine`, `test.unquarantine`, `test.acknowledge`, `test.unacknowledge`, `job.acknowledge`, `job.unacknowledge`, `issue.link`, `issue.unlink`, `repo.delete`, `project.delete`.
- MCP: `mcp.approve`, `mcp.disconnect`, plus `issue.link` and `issue.unlink` with `client_name`.
- Audit: `audit.export`.
- Read counts: `read.repos`, `read.tests`, `read.summary`, `read.jobs`, `read.quarantine`, `read.reports`, `read.ci_runs`, `read.metrics`, `read.mcp`.
- Refused reads and tests: `tracker.read`, `tracker.test`, `repo.read`. The server records each on a refusal only.

A `user.*` or `token.*` entry names its target in `detail.name`. An update records the old and new `access_level`, `all_repos`, and `repos`. A Group mapping change to a User also records `source: "group_mapping"`. A token update also records the old and new name and `expires_at`. A rotation records `overlap_seconds`. A `user.create` entry records `login_method` as `local` or `federated`. A first-login User also records `provider_username`. The User's `created_by_name` is `identity provider`. A `user.convert` entry records `from` and `to`. A `link.create` or `link.replace` entry names the User id as target and records `replaced` and `expires_at`. A `link.use` entry records `replaced`. A `link.cancel` entry records `reason` when an account change caused the cancellation.

A `group_mapping.update` entry records `before`, `after`, `gain`, `lose`, `change`, and `unknown_groups`. A preview or list writes no Audit entry. A save that does not change the rules writes no `group_mapping.update` entry.

A `repo.assign` entry records `use_default_tracker`, `tracker_id`, `destination`, `forge` and `upload_forge`. Each Forge object has `change` as `set`, `cleared` or `unchanged`. A `report.upload` entry records `upload_forge` with `kind` and `address` only when that upload changed the Repo's upload Forge.

A `login` entry records `detail.method` as `password` or `provider`. A refused provider login records the reason in `detail.reason`. The reasons are `disabled`, `link_unknown`, `link_expired`, `link_used`, `identity_in_use`, `unknown_identity`, `last_local_admin`, `unknown_groups`, `no_group_match`, `username_missing`, `login_expired`, `invalid_request`, `provider_refused`, `provider_failed`, and `provider_unavailable`. A `provider_busy` or `provider_disabled` refusal redirects to the login page and writes no Audit entry.

FlakeRadar cancels an unused sign-in link when an account change makes it stale. It records `link.cancel` with `detail.reason` for these changes:

- `password.reset`: an admin or the CLI sets a password.
- `password.change`: the User changes the password.
- `user.disable`: an admin disables the User.
- `user.enable`: an admin enables the User.
- `totp.reset`: an admin resets 2FA.
- `totp.enable` or `totp.disable`: the User turns 2FA on or off.
- `user.update`: an admin changes the User's Access level or Scope.
- `group_mapping.update`: a Group mapping save removes all access from the User. A mapped login does not cancel the link.

A direct cancellation by an admin has no `detail.reason`.

`login.second_factor_required` has outcome `ok`. It records a correct password that still needs the second factor.

A read count uses the stored Repo name. The server does not count a read that names an unknown Repo or a Repo outside the Scope. An MCP read counts under the Repo that the tool asked for or answered.

### Refused credentials and requests

A refused credential writes an entry with outcome `denied`. On the REST API, the action is `auth.refused`, and `detail.reason` is one of these values:

- `invalid_token`
- `invalid_session`
- `foreign_origin`
- `password_change_required`

A refused action on a resolved Caller uses the action name, such as `report.upload` or `issue.link`, with outcome `denied` and `detail.reason` `forbidden`. These refusals share one limit, keyed by Caller, action, and Repo. After 8 Repos for one Caller, action and reason in a window, the Repo leaves the key and the rest share one entry.

A by-id read or write outside the Scope uses the same limit and writes a `denied` entry. The action is `read.tests`, `read.jobs`, `read.reports`, `read.mcp`, or the write action. The entry has the Repo and the target (`test:<id>`, `job:<id>`, or the Report id). Its `detail.reason` is `outside_scope`. The handler answers before the Repo lookup and the entry, so an existing id outside the Scope and a missing id answer alike. A refused MCP write skips the Repo lookup, so its entry has no Repo.

Every entry for a Test or a Job, successful or denied, names it `test:<id>` or `job:<id>`. This applies to by-id reads and writes, issue links, and quarantine and acknowledge decisions. A Report is its bare id.

On `/mcp/`, the actions are `read.mcp` and `mcp.token`. The server does not record a request without a credential or with an expired MCP access token. An entry for a revoked or expired API token names the token. A federated User's MCP request after the provider-login age records `read.mcp` with `detail.reason` `provider_login_required`. A stale refresh answers `400` with `invalid_grant` and `Sign in through the identity provider again`. It uses no refresh token, deletes no grant, and does not count as token reuse.

The server writes one entry for each source, reason, action, Repo, and known Caller in a minute. A source is an IPv4 address or an IPv6 /64. An expired window counts as absent before these rules. After 8 /64 sources in one /48, the other sources in that /48 share one entry. After 8 Repos for one Caller, action and reason, the other Repos share one entry. After 1,024 sources in total, new sources share one entry. A known Caller or token stays named in its key when it shares an entry.

`detail.suppressed` counts the refusals that have no entry of their own. The server adds the count when it writes the next entry of that key. It also adds the count when an admin lists or exports the Audit log after the entry exists, in one statement. Each process counts alone. An abrupt stop loses counts that are not yet written. Shutdown drains queued denials and writes pending counts before closing the pool. The background path drops work when it is full and keeps the dropped work's count on its key for a later entry.

`FLAKERADAR_AUDIT_RETENTION_DAYS` sets how many days the server keeps entries and daily read counts. The minimum is 1, and the server does not start with 0. The default is 90 days. The retention prune deletes older rows in batches.

## HTTPS, proxies, and MCP

`FLAKERADAR_PUBLIC_URL` is the public origin of the install. It must be an `http://` or `https://` URL, such as `https://flakeradar.example.com`. The server does not start with another set value. The server reads it as a URL: the scheme and host are case-insensitive, and it drops a default port. It changes these behaviors:

- Session cookies are `Secure` and use the `__Host-` name only when the value is an `https` origin.
- Comment and notification links use the value as their base.
- MCP sign-in uses the value as the OAuth issuer. It must be an `https://` URL, or `http://` on `localhost`, `127.0.0.1`, or `[::1]`, with no path, query, fragment, or user information. Without a usable value, the OAuth endpoints answer `404` and `/mcp/` refuses every request.
- Identity provider login uses the value as the public origin. It must be an `https://` origin, or `http://` on `localhost`, `127.0.0.1`, or `[::1]`, with no path. The provider redirect URI is `<origin>/api/auth/oidc/callback`. Provider settings stop start-up without such a value.
- After a change of `FLAKERADAR_PUBLIC_URL`, an MCP client must sign in again.

Without `FLAKERADAR_PUBLIC_URL` behind an HTTPS reverse proxy, session cookies lack `Secure` and the `__Host-` name. The captcha stays off, and MCP sign-in answers `404`. Set the variable to the public HTTPS origin. When the server listens on more than loopback without an `https` origin, it logs a warning at start-up.

`FLAKERADAR_TRUSTED_PROXIES` is a comma-separated list of IP addresses or CIDR ranges. A forwarded address in `X-Forwarded-For` counts only when the peer is in this list. In Docker Compose with the proxy on the host, the server sees the Compose bridge gateway as the peer. On a host with only Docker's default bridge network that gateway is `172.18.0.1`. Read the gateway with `docker network inspect <project>_default --format '{{(index .IPAM.Config 0).Gateway}}'`.

When `FLAKERADAR_TRUSTED_PROXIES` is missing or names the wrong peer, the server ignores `X-Forwarded-For` and treats every client as the proxy. All clients then share one login limit and one Audit log `ip`. Repeated failures from one client can then make every sign-in answer `429` or ask for a captcha. A list that names a client address also makes the server trust that client's `X-Forwarded-For`.

The first time `X-Forwarded-For` arrives from a peer outside the list, the server logs a warning for that peer. It warns for at most 8 peers per start. The warning names the peer and the setting. It says to add the peer only if it is your own proxy. A client that connects directly can send the header too. Do not add an address that is not your proxy.

`FLAKERADAR_OAUTH_CLIENT_METADATA` controls whether the server downloads a Client ID Metadata Document for an MCP client whose `client_id` is an `https://` URL. The default is true. With false, the server refuses such a client, and the client must register dynamically instead.

In a typical deployment, FlakeRadar binds to loopback or a Docker network. A reverse proxy ends TLS and `FLAKERADAR_PUBLIC_URL` names the public HTTPS origin. The proxy address is in `FLAKERADAR_TRUSTED_PROXIES`.
