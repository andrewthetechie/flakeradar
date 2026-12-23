# Security Policy

## Reporting a vulnerability

Please report suspected vulnerabilities privately via GitHub Security Advisories
(the "Report a vulnerability" button on the Security tab) rather than a public
issue. We aim to acknowledge reports within a few days.

## Trust model

Every request for Repo data needs a **Caller**. The server denies the request by
default unless the route is explicitly open. A Caller is a signed-in User with a
session cookie, or an API token with a read or write Access level and a Scope.
A Repo outside the Scope answers `404`, the same as a missing Repo. A missing
or invalid credential answers `401`. A known Caller that may not act answers
`403`. See [ADR 0015](docs/adr/0015-every-read-needs-a-caller.md) and
[docs/access-reference.md](docs/access-reference.md) for the model.

- **Open routes.** The health checks, sign-in and captcha routes, API
  documentation, and OAuth discovery and protocol endpoints are open. The web UI
  pages, assets, first-run page and login page are also open. Every other route
  needs a Caller.
- **Admin actions need an admin User session.** API tokens never pass as an
  admin. User and token management, Tracker management, Repo assignment, the
  Audit log, and Repo or Project deletion require a signed-in admin User. Quarantine and acknowledge changes need a User
  with write access, not an API token.
- **Writes with a cookie need a matching Origin.** A browser write that uses the
  session cookie must carry a matching Origin. The Origin must match
  `FLAKERADAR_PUBLIC_URL`, or the request Host when that setting is empty. Only
  configured `FLAKERADAR_CORS_ORIGINS` origins receive CORS response headers.
  Those responses carry no credentials. Session cookies are `HttpOnly`, `SameSite=Lax`,
  and `Secure` with the `__Host-` name when `FLAKERADAR_PUBLIC_URL` is an
  `https://` URL. A session ends after 7 idle days or 30 days in total. A
  User's password change, disable or deletion also ends the session.
- **Login protection.** The server limits login attempts per username and per
  client address. After 3 failures, login needs an ALTCHA proof of work, which
  needs HTTPS. A forwarded client address counts only from a configured
  `FLAKERADAR_TRUSTED_PROXIES` peer. The server limits wrong 2FA codes too.
  Turning on 2FA ends the User's other sessions and MCP grants.
- **Refused credentials.** The Audit log records them. An in-memory limit runs
  before the database, so a flood writes few entries.
- **Browser protections.** HTML pages refuse framing and carry a Content
  Security Policy. The API documentation page has a wider policy than the web
  UI. FlakeRadar stores and serves only `http` and `https` CI job URLs.
- **MCP clients.** `/mcp/` accepts OAuth access tokens from the FlakeRadar
  authorization server and acts for the User who approved the client. The MCP
  endpoint refuses API tokens. Sign-in needs `FLAKERADAR_PUBLIC_URL` set to an
  `https://` URL or an `http://` URL on a loopback host. Without a usable value
  the OAuth endpoints answer `404` and `/mcp/` refuses every request.
- **API tokens.** Each token has an Access level and a Scope. A new token
  expires after 365 days when its creation request names no expiry. A token can
  also have a chosen expiry or no expiry. The server stores only a hash of the
  secret and shows the secret once. The token and session rules in
  [docs/access-reference.md](docs/access-reference.md) state how revocation and
  rotation take effect.
- **Secrets.** `FLAKERADAR_ENCRYPTION_KEY` and its `_FILE` form encrypt the
  authenticator secrets and the Tracker credentials stored in the database.
  `FLAKERADAR_WEBHOOK_URLS` and `FLAKERADAR_DATABASE_URL` are credentials. Keep
  them out of the repository, logs and issue reports. The server hashes User
  passwords with Argon2id, and stores session, API token and OAuth secrets as
  SHA-256 hashes. `Debug` output redacts every secret. A log line or error names
  the setting or file, never a secret value.
- **Retired settings.** The old `FLAKERADAR_GITHUB_*` settings stop start-up
  and name the new `FLAKERADAR_*` setting or the Trackers page. The token is
  not imported; enter it on the Trackers page after the upgrade. The
  shared-token and insecure-start settings from 0.4
  no longer configure the server. If either is present at start-up, the server
  logs one warning with its variable name and continues with the new
  authentication path. `docs/upgrading-to-0.5.md` describes the replacement;
  `docs/upgrading-to-0.6.md` covers the Issue link migration.
- **Settings validation.** A setting outside what its field means stops start-up
  with exit status 1 instead of scoring wrongly. A NaN or out-of-range
  `FLAKERADAR_SCORE_DECAY` would otherwise mark every Test flaky.
- **Database trust.** The database holds password hashes, token hashes and
  encrypted 2FA secrets. The CLI can create an admin with only the database URL.
  Restrict network access to PostgreSQL, publish its port on loopback only when
  it runs on the same host, and give it a generated password. The binary
  creates its schema and refuses a database another tool made. It needs a role
  that can create tables on first start.

The Audit log records the Caller, Repo, action and outcome of the events listed
in [docs/access-reference.md](docs/access-reference.md). The server keeps read
counts per Caller, Repo and action. The CSV export escapes cells that a
spreadsheet would treat as a formula.
