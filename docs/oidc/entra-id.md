# Microsoft Entra ID

Read [Before you start](index.md#before-you-start) first.

This guide follows the current Microsoft identity platform documentation.
Microsoft Entra ID was not tested against a live instance. Use the issuer of
one tenant, not the shared multi-tenant issuer.
The [shared setup](index.md) covers the settings and Group mapping.

## Register the application

1. In the Microsoft Entra admin center, open **Entra ID** > **App
   registrations** > **New registration**.
2. Choose **Accounts in this organizational directory only** for a single-tenant
   application. Record the **Application (client) ID** and **Directory (tenant)
   ID**.
3. Under **Authentication**, add a **Web** platform and set the redirect URI to
   `<FLAKERADAR_PUBLIC_URL>/api/auth/oidc/callback`. Leave **ID tokens** under
   implicit and hybrid flows off. FlakeRadar uses the authorization code flow
   only.
4. Under **Certificates & secrets**, create a client secret and copy its value.

Use the tenant-specific v2.0 issuer:

```bash
FLAKERADAR_PUBLIC_URL=https://flakeradar.example.com
FLAKERADAR_OIDC_ISSUER=https://login.microsoftonline.com/<tenant-id>/v2.0
FLAKERADAR_OIDC_CLIENT_ID=<application client id>
FLAKERADAR_OIDC_CLIENT_SECRET=<client secret>
FLAKERADAR_OIDC_SCOPES=profile
```

The well-known document is
`https://login.microsoftonline.com/<tenant-id>/v2.0/.well-known/openid-configuration`.
Do not use `common` or `organizations` as the issuer. That shared endpoint is
for multiple tenants. FlakeRadar requires the configured issuer to equal the
metadata issuer exactly. The `profile` scope returns the default username claim
`preferred_username`.

## Send group claims

1. Open the app registration's **Token configuration** and click **Add groups
   claim**.
2. Select the group types to emit. **Groups assigned to the application** is the
   recommended choice for large organizations because of the token group limit.
3. In the application manifest, the equivalent setting is
   `groupMembershipClaims`: `"SecurityGroup"`, `"ApplicationGroup"`, `"All"`, or
   another valid value.
4. Group values in the `groups` claim are Microsoft Entra group object IDs by
   default. Map those object IDs on `/admin/group-mappings`, unless you know the
   group names are unique and only administrators set them. Microsoft recommends
   the object ID because it is immutable and unique. A group name is not unique.
   To emit names instead, configure the optional claim format in the manifest,
   for example `cloud_displayname` for cloud-only groups, which works only when
   `groupMembershipClaims` is `ApplicationGroup`.
5. The `groups` claim goes in the ID token. The Microsoft `UserInfo` endpoint
   returns standard profile claims and does not return groups, so do not rely on
   `UserInfo` for the mapping.

FlakeRadar cannot follow the Entra group overage lookup. Microsoft sends at most 200 group values in a JWT (`150` for SAML). Above that
limit, the token omits the `groups` claim and includes `_claim_names` with a
`"groups": "src1"` entry and `_claim_sources`. FlakeRadar counts `_claim_names`
as unknown groups. It refuses a login under Group mapping rules with
`unknown_groups`. An ID token with `hasgroups: true` and no `groups` is also
unknown groups. FlakeRadar first asks `UserInfo`, which has no `groups`. If
that call itself fails, the refusal is `provider_failed`. Use **Groups assigned to the application** or a group filter
to stay under the limit.

An account in the tenant that is not assigned to the application can reach the
consent screen if tenant settings allow it. A guest account with access can also
reach it. Such an account gets no FlakeRadar access unless it completes a User
link or its groups match a rule. Keep a local admin and restrict who can access
the enterprise application.

## Sources

- [OpenID Connect (OIDC) on the Microsoft identity platform](https://learn.microsoft.com/en-us/entra/identity-platform/v2-protocols-oidc)
- [Configure optional claims](https://learn.microsoft.com/en-us/entra/identity-platform/optional-claims)
- [Configure group claims for applications](https://learn.microsoft.com/en-us/entra/identity/hybrid/connect/how-to-connect-fed-group-claims)
- [ID token claims reference](https://learn.microsoft.com/en-us/entra/identity-platform/id-token-claims-reference)
- [Microsoft identity platform UserInfo endpoint](https://learn.microsoft.com/en-us/entra/identity-platform/userinfo)
