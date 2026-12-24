# Users, tokens and Scopes

Every request to FlakeRadar needs a credential. A request comes from a **User** or an **API token**. This guide shows how to create the first admin, manage Users and API tokens, turn on two-factor authentication, recover access, and read the **Audit log**. The [reference](access-reference.md) describes the Caller kinds, Access levels, Scopes, sessions, login limits, 2FA key behavior, and Audit entries.

## Who may do what

| Action | Who |
|---|---|
| Read Repo data, the quarantine list | A User or API token at `read` level or higher, inside its Scope |
| Upload a Report, link or unlink an issue, retry or delete a failed Report | A User or API token at `write` level or higher, inside its Scope |
| Quarantine or acknowledge a Test or Job | A User at `write` level or higher, inside its Scope. An API token gets `403` |
| Read `/metrics` | A User or API token with a Scope of all Repos |
| Manage Users and API tokens, manage Trackers and Repo Tracker assignment, read the Audit log, delete a Repo or Project | An admin User session only |
| Sign in, provider login, link preview, first-run page, health checks, API description, OAuth discovery | Open |
| `/mcp/` | A User signed in through [OAuth](mcp.md). An API token gets `401` |

A by-id read or write of an existing row outside the Caller's Scope answers `404`, as a missing id does. A list, count or search covers only the Repos in the Scope. A query that names a Repo outside the Scope returns no rows or zero counts. The failures endpoint answers `404` for a Repo outside the Scope, as it does for an unknown Repo. An upload outside the Scope answers `403` with `This credential does not cover that Repo.` whether or not the Repo exists. A request with no valid credential answers `401`. A valid credential that lacks the required level answers `403`.

## Create the first admin

A new install has no User and no default password. Until a User exists, the web UI shows the `Set up FlakeRadar` page at `/setup`. That page shows the command `flakeradar admin create <username>`, asks you to replace `<username>`, and has a `Go to sign in` link to `/login`.

The CLI reads the password from a prompt or from standard input. It never takes a password as an argument. The password must have at least 12 characters and at most 1,024 bytes, with a letter, a digit, and a special character.

The command creates a User at `admin` access level with a Scope of all Repos. It runs migrations itself, so it can run before the server starts.

### Bare binary

Set `FLAKERADAR_DATABASE_URL`, or put it in `.env`, then run:

```bash
FLAKERADAR_DATABASE_URL=postgresql://flakeradar:flakeradar@localhost:5432/flakeradar \
  ./flakeradar admin create admin
```

The command prompts for `Password:` and `Confirm password:` without echo. To send the password through standard input, use one line:

```bash
printf '%s\n' "$ADMIN_PASSWORD" | \
  FLAKERADAR_DATABASE_URL=postgresql://flakeradar:flakeradar@localhost:5432/flakeradar \
  ./flakeradar admin create admin
```

Start the server with `./flakeradar`, then open `http://127.0.0.1:8000`. Sign in at `/login` with the username and password you entered. The CLI sets `must_change_password` to false, so the admin does not have to replace that password.

### Docker Compose

In a clone of this repository:

```bash
cp .env.example .env
# Set POSTGRES_PASSWORD and FLAKERADAR_PUBLIC_URL in .env.
docker compose up --build -d
docker compose run --rm flakeradar admin create admin
```

`docker compose run` starts the database, applies migrations, and prompts for the password. To send the password through standard input:

```bash
printf '%s\n' "$ADMIN_PASSWORD" | \
  docker compose run --rm -T flakeradar admin create admin
```

If the server container is already running, this command does the same:

```bash
docker compose exec flakeradar /flakeradar admin create admin
```

Open `http://localhost:8000` and sign in at `/login`.

### Plain Docker

The image has no shell. Its entrypoint is `/flakeradar`, so the command starts with `admin create admin`. Do not wrap the command in `sh -c`. The image is `ghcr.io/andrewthetechie/flakeradar:<tag>`.

For the interactive prompt:

