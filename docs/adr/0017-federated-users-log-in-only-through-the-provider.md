---
status: proposed
---

# Federated Users log in only through the provider

An operator can connect FlakeRadar to one OpenID Connect **Identity provider**. A
**User** is then either a **Local User** or a **Federated User**. A Local User
signs in with a FlakeRadar password. A Federated User signs in only through the
Identity provider and has no FlakeRadar password, no FlakeRadar two-factor
authentication and no recovery codes. FlakeRadar trusts the Identity provider for
the second factor. The password and two-factor routes refuse a Federated User.

A **Federated User** must sign in through the Identity provider again after a set
time. The default is 24 hours and the operator can set 1 hour to 7 days. A
federated session ends after that time. FlakeRadar refuses an MCP request or token
refresh for a Federated User when the last successful provider login is older than
that time. The refusal keeps the MCP connection and its refresh token. The
connection works again after the User signs in through the Identity provider.

The last active admin rule counts only active Local Users. When an operator
configures a provider and no active local admin exists, start-up logs an error and
admins see a banner. Password login stays available below the provider button.

API tokens are local credentials. They are not owned by a User and do not expire
with a provider login. When a person leaves the organization, an admin also
reviews the API tokens that person created.

## Considered Options

- **A password beside the provider login:** rejected. A User would then have two
  ways to sign in, and disabling the person at the provider would not end the
  password login.
- **Stored provider tokens for background checks:** rejected. FlakeRadar contacts
  the provider only during a login and stores no provider token.
- **Links by email address:** rejected. FlakeRadar never links an identity to a
  User by username or email address, because a matching claim does not prove the
  same person. An admin sends a single-use link instead.

## Consequences

- A Federated User who loses access at the provider keeps access for at most the
  provider-login age, unless an admin disables the User in FlakeRadar.
- An MCP client for a Federated User signs in again through the browser after the
  provider-login age.
- A Group mapping decides the Access level and Scope of a Federated User at login.
  Without rules, an admin sets them by hand. A rule matches one provider group
  name exactly and case-sensitively. When several rules match, only the highest
  Access level counts and the Scopes of those rules combine.
- While at least one rule exists, the Group mapping alone sets the Access level and
  Scope of Federated Users. Saving the rules applies them to every Federated User
  in one transaction. A save that leaves no admin who can sign in is refused. A
  Federated User whose groups no longer match any rule loses all access and their
  sessions and MCP grants end. A User who keeps some access but gets less or
  different access keeps their sessions.
- A Federated User created at first login records the constant `identity provider`
  as `created_by_name`. The provider username is stored in the `user.create` Audit
  entry as `provider_username`. FlakeRadar tries the claimed username and up to 49
  numbered variants. After 50 attempts it refuses the login with
  `username_missing`. FlakeRadar does not apply a character set rule to usernames
  claimed at login yet.
- FlakeRadar does not limit how many Users are created at first login. The callback
  per-IP rate limit is the only bound. A provider with open self-registration can
  make that creation public. The PR 3 operator docs must state this limit.
- The provider groups claim is the trust boundary. If the provider derives the
  claim from a user-editable attribute, a person can grant themselves any mapped
  group, and FlakeRadar cannot detect it. Only the provider's administrators may
  change a mapped group. The PR 3 operator docs must state this rule.
- The last active admin rule counts only active Local Users. A Group mapping save
  that leaves no admin who can sign in is refused with `409`. A Federated admin can
  remove their access when another admin remains. The save ends their session.
- FlakeRadar's OAuth server still serves MCP clients. The Identity provider signs
  people in to FlakeRadar and is not the MCP authorization server.
- On HTTPS the provider-login cookie uses the `__Host-flakeradar_oidc` name and
  `Path=/`. The `__Host-` prefix makes the browser refuse a cookie without
  `Secure` and without `Path=/`. It also stops another subdomain from setting
  the cookie the callback reads.
