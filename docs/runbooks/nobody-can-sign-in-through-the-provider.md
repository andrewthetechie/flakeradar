# Nobody can sign in through the provider

## Symptom

The provider button on `/login` is missing, shows an error, or returns the
person to `/login?provider_error=...` with a refusal. Or a person signs in at
the provider but FlakeRadar refuses their groups or identity.

## Confirm

Password login below the provider button still works for a local User. Sign in
as a local admin, open `/admin/audit` with `Action` set to `login` and read the
last rows. A refused provider login writes `detail.method` as `provider` and a
`detail.reason`.

Confirm the provider from the server, not only from your browser:

```bash
curl -fsS "${FLAKERADAR_OIDC_ISSUER%/}/.well-known/openid-configuration" | head -c 200
```

FlakeRadar trims a trailing slash before it requests discovery. The answer
must be JSON and its `issuer` must equal `FLAKERADAR_OIDC_ISSUER` exactly. FlakeRadar must reach the provider from the server for discovery, token
exchange and `UserInfo`. The person's browser must also reach it.

## Fix

| Symptom or `detail.reason` | Cause | Fix |
|---|---|---|
| No provider button. | No `FLAKERADAR_OIDC_*` variable reached the server. The provider was never configured, `.env` holds a typo in the prefix, or the container was not created again after a change. | Set `FLAKERADAR_OIDC_ISSUER`, `FLAKERADAR_OIDC_CLIENT_ID` and one of `FLAKERADAR_OIDC_CLIENT_SECRET` or `FLAKERADAR_OIDC_CLIENT_SECRET_FILE`. Set `FLAKERADAR_PUBLIC_URL` to the public origin. Create the container again. See [Settings](../configuration.md#settings). |
| The server does not start and the log names `FLAKERADAR_OIDC_*` or `FLAKERADAR_PUBLIC_URL`. | A provider setting is incomplete or invalid. Causes include a missing variable, both secret forms, or hours outside 1 to 168. Other causes are an issuer that is not HTTPS (or HTTP on localhost), or one with a query or fragment. A `FLAKERADAR_PUBLIC_URL` that is not an HTTPS origin or localhost also fails. The message names the variable and never the secret. | Correct the named variable in `.env` and create the container again. `docker compose restart` does not read `.env`. See [Settings](../configuration.md#settings). |
| Button answers `FlakeRadar could not reach the identity provider.` (`provider_unavailable`) | Discovery timed out or the provider was unreachable from the FlakeRadar server at login start. | Check DNS, firewall, TLS and the exact issuer URL from the server. Use `curl` above. If the provider is down, password login still works. |
| `provider_failed` (`FlakeRadar could not accept the identity provider's answer.`) | The provider answered unusably. Causes include a wrong issuer or callback `iss`, an invalid ID token, a wrong client secret, or a wrong `azp`. Also check for a missing `iss` parameter or a signed JWT `UserInfo` response. | Set `OIDC_ISSUER` to the issuer from the discovery document, exactly, including any trailing slash. Set the redirect URI to `<PUBLIC_URL>/api/auth/oidc/callback` and check the client secret. Put username and groups in the ID token or return JSON `UserInfo`. Signed JWT `UserInfo` is refused. Check the server clock. |
| `provider_refused` | The provider returned an authorization error, such as a cancelled consent or a disabled account. | Use the provider logs or the person's screen. Enable the account at the provider if it is disabled there. |
| `provider_disabled` | A provider callback reached FlakeRadar when no provider is configured. | Set the OIDC settings and recreate the container. Start the login again from `/login`. See [Settings](../configuration.md#settings). |
| `invalid_request` or `login_expired` | The callback had no code or state, or the login started in another tab or browser, or it took more than 10 minutes. | Start the login again from `/login` in the same browser. |
| `provider_busy` | Another admin saved the Group mapping, or a login waited 10 seconds for that lock. | Try again in a moment. Check for a long-running Group mapping save. Set the reverse proxy upstream timeout above 10 seconds. |
| `unknown_groups` | Group mapping rules exist and the provider sent no usable `groups` list. Examples are a missing claim and Keycloak omitting it for a user in no group. Other examples are Entra `_claim_names` above its group limit, or an ID token with `hasgroups: true` and no `groups`. | Configure the groups claim or mapper. For Keycloak, assign a mapped group. For Entra, use groups assigned to the application or a group filter to stay under the limit. Check `OIDC_GROUPS_CLAIM` matches the provider claim name. FlakeRadar first asks `UserInfo`, which has no `groups`. If that call itself fails, the refusal is `provider_failed`. |
| `no_group_match` | The provider sent known groups, but no Group mapping rule matches them. A known identity also loses its sessions and MCP connections. | Add the group to `/admin/group-mappings` or fix the person's provider group. A link target keeps its password and sessions until a rule matches. |
| `unknown_identity` | No Group mapping rules exist, so FlakeRadar does not create Users at first login. | Create the User on `/admin/users` without a password and send the single-use link. Or add Group mapping rules. |
| `username_missing` | A first login had no usable username claim, or 50 username candidates were already taken. | Check `OIDC_USERNAME_CLAIM` and the provider claim. Create the User with `/admin/users` and send a link. |
| `identity_in_use` | The provider identity already belongs to another User, or another login created it at the same time. | Check the User's provider identity on `/admin/users`. Try again once. |
| `link_unknown`, `link_expired`, `link_used` | The link was replaced, cancelled, expired after 7 days, or already used. | Send a new single-use link from `/admin/users`. |
| `disabled` | The User is disabled in FlakeRadar. A disabled User stays disabled whatever the provider says. | Click **Enable** on `/admin/users` if the person should return. |
| `last_local_admin` | A link would convert the last active local admin to a Federated User. | Create another active local admin first. |
| Provider page says the account is disabled or refuses the person | The person is disabled or not allowed at the provider. | Enable or assign them at the provider. FlakeRadar trusts the provider during login. |
| Entra or another provider sends too many groups | The token omitted `groups` and sent an overage or `_claim_names`. FlakeRadar treats that as unknown groups. | Use groups assigned to the application or a group filter, or put the groups in the ID token within the provider limit. |

## If no local admin can sign in

When a provider is configured and no active local admin exists, start-up logs
`server.no_local_admin` and admins see a banner.
You do not need the provider or a web session to recover an admin. On the
server, run the CLI with the database URL, or in Docker Compose run:

```bash
docker compose run --rm flakeradar admin reset-password admin --clear-2fa
```

For a release binary, run:

```bash
./flakeradar admin reset-password admin --clear-2fa
```

The command prompts for a new password twice, ends that User's sessions, and
clears 2FA. If the provider identity made the User federated, the new password
converts them to a Local User and removes the provider identity. To create another local admin:

```bash
docker compose run --rm flakeradar admin create admin2
```

Sign in at `/login` with the username and password below the provider button.
Then keep that local admin active while you repair the provider. The last
active local admin rule prevents disabling, demoting or deleting that account.

## Check that it worked

```bash
curl -fsS http://127.0.0.1:8000/api/health/ready
```

Sign in as the local admin at `/login`, then click the provider button. The
person returns to the page they started on, and `/admin/audit` shows a `login`
entry with `detail.method` set to `provider` and outcome `ok`. If the person
still has a Group mapping refusal, fix their group at the provider or the rule
on `/admin/group-mappings`.

## Explanation

Provider login uses one OIDC provider and one exact issuer. FlakeRadar contacts
the provider during a login and stores no provider token. Disabling a User in
FlakeRadar ends access at once. Disabling the person at the provider takes
effect within `FLAKERADAR_OIDC_LOGIN_MAX_AGE_HOURS`. A `no_group_match` login for
a known identity ends that User's sessions and MCP connections. See
[Set up an identity provider](../oidc/index.md), [Users, tokens and Scopes](../access.md#identity-provider-login),
[Group mapping](../access.md#group-mapping) and [ADR 0017](../adr/0017-federated-users-log-in-only-through-the-provider.md).