```bash
docker run --rm -it \
  -e FLAKERADAR_DATABASE_URL='postgresql://flakeradar:flakeradar@db.example.com:5432/flakeradar' \
  ghcr.io/andrewthetechie/flakeradar:0.6.0 admin create admin
```

To send the password through standard input:

```bash
printf '%s\n' "$ADMIN_PASSWORD" | docker run --rm -i \
  -e FLAKERADAR_DATABASE_URL='postgresql://flakeradar:flakeradar@db.example.com:5432/flakeradar' \
  ghcr.io/andrewthetechie/flakeradar:0.6.0 admin create admin
```

Use a database URL that the container can reach. `-i` keeps standard input open for the password. `-it` allocates a terminal for the prompt.

### Scripted bootstrap

`scripts/bootstrap-auth.sh` creates the first admin, signs in, handles a password change if the server asks for one, and mints one API token. Standard output carries only the token secret. The script never prints the admin password. Name the Access level with `--access read` or `--access write`. Name the Scope with `--all-repos` or one or more `--repo PATH`, such as `owner/name` or `group/subgroup/name`. The token expires after 365 days unless `--token-expires DAYS` or `--token-expires never` sets another term.

With `--admin-password-file FILE`, the script reads FILE when it exists. When FILE does not exist, the script generates a password, writes it to FILE with mode 0600, and refuses to overwrite an existing file. Without the option, the file is `flakeradar-admin-password.txt` in the current directory, and the script uses or creates it in the same way. `.gitignore` excludes that name. The script names the file on standard error.
The script runs `admin create` first. When the User exists, it signs in with the password in the file. When the password signs in, the script says so and changes nothing. When the sign-in fails, the script stops and changes nothing. The message names a captcha (`captcha_required`), a second factor (`totp_required`), or the possibility of a disabled User or a Federated User. It names `flakeradar admin reset-password <username>` and `/admin/users`.
Before it creates the password file or the User, the script checks that `--base-url` sends the Origin the server accepts. It sends `POST /api/auth/login/totp` with a ticket that cannot exist and no code. A matching Origin answers `422` before any sign-in count, Audit entry or captcha, and a mismatched Origin answers `403`. A mismatch fails with no changes and names `FLAKERADAR_PUBLIC_URL`. Make `--base-url` use the same origin as `FLAKERADAR_PUBLIC_URL`. An HTTPS install needs `FLAKERADAR_PUBLIC_URL` set. Without it, the server accepts only `http://HOST`.

```bash
scripts/bootstrap-auth.sh --base-url https://flakeradar.example.com \
  --container-cmd "docker compose exec -T flakeradar /flakeradar" \
  --admin-password-file /path/to/admin-password.txt \
  --token-name ci --access write --repo acme/app
```

The container image has no shell and its entrypoint is `/flakeradar`. `docker compose exec` does not apply the entrypoint, so the `--container-cmd` prefix must end in `/flakeradar`. For a local binary, use `--binary ./flakeradar --database-url ...` instead of `--container-cmd`. In CI, put the password file in `$RUNNER_TEMP` and do not upload it.

### Add a second admin

Run `admin create <username>` again with another username. An existing admin can also open `/admin/users` and click `Create user`.

An admin always has a Scope of all Repos. The server refuses to delete, disable, or demote the last active local admin, with `409` and `cannot remove, disable or demote the last active admin`.

### Recover a lost admin password or 2FA

Use the CLI on the server, or in a container that can reach the database. The commands need the database URL but no web session.

Bare binary:

```bash
./flakeradar admin reset-password admin
./flakeradar admin reset-password admin --clear-2fa
```

Docker Compose:

```bash
docker compose run --rm flakeradar admin reset-password admin --clear-2fa
```

Plain Docker:

```bash
docker run --rm -it \
  -e FLAKERADAR_DATABASE_URL='postgresql://flakeradar:flakeradar@db.example.com:5432/flakeradar' \
  ghcr.io/andrewthetechie/flakeradar:0.6.0 admin reset-password admin --clear-2fa
```

