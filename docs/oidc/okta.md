# Okta

Read [Before you start](index.md#before-you-start) first.

This guide follows the current Okta developer documentation. Okta was not tested
against a live instance. For OpenID Connect single sign-on, Okta recommends its
org authorization server. Custom authorization servers also work if you need
custom claims or policies. They require Okta API Access Management.
The [shared setup](index.md) covers the settings and Group mapping.

## Create the OIDC application

1. In the Okta Admin Console, open **Applications** > **Applications** and
   create a **New App Integration** with **OIDC** and **Web Application**.
2. Set the **Sign-in redirect URI** to
   `<FLAKERADAR_PUBLIC_URL>/api/auth/oidc/callback`.
3. Assign the users or groups who may use the application.
4. Copy the **Client ID** and **Client secret**.

With the org authorization server, use the org base URL as the issuer:

```bash
FLAKERADAR_PUBLIC_URL=https://flakeradar.example.com
FLAKERADAR_OIDC_ISSUER=https://<yourOktaDomain>
FLAKERADAR_OIDC_CLIENT_ID=<client id>
FLAKERADAR_OIDC_CLIENT_SECRET=<client secret>
FLAKERADAR_OIDC_SCOPES=profile groups
```

The org authorization server's discovery document is
`https://<yourOktaDomain>/.well-known/openid-configuration`. For a custom
authorization server, the issuer is
`https://<yourOktaDomain>/oauth2/<authorizationServerId>` (use `default` for the
default custom server), and its discovery document is at
`https://<yourOktaDomain>/oauth2/<authorizationServerId>/.well-known/openid-configuration`.

## Add the groups claim

For the org authorization server:

1. Open the app's **Sign On** tab and edit **OpenID Connect ID Token**.
2. In **Group claim type**, select **Filter**.
3. In **Group claims filter**, keep the name `groups` and enter a filter such as
   **Matches regex** `.*` to return the user's groups.
4. Save and refresh the application data.
5. Request the `groups` scope, as shown above, so the groups claim is returned.

The org authorization server can put the groups claim in the ID token. It does
not put the claim in an access token. For a custom authorization server, open
**Security** > **API**, select the authorization server, open **Claims**, and
add a claim named `groups` with **Value type** **Groups**. Set **Include in
token type** to **ID Token** and **Always**, with a filter such as `.*`. Map the
exact group names or values that Okta emits on `/admin/group-mappings` in
FlakeRadar.

Okta returns `preferred_username` from the `profile` scope. An Okta user who can
sign in to the org but is not assigned to the application gets no FlakeRadar
User. The same applies when the user's groups do not match a rule. Restrict
application assignment and do not map a group that users can join themselves.

## Sources

- [Authorization servers](https://developer.okta.com/docs/concepts/auth-servers/)
- [Customize tokens returned from Okta with a groups claim](https://developer.okta.com/docs/guides/customize-tokens-groups-claim/main/)
