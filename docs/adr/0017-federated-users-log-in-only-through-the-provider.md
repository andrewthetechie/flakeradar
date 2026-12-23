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
  Without rules, an admin sets them by hand.
- FlakeRadar's OAuth server still serves MCP clients. The Identity provider signs
  people in to FlakeRadar and is not the MCP authorization server.
