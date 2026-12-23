# Authentik

Read [Before you start](index.md#before-you-start) first.

This guide follows the current Authentik documentation. Authentik was not tested
against a live instance. Confirm the issuer and claims in your own provider.
The [shared setup](index.md) covers the settings and Group mapping.

## Create the application and provider

1. In the Authentik Admin interface, open **Applications** > **Applications**
   and click **New Application**.
2. Enter the application settings, then select **OAuth2/OIDC** as the
   **Provider Type**.
3. Configure the provider with a confidential client and set the **Redirect
   URIs** to `<FLAKERADAR_PUBLIC_URL>/api/auth/oidc/callback`.
4. On the provider page, copy the **Client ID** and **Client secret**.
5. Select a **Signing Key** from a certificate-key pair. Without a signing key,
   Authentik signs JWTs with `HS256` and the client secret. That publishes no
   public key in JWKS, and FlakeRadar requires asymmetric public keys. Select an
   RSA or other supported public-key certificate pair.
6. If the provider offers **Include claims in id_token**, turn it on. The
   username and groups are then available in the ID token and in `UserInfo`.

Authentik's default issuer mode derives the issuer from the application slug:

```text
https://<authentik-host>/application/o/<application_slug>/
```

Set `FLAKERADAR_OIDC_ISSUER` to the exact issuer shown on the provider page.
Include the trailing slash. The discovery document is served at
`https://<authentik-host>/application/o/<application_slug>/.well-known/openid-configuration`.

Set the FlakeRadar settings:

```bash
FLAKERADAR_PUBLIC_URL=https://flakeradar.example.com
FLAKERADAR_OIDC_ISSUER=https://authentik.example.com/application/o/flakeradar/
FLAKERADAR_OIDC_CLIENT_ID=<client id>
FLAKERADAR_OIDC_CLIENT_SECRET=<client secret>
FLAKERADAR_OIDC_SCOPES=profile
```

## Groups and users

Request the `profile` scope. Authentik's default `profile` scope mapping returns
the user's group names in the `groups` claim. A custom scope mapping that
returns a `groups` list adds to the default list. To filter groups, remove the
default `profile` mapping from the provider and add a custom mapping that
returns the claims you want. The returned claims are available from `UserInfo`.
Enable **Include claims in id_token** on the provider to put them in the ID token.

Use an application access policy or binding to limit who can use the
application. By default every user with access to the application can request
its scopes. Do not map a group that users can join themselves.

## Sources

- [OAuth 2.0 provider](https://docs.goauthentik.io/docs/add-secure-apps/providers/oauth2/)
- [Create an OAuth2 provider](https://docs.goauthentik.io/docs/add-secure-apps/providers/oauth2/create-oauth2-provider/)
- [Provider property mappings](https://docs.goauthentik.io/docs/add-secure-apps/providers/property-mappings/)