Each command prompts for the new password twice, or reads one line from standard input. The password must follow the password policy.

`admin reset-password` sets the new password and ends all sessions of that User. It does not force another password change. With `--clear-2fa`, it also deletes the authenticator secret and recovery codes, and clears the block from wrong authenticator codes. The User can enroll 2FA again at `/account`. For a federated User, `admin reset-password` converts the User to a local User and deletes the provider identity. It also ends MCP connections. The User keeps the same User id, Access level, and Scope.

The CLI has no sign-in. Any person with the binary or image, the database URL, and network access to the database can create admins and reset passwords and 2FA. Restrict access to the server, the database, and the database credentials. An admin can also reset a password or 2FA on `/admin/users` while signed in.

## Identity provider login

To connect a provider, follow [Set up an identity provider](oidc/index.md).
An operator can connect one OIDC identity provider with the `FLAKERADAR_OIDC_*` settings. The login page then shows the provider button above the password form. Password login stays available below it, and no setting turns it off.

![The login page with the identity provider button](images/login.png)

A User is either a local User or a federated User. A local User signs in with a FlakeRadar password. A federated User signs in only through the identity provider and has no FlakeRadar password, 2FA or recovery codes. FlakeRadar trusts the provider for the second factor.

A federated User must sign in through the provider again after the time in `FLAKERADAR_OIDC_LOGIN_MAX_AGE_HOURS` (default 24, range 1 to 168). The session ends at that age. FlakeRadar refuses an MCP request or token refresh until the User signs in again. The MCP connection works again after that sign-in.

Only active local admins count for the last admin rule. A federated admin does not count. When an operator configures a provider and no active local admin exists, start-up logs an error and admins see a banner.

Behind a reverse proxy, list the proxy in `FLAKERADAR_TRUSTED_PROXIES`. Without that entry, every client shares the proxy address for the login and provider limits, and one client can spend the limit for everyone.

FlakeRadar never links a provider identity to a User by username or email. An
admin sends a single-use link, or a matching Group mapping rule creates the User
at first login.

To create a federated User, create the User without a password on `/admin/users`, then send a single-use link. The link URL is `/login#link=<secret>` and expires after 7 days. Opening it names the User. FlakeRadar uses up the link only when a provider login succeeds. A new link replaces the old one, and an admin can cancel an unused link.

The page reads the secret from the fragment and clears it from the address bar. A browser does not send the fragment to the server. So the secret does not appear in server or proxy access logs, the `Referer` header or the provider URL. The browser history of the first visit can still hold it.

Whoever uses the link can become that User. Cancel the link when you are not sure who has it. If a link leaks, follow [A sign-in link leaked](runbooks/leaked-link.md).

An unused link also ends at these changes:

- An admin or the CLI sets a password.
- The User changes the password.
- An admin disables or enables the User.
- An admin resets 2FA, or the User turns 2FA on or off.
- An admin changes the User's Access level or Scope.
- A Group mapping save removes all access from the User. A mapped login and a mapping save that keeps some access do not end the link.

The server records `link.cancel` in the Audit log with the cause. The Users page shows a notice when an admin change ends an existing link. A disable, a password set, a 2FA reset, or an Access level or Scope change shows the notice.

A local User keeps the password until the link is used. The conversion then deletes the password, 2FA and recovery codes, and ends earlier sessions and MCP connections. The User keeps the same User id, Access level and Scope. When Group mapping rules exist, the mapping then sets their Access level and Scope.

Logout ends only the FlakeRadar session. The provider session may stay open, so end it at the provider on a shared computer.

## Group mapping

Open `/admin/group-mappings` to map provider groups to an Access level and a Scope. Only an admin User session can open the page. An API token gets `403`. For the provider settings, see [Set up an identity provider](oidc/index.md). If a provider login is refused, follow [Nobody can sign in through the provider](runbooks/nobody-can-sign-in-through-the-provider.md).

