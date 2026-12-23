# Keycloak

This guide was checked against the Keycloak container in the Playwright `e2e`
suite: Keycloak 26.4.7, image
`quay.io/keycloak/keycloak:26.4@sha256:9409c59bdfb65dbffa20b11e6f18b8abb9281d480c7ca402f51ed3d5977e6007`.
The suite imports `frontend/e2e/fixtures/keycloak-realm.json`. It covers first
login, a changed group, no matching group, a single-use link, logout and login
again, and a wrong issuer. It also covers a stopped provider and a user disabled
at Keycloak.

## Create the client

1. In the Keycloak Admin Console, select the realm and open **Clients**, then
   **Create client**.
2. Set **Client type** to `OpenID Connect` and enter a **Client ID**, for
   example `flakeradar`.
3. On **Capability config**, enable **Client authentication** and
   **Standard flow**. Disable direct access grants and implicit flow.
4. On **Login settings**, set **Valid redirect URIs** to
   `<FLAKERADAR_PUBLIC_URL>/api/auth/oidc/callback` and **Web origins** to
   `<FLAKERADAR_PUBLIC_URL>`.
5. Under **Advanced**, set **Proof Key for Code Exchange Code Challenge Method**
   to `S256`.
6. On **Credentials**, copy the client secret.

Set the FlakeRadar settings:

```dotenv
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
4. Turn **Full group path** off to send group names such as `team-a`. Turn it on
   to send paths such as `/team-a`. Map the exact value that Keycloak sends.
5. Turn on **Add to ID token**, **Add to access token** and **Add to userinfo**.
6. Save, then map the group names on `/admin/group-mappings` in FlakeRadar.

Keycloak omits the `groups` claim when a user belongs to no group. FlakeRadar
treats a missing claim as unknown groups and refuses the login under Group
mapping rules with `unknown_groups`. Assign the person to a mapped group to let
them sign in.

## Sources

- Keycloak Server Administration Guide: <https://www.keycloak.org/docs/latest/server_admin/>
- Keycloak protocol mappers and client configuration are also fixed in the
  tested realm fixture at `frontend/e2e/fixtures/keycloak-realm.json`.
