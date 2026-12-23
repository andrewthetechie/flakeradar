# A sign-in link leaked

## Symptom

A single-use sign-in link is in a log, a commit, a chat, an email, or a public
place. The link URL contains `/login#link=`. The secret is after `#link=`.

## Confirm

Sign in as an admin and open `/admin/users`. Find the User in the link. A live
link shows `link expires` under the `Login method` cell. To find out whether
someone used the link, open `/admin/audit` and set `Action` to `link.use`. A
`login` entry with `detail.method` `provider` also shows a provider sign-in.

## Steps

1. Open `/admin/users` and find the User. Click `Cancel link`. The old URL
   stops working at once. If the User still needs access, click `Send link`
   after you cancel the old link. Send the new URL only to that User.
2. Check the Audit log for a `link.use` entry for the User id. If another person
   used the link, click `Disable` on the User row. Disabling ends their sessions
   and MCP connections at once. Then choose one of these repairs:
   - Click `Delete`, and create the User again. Send a new link to the right
     person.
   - Click `Set password`. This converts the User to a local User, removes the
     provider identity, and ends sessions and MCP connections. Give the right
     person the new password.
3. Remove the leaked URL from the place where you found it.

## Check that it worked

Open `/admin/users`. The User no longer shows `link expires`, unless you sent a
new link. The old URL no longer works.
The Audit log has a `link.cancel` entry with the User id as target.

These steps are the same for Docker Compose and for a release binary.

## Explanation

A link works once and expires after 7 days. Whoever completes the provider
login with it signs in as that User. A new link replaces the old link. Account
changes also end an unused link. See
[Identity provider login](../access.md#identity-provider-login) and
[Audit log entries](../access-reference.md#audit-log-entries).