![The Group mapping page with two rules and a preview](images/group-mappings.png)

Each rule holds one provider group name, an Access level (`read`, `write`, or `admin`), and a Scope. The group name is exact and case-sensitive. An admin rule always covers all Repos. Leading and trailing whitespace, empty names, control characters, names longer than 255 characters, and duplicate group names answer `422`. A preview or save with more than 500 rules answers `422`. Repo names use a path of two or more parts, such as `owner/name` or `group/subgroup/name`. A part that is `.` or `..` answers `422`. `all_repos: true` with a non-empty Repo list answers `422`.

A rule with `read`, `all_repos: false` and an empty Repo list is valid. It lets matching Users sign in with access to no Repo. The page labels it `Sign-in only, no Repos`.

A provider login waits up to 10 seconds for a Group mapping save to release the mapping lock. When the wait ends, it redirects to `/login?provider_error=provider_busy`. The redirect writes no Audit entry. Set any reverse proxy upstream timeout above 10 seconds, or the proxy answers `504` before that redirect.

While at least one rule exists, the Group mapping alone sets the Access level and Scope of Federated Users. The Users page shows a `Set by Group mapping` link on those fields, and their edit dialog is read-only. Local Users stay editable. An admin who creates a Federated User under rules gets a placeholder User at `read` with no Repo until the first provider login. With no rules, an admin sets the Access level and Scope by hand.

When several rules match the provider groups, only the rules at the highest Access level count. Their Scopes combine. For example, `write` on X and `read` on all Repos give `write` on X only. `write` on X and `write` on Y give `write` on X and Y. `admin` and `read` on X give `admin` on all Repos.

The page shows a preview before Save:

- Users who gain access or a broader Scope.
- Users who lose access completely.
- Users who get less or different access.
- Users whose groups are unknown or not stored yet. They keep their access until their next login.
- Admins who can sign in after the save: local admins, and with rules Federated admins whose known groups map to admin. With no rules, every active Federated admin counts.
- Federated admins whose groups are unknown while rules exist. They keep admin until a login refuses them.

Saving the rules applies them to every Federated User at once. A User who loses access completely gets `read` with no Repo, and their sessions, MCP connections and unused sign-in link end. A User who keeps some access but gets less or different access keeps their sessions. A User with unknown groups stays unchanged. Each access change writes a `user.update` Audit entry with `source: "group_mapping"`. Removing the last rule deletes the rules only and keeps every User's access and Scope.

The server refuses a save that leaves no admin who can sign in. It answers `409` with `This save leaves no admin who can sign in. Add an admin rule or a local admin first.` When rules exist, `PATCH /api/admin/users/{id}` for a Federated User answers `409`. The detail is `This User's access is set by the Group mapping`. Two admins who preview the same rules do not overwrite each other silently. A changed rule list or a changed User count answers `409`.

A Federated admin can remove their own access when another admin remains. The dialog warns that the save ends their session and MCP connections. The save answer is sent, and the next request with that session answers `401`.

At a provider login, the Group mapping decides in this order:

1. A disabled User is refused.
2. With rules and unknown provider groups, the login is refused with `unknown_groups`. Current sessions, MCP connections and the stored groups stay unchanged.
3. With rules and no matching group, the login is refused with `no_group_match`. If the provider identity belongs to a User, FlakeRadar stores the known groups. It writes `read` with no Repo, ends the User's sessions and MCP connections, and keeps the User and identity.
4. A valid link stores the identity and applies the mapping if rules exist.
5. A known identity applies the mapping if rules exist and updates the stored groups.
6. An unknown identity with matching rules creates a User and signs it in. An unknown identity without rules is refused with `unknown_identity`.

FlakeRadar takes the first-login username from the configured claim and adds a number when the name is taken. The record shows `identity provider` as the creator. The Audit entry keeps the provider username as `provider_username`. FlakeRadar tries the base name and up to 49 numbered variants. After 50 attempts it refuses the login with `username_missing`.

