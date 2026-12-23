# Keycloak

Read [Before you start](index.md#before-you-start) first.

This guide was checked against the Keycloak container in the Playwright `e2e`
suite: Keycloak 26.4.7, image
`quay.io/keycloak/keycloak:26.4@sha256:9409c59bdfb65dbffa20b11e6f18b8abb9281d480c7ca402f51ed3d5977e6007`.
The suite imports `frontend/e2e/fixtures/keycloak-realm.json`. It covers first
login, a changed group, no matching group, a single-use link, logout and login
again, and a wrong issuer. It also covers a stopped provider and a user disabled
at Keycloak.
The [shared setup](index.md) covers the settings and Group mapping.

## Create the client

1. In the Keycloak Admin Console, select the realm and open **Clients**, then
   **Create client**.
2. Set **Client type** to `OpenID Connect` and enter a **Client ID**, for
   example `flakeradar`.
3. On **Capability config**, enable **Client authentication** and
   **Standard flow**. Disable direct access grants and implicit flow.
4. On the same **Capability config** screen, set **PKCE Method** to `S256`.
   Keycloak 26.3 and later show it there. In 26.2 and earlier it is **Proof Key
   for Code Exchange Code Challenge Method** under the client's **Advanced** tab.
5. On **Login settings**, set **Valid redirect URIs** to
   `<FLAKERADAR_PUBLIC_URL>/api/auth/oidc/callback` and **Web origins** to
   `<FLAKERADAR_PUBLIC_URL>`.
6. On **Credentials**, copy the client secret.

Set the FlakeRadar settings:

```bash
FLAKERADAR_PUBLIC_URL=https://flakeradar.example.com
FLAKERADAR_OIDC_ISSUER=https://keycloak.example.com/realms/flakeradar
FLAKERADAR_OIDC_CLIENT_ID=flakeradar
FLAKERADAR_OIDC_CLIENT_SECRET=<client secret>
FLAKERADAR_OIDC_SCOPES=profile
```

`FLAKERADAR_OIDC_ISSUER` is the issuer from the realm discovery document:
`https://<keycloak-host>/realms/<realm>`. It has no trailing slash. For the local
test container it is `http://localhost:18080/realms/flakeradar`.

## Send the groups claim

The default `profile` client scope sends `preferred_username`. FlakeRadar
requests it through `FLAKERADAR_OIDC_SCOPES=profile`.

Add a group mapper to the client:

1. Open **Clients** > `flakeradar` > **Client scopes** >
   `flakeradar-dedicated` > **Add mapper** > **By configuration**.
2. Select **Group Membership**.
3. Set **Name** and **Token Claim Name** to `groups`.
4. Turn **Full group path** on to send paths such as `/team-a`. Map the full
   path (`/team-a`) on `/admin/group-mappings`. With **Full group path** off,
   Keycloak sends only the short name, so any group or subgroup with that name
   matches the same rule. The test realm uses **Full group path** on.
5. Turn on **Add to ID token**, **Add to access token** and **Add to userinfo**.
6. Save, then map the group names on `/admin/group-mappings` in FlakeRadar.

Keycloak omits the `groups` claim when a user belongs to no group. FlakeRadar
treats a missing claim as unknown groups and refuses the login under Group
mapping rules with `unknown_groups`. Assign the person to a mapped group to let
them sign in. A person removed from their last mapped group keeps existing
sessions and MCP connections until the provider-login age ends. That age is 24
hours by default and at most 7 days. Disable the User in FlakeRadar to end
access at once.

## Sources

- Keycloak Server Administration Guide, 26.4: <https://www.keycloak.org/docs/26.4.7/server_admin/>
- Test fixture only. Never import `frontend/e2e/fixtures/keycloak-realm.json`
  into a real install. It holds a fixed client secret, published user
  passwords, `sslRequired: none`, a localhost redirect URI and no Group mapping
  rules.
