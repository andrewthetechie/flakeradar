# Users, tokens and Scopes

Every request to FlakeRadar needs a credential. This page explains the two
kinds of Caller — **Users** and **API tokens** — what a **Scope** limits, how
rotation works, what two-factor authentication costs and how to recover its
key, where everything is written to the **Audit log**, and the two settings
that make a proxy install correct: `PUBLIC_URL` and `TRUSTED_PROXIES`.

## The two kinds of Caller

| | User | API token |
|---|---|---|
| Signs in | Browser, password (+ 2FA when enrolled) | No sign-in; the token is the credential |
| Sent as | The `flakeradar_session` cookie | `X-API-Key` header, or `Authorization: Bearer` |
| Access level | read, write or admin | read or write |
| Scope | All repos or a list of Repos | All repos or a list of Repos |
| Quarantine, acknowledge | Yes (write level, in Scope) | No — these are human decisions |
| Admin endpoints | Admin users only | Never |
| MCP | Signs in through [OAuth](mcp.md) | Not accepted on `/mcp/` |

An access level answers *what may this Caller do*; a Scope answers *which
Repos does it cover*. Repo data outside a Caller's Scope answers `404`,
exactly as a missing Repo does; an upload outside the Scope answers `403`
with one message, whether or not the Repo exists. A Scope entry may name a
Repo that has no data yet — a new Repo can start with its own token.

Every read needs a credential, including the dashboards' data reads and the
Prometheus metrics. The health checks, the first-run page and the sign-in
endpoints are open.

## Users

An admin creates Users on `/admin/users` with a username, an initial password,
an access level and a Scope. Usernames are unique without regard to case, and
there is no email address. A User with an admin-set password must replace it
at first sign-in.

Passwords are at least 12 characters with a letter, a digit and a special
character, hashed with Argon2id. Password changes end every other session of
that User. Deleting a User removes the sign-in, the sessions, the 2FA
enrollment and the MCP connections; the Audit log keeps their entries readable.

### Sessions

A sign-in creates a session: a random value whose SHA-256 is stored, carried
in an `HttpOnly`, `SameSite=Lax` cookie named `flakeradar_session` (with the
`__Host-` prefix when `PUBLIC_URL` is https). A session ends after 7 idle days
or 30 days in total, and at once when its User changes password, is disabled
or is deleted. Users see and end their own sessions on `/account`.

### Login protection

Repeated failed logins are slowed down per username and per client IP. After
three failures, login asks for an ALTCHA proof of work that FlakeRadar itself
serves. An unknown username and a wrong password answer the same way in about
the same time. A forwarded client IP only counts when the connection comes
from a proxy listed in `TRUSTED_PROXIES`.

## API tokens

One token per CI system, one per script. Create one on `/admin/tokens` or
mint one from a script:

```bash
scripts/bootstrap-auth.sh --base-url https://flakeradar.example.com \\
  --container-cmd "docker compose exec -T flakeradar" \\
  --token-name ci --access write --repo acme/app
```

The secret — `flkr_` plus base64 of 32 random bytes — is shown **once** and
stored only as its SHA-256 hash. A database leak therefore exposes no usable
token. Send the secret as `X-API-Key: flkr_…` (or
`Authorization: Bearer flkr_…`).

Rotation adds a second secret to the token and gives the old one an end time
you choose — none up to 7 days, 24 hours by default — so CI keeps reporting
while you replace the secret. The token page shows each secret's last four
characters and when it was last used, so you can see when a rotation is
finished. Revocation is permanent; expired and revoked tokens stay listed so
their audit history makes sense. A warning appears 14 days before a token
expires.

| Credential | Access level | Typical use |
|---|---|---|
| CI upload step | write | `POST /api/ingest`, pipeline reports |
| Quarantine filter in CI | read | `GET /api/quarantine` |
| Prometheus | read | `GET /metrics` |
| MCP client | — | OAuth sign-in as a User; tokens are not accepted |

## Two-factor authentication

Users enroll on `/account`: scan the QR code (or type the key) into an
authenticator app, confirm one code, and store the ten recovery codes — each
works once. After that, sign-in asks for a code, and a recovery code fills in
when the app is lost.

The authenticator secrets are encrypted at rest under a key from the
environment:

```bash
TOTP_KEY=$(openssl rand -base64 32)          # or:
TOTP_KEY_FILE=/etc/flakeradar/totp-key
```

Without a key, Users are simply not offered 2FA — it is never skipped because
of a configuration error.

**Rotating the key** (e.g. the old one may have been read): generate a new
key, set it as `TOTP_KEY`, and set the old one as `TOTP_KEY_PREVIOUS`. On the
next start, FlakeRadar decrypts every stored secret with the previous key and
re-encrypts it under the new one, so nobody enrolls again.

**Lost key**: if the key is gone and was not kept as `TOTP_KEY_PREVIOUS`,
stored secrets cannot be decrypted. FlakeRadar starts anyway, 2FA never gets
skipped, and the problem is reported as an error log naming the affected
Users, as a banner for admins on every page, and as a metric. Repair: set
`TOTP_KEY` back to the correct key (and the old one as `TOTP_KEY_PREVIOUS` so
the secrets are re-encrypted); each affected User then turns 2FA off and on
again, or an admin resets it from `/admin/users`.

## Audit log

Every write, sign-in, failed sign-in, refused request and admin change is
recorded: the time, the Caller (User, API token, CLI, system or anonymous),
the MCP client where there is one, the action, the Repo, the target, the
outcome (`ok`, `denied`, `failed`) and the client IP. No password, code,
token or cookie is ever recorded. Entries are written in the change's own
transaction, so an unrecorded change does not happen, and are pruned after
`FLAKERADAR_AUDIT_RETENTION_DAYS` (90 by default).

Admins browse it on `/admin/audit`: filter by caller kind and id, Repo,
action, outcome and date; a second tab counts the read API calls per day,
Caller and action; a CSV export streams every matching row (cells that start
with `= + - @` are escaped, so it is safe to open in a spreadsheet). Users see
their own sign-ins and MCP connections on `/account`.

## HTTPS, proxies, and the two settings that matter

**`PUBLIC_URL`** is this install's public origin, e.g.
`https://flakeradar.example.com`. Three things depend on it:

- session cookies are `Secure` (with the `__Host-` prefix) only when it is
  https;
- MCP clients cannot sign in unless it is set — the OAuth issuer is
  `PUBLIC_URL` itself (https, or http on localhost only);
- notification and comment links point there.

**`TRUSTED_PROXIES`** is the comma-separated list of the proxy IPs or CIDRs in
front of FlakeRadar. A `Forwarded`/`X-Forwarded-For` client address is
believed only when the TCP connection comes from one of these proxies; any
other client-supplied address is ignored and the socket address is used. The
client address feeds the audit log's `ip` column and the login rate limits —
without a correct list, every request looks like it came from the proxy.

A typical deployment: FlakeRadar binds loopback or the Docker network, a
reverse proxy terminates TLS, `PUBLIC_URL` names the https origin, and the
proxy's IP is in `TRUSTED_PROXIES`.