Only the provider's administrators may change a mapped group. If the provider derives the groups claim from an attribute that users can edit, a person can grant themselves any mapped group. FlakeRadar cannot detect that change.

The callback per-IP rate limit is the only bound on how many Users first logins create. An operator who opens self-registration at the provider should set that limit as needed.

## Manage Users in the web UI

Only an admin User session can open `/admin/users`. The admin pages have tabs `Users`, `Group mapping`, `API tokens`, `Trackers`, `Repos`, and `Audit log`. A failing enabled Tracker shows admins a banner on every page and sets the `flakeradar_tracker_failing` gauge. The `Trackers` page shows its last success and last error and tests the connection. See [Trackers and Repos](trackers.md).

![The Users page with a local User and a federated User](images/admin-users.png)

### Create a User

1. Open `/admin/users` and click `Create user`.
2. Enter `Username` and choose `Login method`: `Local User` or `Federated User`. A local User needs `Initial password`. A federated User signs in only through the identity provider and needs no password. Usernames are unique without regard to case. FlakeRadar trims leading and trailing spaces from a username. There is no email address.
3. Choose `Access level`: `read`, `write`, or `admin`. With Group mapping rules, a new federated User starts at `read` with no Repo until the first provider login, and the form hides these fields.
4. Select `All repos`, or add each Repo path, such as `owner/name` or `group/subgroup/name`. A new User starts with `read` access and no Repo. `Save` stays disabled until you make this choice.
5. Click `Save`.

A Repo in a Scope may have no data yet. The Scope covers it when its first Report arrives.

A local User created in the web UI must set a new password after the first sign-in. The page `Choose your own password` replaces every other page until the User changes the password. API routes outside `/api/auth/`, `/api/account/password`, and the health checks answer `403` with `code: "password_change_required"`.

### Send a link

The Users table shows the `Login method`, the last provider login, the provider groups, and the expiry of a live link for each User.

1. Find the User on `/admin/users` and click `Send link`. When an unused link exists, click `Replace link` instead. FlakeRadar shows the link button when the operator configured an identity provider.
2. Click `Create link` in the dialog. For a local User, the dialog warns that using the link converts the User to a federated User. The conversion ends the password, 2FA, sessions, and MCP connections. If the User is the last active local admin, the dialog says the server refuses the link at use.
3. Copy the URL from the dialog. FlakeRadar shows the URL once. The link expires after 7 days. Send it only to that User. Whoever completes the provider login with the link signs in as that User.
4. To end an unused link, click `Cancel link` on the User row. The old URL stops working at once. A new link also replaces the old link.

### Access levels and Scope

- `read` reads Repo data and the quarantine list inside the Scope.
- `write` adds uploads, Issue links, Report retry and delete, and quarantine and acknowledge for a User.
- `admin` adds User and API token management, Tracker management and Repo Tracker assignment, the Audit log, and Repo and Project delete. An admin always covers all Repos.

A Scope is all Repos or a list of Repo paths, such as `owner/name` or `group/subgroup/name`. FlakeRadar lowercases every name in the list. Lists, counts, and searches show only the Repos in the Scope.

### Change access or Scope

Click `Edit` on the User row. Choose another `Access level` or change the Scope, then click `Save`. Switching a User from `admin` to another level clears `All repos`, so choose `All repos` or add at least one Repo before you click `Save`. The change applies to the next request of that User. The server refuses to demote the last active local admin. When you demote an admin, choose the new Scope.

While Group mapping rules exist, Federated Users show `Set by Group mapping` and their Access level and Scope are read-only. The server also refuses a PATCH for a Federated User with `409` and `This User's access is set by the Group mapping`. Local Users stay editable.

### Disable and enable

Click `Disable`, then click `Disable` in the dialog. The User cannot sign in, and all sessions end at once. The button is hidden on your row. The server also refuses to disable the last active local admin.

