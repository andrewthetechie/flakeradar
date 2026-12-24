# Google

Read [Before you start](index.md#before-you-start) first.

This guide follows the current Google OpenID Connect documentation. Google was
not tested against a live instance. Google does not send a `groups` claim, so
FlakeRadar cannot create Users from Google groups.
The [shared setup](index.md) covers the settings and Group mapping.

## Create the OAuth client

1. In the Google Cloud Console, configure the OAuth consent screen for the
   project. For a Google Workspace organization, choose an internal user type so
   only organization accounts can sign in.
2. Open **APIs & Services** > **Credentials** > **Create credentials** >
   **OAuth client ID**, and select **Web application**.
3. Under **Authorized redirect URIs**, add
   `<FLAKERADAR_PUBLIC_URL>/api/auth/oidc/callback`.
4. Copy the **Client ID** and **Client secret**.

Set the FlakeRadar settings:

```bash
FLAKERADAR_PUBLIC_URL=https://flakeradar.example.com
FLAKERADAR_OIDC_ISSUER=https://accounts.google.com
FLAKERADAR_OIDC_CLIENT_ID=<client id>
FLAKERADAR_OIDC_CLIENT_SECRET=<client secret>
FLAKERADAR_OIDC_SCOPES=profile email
FLAKERADAR_OIDC_USERNAME_CLAIM=email
```

Google's ID tokens carry the `iss` value `https://accounts.google.com` (or
`accounts.google.com` in some tokens). Use `https://accounts.google.com` as the
issuer. FlakeRadar compares the token's `iss` with the configured issuer
exactly, so a token whose `iss` is `accounts.google.com` is refused with
`provider_failed`. The discovery document is at
`https://accounts.google.com/.well-known/openid-configuration`. Google ID tokens
do not define a `preferred_username` claim. Setting the username claim to
`email` with the `email` scope gives a readable value. FlakeRadar stores that
value as the username and stores no separate email address.

## Groups and Users

Google sends no groups claim. Leave the Group mapping empty, create each User on
`/admin/users` without a password, and send the single-use link. An unknown
Google account cannot sign in without a link. A person who has the link binds
their Google account to that User.

An outsider with a Google account can start the provider login when the consent
screen allows external users. They cannot get a FlakeRadar session unless an
admin gives them a link or the installation has a matching rule. Google has no
groups claim to match. Keep the consent screen internal or limit test users, and
keep at least one local admin.

## Sources

- [OpenID Connect](https://developers.google.com/identity/openid-connect/openid-connect)
- [Google OpenID Connect API Reference](https://developers.google.com/identity/openid-connect/reference)
