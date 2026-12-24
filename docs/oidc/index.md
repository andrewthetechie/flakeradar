# Set up an identity provider

FlakeRadar can use one OpenID Connect (OIDC) **Identity provider** for sign-in.
The login page then shows a provider button above the password form. Password
login stays available below it, and no setting turns it off. FlakeRadar still
starts when the provider is down. After a provider login, FlakeRadar returns
the person to the page they followed to sign in.

A **Local User** signs in with a FlakeRadar password. A **Federated User** signs
in only through the Identity provider and has no FlakeRadar password, two-factor
authentication or recovery codes.

The provider connection is tested end to end against Keycloak (image pinned by
digest in the Playwright suite). The Authentik, Google, Microsoft Entra ID and
Okta instructions come from each provider's current official documentation.
They were not tested against a live instance of those providers. Check the
provider-specific result on your own installation.

## Before you start

1. Keep at least one active **Local User** with the `admin` Access level. The
   last active local admin cannot be disabled, demoted or deleted. A federated
   admin does not count. Without a local admin, a provider outage can stop every
   admin from signing in.
2. Do not map a provider group that people can choose for themselves. Only an
   Identity provider administrator may change a mapped group. The provider can
   build the groups claim from a profile attribute or a self-service group that
   users edit. Then a person can grant themselves any mapped Access level.
   FlakeRadar cannot detect that change.
3. Know what an outsider with an account at the provider can do. When Group
   mapping rules exist and the provider sends known groups that match a rule,
   the first login creates a User automatically. FlakeRadar does not limit how
   many Users first logins create. The callback per-IP rate limit is the only
   bound. If the provider allows open registration, or lets any member join a
   mapped group, anyone who registers can get access. Restrict registration and
   group assignment at the provider, or leave the Group mapping empty and send
   single-use links only.
4. The Identity provider must support the authorization code flow for a
   confidential client with PKCE `S256`, OIDC discovery and a public-key JWKS.
   FlakeRadar accepts a provider URL only over HTTPS, or over HTTP on localhost.
5. FlakeRadar fetches `UserInfo` as JSON. A provider that signs the `UserInfo`
   response as a JWT is refused. Put the username and groups claims in the ID
   token, or configure the provider to return JSON from `UserInfo`.
6. Put FlakeRadar behind a reverse proxy with an upstream read timeout longer
   than 10 seconds. A provider login waits up to 10 seconds for a Group mapping
   save to release the mapping lock. A shorter proxy timeout answers `504`
   before FlakeRadar can redirect to `/login?provider_error=provider_busy`.
   List the proxy in `FLAKERADAR_TRUSTED_PROXIES`. Without it, all clients share
   the proxy address for the login limits and the Audit log `ip` field.

## Settings

Set these variables in `.env` or the process environment, then restart the
server. A partial or invalid provider configuration stops start-up with a
message that names the missing or invalid variable.

| Variable | Meaning |
|---|---|
| `FLAKERADAR_PUBLIC_URL` | The public origin, over HTTPS or on localhost. Required for provider login. The redirect URI is `<origin>/api/auth/oidc/callback`. |
| `FLAKERADAR_OIDC_ISSUER` | The provider's exact issuer URL from its discovery document. |
| `FLAKERADAR_OIDC_CLIENT_ID` | The client ID. |
| `FLAKERADAR_OIDC_CLIENT_SECRET` or `FLAKERADAR_OIDC_CLIENT_SECRET_FILE` | The client secret, directly or in a file. Set only one form. |
| `FLAKERADAR_OIDC_BUTTON_LABEL` | The button label. Default `Sign in with your organization`. |
| `FLAKERADAR_OIDC_SCOPES` | Extra space-separated scopes beyond `openid`, for example `profile email`. |
| `FLAKERADAR_OIDC_USERNAME_CLAIM` | The ID-token claim that holds the username. Default `preferred_username`. |
| `FLAKERADAR_OIDC_GROUPS_CLAIM` | The ID-token claim that holds the groups list. Default `groups`. |
| `FLAKERADAR_OIDC_LOGIN_MAX_AGE_HOURS` | Hours before a Federated User must sign in through the provider again. Default `24`, range `1` to `168`. |

The defaults live in [Settings](../configuration.md#settings). This table is the
provider view of the same variables.

Register exactly `<FLAKERADAR_PUBLIC_URL>/api/auth/oidc/callback` as the allowed
redirect URI at the provider. Request the scopes that make the provider send the
username and groups claims. FlakeRadar reads the ID token first. It falls back
to JSON `UserInfo` when the username or groups claim is missing.

## Group mapping and Users

Open `/admin/group-mappings` to map provider group names to an Access level and
Scope. See [Group mapping](../access.md#group-mapping) for the page and the
save rules, and the [reference](../access-reference.md#group-mapping) for the
matching rules and locks. Each rule names one group exactly, with exact case.
With several matching rules, only the rules at the highest Access level count
and their Scopes combine. An `admin` rule always covers all Repos. Map the exact
group value the provider sends. For Keycloak, turn **Full group path** on and
map paths such as `/team-a`.

Without rules, an admin creates each User on `/admin/users` without a password
and sends a single-use link. With rules, a first login whose known groups match
a rule creates the User automatically. FlakeRadar takes the username from the
configured claim. It trims the name, refuses control characters and names over
100 characters, and adds a number when the name is taken. There is no character
set rule for names from the provider. A provider username can contain Unicode
or look like an existing name. FlakeRadar records `identity provider` as
`created_by_name` and keeps the provider username in the `user.create` Audit
entry.

A single-use link lasts 7 days and works once. A link names the User in its
preview without using the link. The link is used only when a provider login
succeeds. Whoever completes the provider login with it becomes that User. Send
it only to that person and cancel it when in doubt. A link for a local User
converts that User to a Federated User and keeps the same User id. It removes
the password and 2FA, and ends earlier sessions and MCP connections. Setting a
password for a Federated User converts them back to a Local User and removes the
provider identity.

Logout ends only the FlakeRadar session. The provider session can stay open, so
the logout page says to end it at the provider on a shared computer. Disabling a
person at the provider takes effect within
`FLAKERADAR_OIDC_LOGIN_MAX_AGE_HOURS` for existing sessions and MCP access. To
end access at once, disable the User in FlakeRadar. API tokens are not owned by
a User and have no provider-login age limit. When a person leaves, review the
API tokens they created and revoke the ones no longer needed.

## Provider guides

- [Keycloak](keycloak.md) (tested end to end)
- [Authentik](authentik.md)
- [Google](google.md)
- [Microsoft Entra ID](entra-id.md)
- [Okta](okta.md)

When nobody can sign in through the provider, follow
[Nobody can sign in through the provider](../runbooks/nobody-can-sign-in-through-the-provider.md).