Click `Enable` on a disabled User, then click `Enable` in the dialog. The User can sign in again with the same password.

### Set a password

Click `Set password`, enter a new password that follows the policy, and click `Set password`. The User must choose another password at the next sign-in. All sessions of that User end.

On a federated User, setting a password converts the User to a local User. The server deletes the provider identity and ends all sessions and MCP connections. The User keeps the Access level and Scope.

### Reset 2FA

When the User has 2FA enabled, or the wrong-code block is active, the row has `Reset 2FA`. A blocked User also shows `codes blocked: too many wrong ones. Reset 2FA to lift it.` Click `Reset 2FA`, then click `Reset 2FA` in the dialog. The server deletes the authenticator secret and the recovery codes, ends all sessions of that User, and lifts the wrong-code block. The User can enroll 2FA again at `/account`.

A federated User has no FlakeRadar 2FA. The server refuses a 2FA reset for a federated User with `409`.

### Delete a User

Click `Delete`, type the username, and click `Delete user`. Delete clears the sign-in, sessions, 2FA enrollment, and connected MCP clients. The Audit log keeps entries for that User with the User id and the username as it was. A deleted id is never reused. The server refuses to delete the last active local admin.

When the provider is configured and at least one Group mapping rule exists, the delete dialog for a Federated User warns about a new User. The next login creates a new User with a new User ID if a rule matches. It suggests `Disable` instead. A Local User has no such warning.

## What a User manages alone

Open `/account` from the User menu at the top right. A local User sees these sections:

- `Password`: enter the current password, the new password, and the new password again, then click `Change password`. The password follows the same policy and must differ from the current one. The change ends every other session and keeps the current session.
- `Two-factor authentication`: see [Turn on 2FA](#turn-on-2fa). With 2FA on, the section shows `On — codes required at sign-in.` and a `Turn off 2FA` button that asks for the current password.
- `Sessions`: each live session shows when it signed in, when it was last seen, its IP address, and its user agent. The current session has `this session`. Click `End`, then click `End session` in the dialog. Ending the current session signs you out. A session ends after 7 days without use or 30 days in total.
- `MCP clients`: each connected client shows its name, access (`read-only` or `read + write`), when the User approved it, and when it was last used. Click `Disconnect`, then click `Disconnect` in the dialog to end its access at once. This section needs a valid `FLAKERADAR_PUBLIC_URL`. Without one it shows that MCP sign-in is unavailable. See [MCP server for agents](mcp.md) for the client setup and the approval page.
- `Your activity`: your sign-ins, correct passwords that waited for a second factor, failed sign-ins, sign-outs, and MCP approvals and disconnects, newest first.

A federated User sees `Sessions`, `MCP clients`, and `Your activity`. FlakeRadar omits `Password` and `Two-factor authentication` for a federated User.

Signing out with `Log out` in the User menu ends the current session. A password change, an admin password reset, a 2FA reset, a disable, or a User delete ends other sessions as described in the [reference](access-reference.md#sessions).

### Turn on 2FA

1. Configure `FLAKERADAR_ENCRYPTION_KEY` or `FLAKERADAR_ENCRYPTION_KEY_FILE` on the server. Without a key, the section says 2FA is not available.
2. At `/account`, enter your current password and click `Set up 2FA`.
3. Scan the QR code with an authenticator app, or copy the manual key.
4. Enter the `Code from the app` and click `Confirm`.
5. Store the ten recovery codes shown under `Recovery codes`. Use `Copy to clipboard` or `Download`. Then click `I saved my codes`.

When 2FA turns on, your other sessions and MCP clients end. This session stays signed in.

FlakeRadar shows the recovery codes once, and each code works once. A recovery code ignores case, spaces, and dashes.

At sign-in, after the password, the page `Two-factor authentication` asks for the `Authenticator code`. Tick `Use a recovery code instead` to enter a recovery code. A code works once. After 20 wrong authenticator codes in 24 hours, FlakeRadar checks no authenticator codes for that User until the window passes or an admin resets 2FA. A recovery code still works.

If the authenticator app is lost and no recovery code remains, an admin can click `Reset 2FA` on `/admin/users`, or the operator can run `flakeradar admin reset-password <username> --clear-2fa`.

## API tokens

An API token is a local credential. It is not owned by a User and has no provider-login age limit. The token row shows `created_by`. When a person leaves the organization, review the API tokens that person created and revoke the ones that are no longer needed.

Create a separate API token for each CI system or script. Separate tokens limit the effect of a leak, make rotation independent, and show which system did what in the Audit log. Use `read` for a system that only reads, such as a quarantine filter or Prometheus.

### Create a token

1. Open `/admin/tokens` and click `Create token`.
2. Enter `Name`, choose `Access level` (`read` or `write`), and set `Scope` to `All repos` or a list of Repos. A new token starts with `read` access and no Repo. Choose `write` for a system that uploads Reports.
3. Choose `Expires`: `Never`, or `On date`. A new token dates to one year out unless you change it. The server uses 365 days when a request gives no expiry.
4. Click `Create token`.

FlakeRadar shows the secret once under `Secret for “<name>”`. Use `Copy to clipboard`, then click `I stored the secret`. The secret starts with `flkr_` and holds 32 random bytes in base64url. The server stores only its SHA-256 hash.

Send the secret in the `X-API-Key` header, or in `Authorization: Bearer`:

```bash
curl -H "X-API-Key: $FLAKERADAR_TOKEN" \
  "https://flakeradar.example.com/api/quarantine?repo=acme/app&project=backend"
```

A token page shows status `active`, `expiring`, `expired`, or `revoked`. A token reports `expiring` in the 14 days before its expiry, and the `Expires` column shows `in N days`.

### Limit a token

Create the token with the narrowest `Access level` and `Scope` that works. Click `Edit` to change `Name`, `Access level`, `Scope`, or `Expires` later. The change applies to the next request. An upload outside the Scope answers `403` with `This credential does not cover that Repo.` A by-id read outside the Scope answers `404`, as a missing id does. A list, count or search covers only the Repos in the Scope. The failures endpoint answers `404` for a Repo outside the Scope.

### Rotate a token

1. On `/admin/tokens`, click `Rotate` for the token.
2. Choose how long the old secret stays valid under `Old secret stays valid for`: `No overlap`, `1 hour`, `24 hours` (the default), or `7 days`.
3. Click `Rotate`. Copy the new secret shown once and store it in the CI system before the old secret expires.

The token keeps both secrets during the overlap. Each token row shows its `token #N`. Each secret in the `Secrets` column shows its `secret #N`, its last four characters, its `valid until` time, and its `used` time. The old secret stops working at its `valid until` time or at revocation. A rotation also shortens every older secret to the new overlap end. `No overlap` ends all older secrets at once.

### Find out who still uses the old secret

1. On `/admin/tokens`, look at the token row and its `Secrets` cell. Note the token's `token #N` and the old secret's `secret #N`. The old secret shows its `valid until` time and its last `used` time.
2. Open `/admin/audit` and set `Caller kind` to `api_token` and `Caller id` to `N`. Set `Repo` and `Action` to narrow the rows, for example Repo `acme/app` and Action `report.upload`.
3. Look at the `Caller` column. It shows the token name and `secret #N`. Rows with the old `secret #N` show that the old secret still sends requests. The `Client` and `IP` columns show where they come from.
4. Replace that CI system's secret with the new `flkr_…` value, then check again. When the old secret's `used` time stops changing and its `valid until` time passes, the rotation is complete.

### Revoke a token

If a secret leaked, follow [An API token leaked](runbooks/leaked-token.md).

Click `Revoke`, then click `Revoke token` in the dialog. The server refuses reports with that secret at once. Revocation is permanent. Revoked and expired tokens stay in the list, with their secrets, so the Audit log history stays readable.

## The Audit log

Open `/admin/audit`. The page has two tabs: `Actions` and `Reads`.

`Actions` lists every recorded write, sign-in, failed sign-in, refused request, and admin change. The table columns are `When`, `Caller`, `Action`, `Repo`, `Target`, `Outcome`, `Client`, and `IP`. `Caller` shows the User, token, or other Caller, and `secret #N` when the request used a token secret. `Client` shows the MCP client name when there is one. `Outcome` is `ok`, `denied`, or `failed`.

`Reads` counts read API calls per day, Caller, Repo, and action. It does not list each read.

The filters are `Caller kind` (`user`, `api_token`, `cli`, `system`, or `anonymous`), `Caller id`, `Repo`, `Action`, `Outcome`, `From`, and `To`. The URL holds the filters, so you can share or bookmark an investigation. `Download CSV` on the `Actions` tab streams every matching row with these columns:

`id,at,caller_kind,caller_id,caller_name,client_name,secret_id,action,repo,target,outcome,ip,detail`

FlakeRadar adds a leading apostrophe to cells that start with `=`, `+`, `-`, or `@`, so a spreadsheet opens the file safely. The download records an `audit.export` entry.

FlakeRadar records no password, code, token secret, or cookie. It writes the entry for a change in the same transaction as the change. By default it keeps entries for 90 days. Set `FLAKERADAR_AUDIT_RETENTION_DAYS` to change that period.

### Example: find the use of a token

1. On `/admin/tokens`, note the token's `token #N` and the `secret #N` it used.
2. Open `/admin/audit` and stay on `Actions`.
3. Set `Caller kind` to `api_token` and `Caller id` to `N`. Optionally set `Repo` to `acme/app`, `Action` to `report.upload`, and the `From` and `To` dates.
4. Read the rows. The `Caller` column names the token and `secret #N`. `Target` holds the Report id, `Outcome` shows `ok` or `denied`, and `IP` shows the source address.
5. Repeat on the `Reads` tab to see how many read calls that token made for each Repo and action, per day.
6. Click `Download CSV` for every matching row with all fields.

If the server refused a request by that token, the same filters with `Outcome` set to `denied` show it. For example, a `report.upload` row with Repo `other/repo` and Outcome `denied` is an upload outside the Scope.

### Example: find who quarantined a Test

1. Get the Test id. Open the Test in the dashboard and read the `test` number in the URL, for example `?test=42`, or read `id` from `GET /api/tests`.
2. Open `/admin/audit` and set `Action` to `test.quarantine`.
3. Optionally set `Repo` to `acme/app`, `Caller kind` to `user`, and the `From` and `To` dates.
4. Find the row with `Target` equal to `test:` and the Test id, for example `test:42`. The `Caller` column shows the username and `user` kind. `When` gives the time, `Repo` gives the Repo, and `IP` gives the address.
5. Set `Action` to `test.unquarantine` to find who cleared the quarantine. Set `Outcome` to `denied` to find refused attempts, such as an API token that tried to quarantine.

`Target` names the Test as `test:<id>`. A `test.quarantine` row with Outcome `ok` is the decision itself.

### Other common filters

- Set `Action` to `user.create`, `user.update`, `user.disable`, `user.enable`, or `user.delete` to see changes to a User.
- Set `Action` to `token.create`, `token.update`, `token.rotate`, or `token.revoke` to see changes to an API token.
- Set `Action` to `login` or `login.challenge_failed` and `Outcome` to `failed` to see failed sign-ins. `detail` holds the reason, such as `wrong_password`, `unknown_user`, `challenge`, or `throttled`.
- Set `Caller kind` to `user` and leave `Action` empty to see the actions of a User, with the MCP client name in `Client`.
- Set `Action` to `mcp.approve` or `mcp.disconnect` to see MCP client approvals and disconnects.
- Set `Action` to `auth.refused` to see refused credentials. See [Refused credentials](access-reference.md#refused-credentials-and-requests).
