# Trackers and Repos

A **Tracker** is one connection to a system that holds issues. Each Tracker has
an address, encrypted credential, labels, health, and optional default
Destination. Each Repo uses one Tracker and one Destination.

This version supports the GitHub, GitLab, Forgejo and plugin Tracker kinds. A
plugin Tracker uses the HTTP contract. See [Tracker plugins](tracker-plugins.md).
You can add more than one Tracker of the same kind. Only the Tracker name is
unique.

## Trackers

Open `/admin/trackers` as an admin User. The page lists each Tracker's enabled
state, default state, labels, live Issue link count, and assigned Repo count.
It also shows the credential state, last success, and last error.

![The Trackers page with GitHub, GitLab and Forgejo Trackers](images/trackers.png)

### Add a Tracker

1. Click `Create Tracker`.
2. Enter `Name`, choose `GitHub`, `GitLab`, `Forgejo` or `Plugin` as the kind,
   and enter `Address`. Every User who can read a Repo sees the name in
   `issue.tracker`.
   The name is also in `/metrics`. Keep hostnames that you do not share out of
   names. For GitHub, use `https://github.com`, a stub server URL, or a GitHub
   Enterprise Server URL. For GitLab, use `https://gitlab.com` or the server's
   web address; see [GitLab issues](gitlab-issues.md) for the token scope and
   expiry. For Forgejo, use the server's web address, such as
   `https://codeberg.org`, and include a subpath when the server runs under
   one. See [Forgejo issues](forgejo-issues.md) for its token scope and labels.
   For Plugin, use the plugin's HTTP or HTTPS base URL. See
   [Write a Tracker plugin](tracker-plugin-guide.md).
3. Set `Issue label` (`flakeradar`) and `Declined label` (`wontfix`).
4. Optionally enter `Default Destination`.
5. Select `Default Tracker` when this Tracker serves Repos that use the default.
   At most one Tracker is the default. The dialog selects `Default Tracker` for
   you when no Tracker is the default. New Trackers start enabled.
6. Save the Tracker. Then set its credential on the row. FlakeRadar seals the
   credential with `FLAKERADAR_ENCRYPTION_KEY`. Without that key, the server
   refuses to save a credential with `409`.

The credential is never shown again. Replace it on the same Tracker without
losing its Issue links. Changing the Tracker's address or kind removes the
credential and every pending write key in the same change, including hand-back
rows left by a stopped filing batch. Enter the credential again after that
change.

Changing the address of a Tracker with live Issue links needs `confirm=true`.
An unconfirmed change answers `409` with the live-link count. Existing links
and remembered closes stay on the Tracker.

### Test, disable, and delete

Click `Test connection` to call the Tracker and write its health. Filing,
checking issues, and testing the connection update `last_success_at` or
`last_error_at` and `last_error`. The issue-state sync reads due links in
batches; a failed or unanswered read leaves those links due for the next pass. Replacing
the credential, and a start-up that encrypts it again under a new key, clear the
last error. The next call writes it again when it fails. After you save a
credential, the page tests the connection.

A failed call does not expose the credential in the answer, logs, or Audit log.
A disabled Tracker files nothing, checks nothing, and keeps its links. Enable
it again with `Enable`.

Delete a Tracker with live links only after you confirm the dialog. Delete
clears its Issue links and remembered closes, and sets its assigned Repos to no
Tracker. The issues on the Tracker stay open.

Tracker changes and Repo assignments write an Audit log entry in the same
transaction without the credential. The actions are `tracker.create`,
`tracker.update`, `tracker.credential`, `tracker.disable`, `tracker.enable`,
`tracker.delete`, and `repo.assign`.

## Tracker health

The `Trackers` page shows the last success, the last error, and `Test
connection` for each Tracker. A Tracker is failing when it is enabled and has a
recorded error.

Admins see a banner on every page while an enabled Tracker is failing. The
banner lists up to five Tracker names and states how many more are failing.
It links to the Trackers page. No Notification is sent for a Tracker failure.

`GET /metrics` reports each enabled Tracker as
`flakeradar_tracker_failing{tracker="<name>"}` with `1` for failing and `0` for
healthy. Disabled Trackers are omitted. A Tracker with an unreadable credential
fails after start-up writes its error. A Tracker that never had a credential
entered is not failing.

## Repos

Open `/admin/repos` as an admin User. The page lists every Repo with its
Tracker choice and Destination override. It shows the effective Tracker and
Destination, its newest upload Forge and where the effective Forge comes from.
Set a Repo's Source forge by hand: open `Edit assignment`, choose `Source
forge`, or choose `Automatic` to let the Tracker, the newest JUnit upload and
Pipelines decide. `Edit assignment` also has `Clear upload Forge`; the next
JUnit upload that names a Forge sets it again.

![The Repos page with GitHub, GitLab and Forgejo assignments](images/repos.png)

Each Repo uses the default Tracker, a named Tracker, or no Tracker. A Repo with
no Tracker files no issues. A new Repo uses the default Tracker when one exists.
If no default Tracker exists, a Repo that uses the default files no issues.

The Destination is the first value that exists:

1. The Repo's Destination override.
2. The Tracker's default Destination.
3. The Repo's name, when the Tracker is a Forge.

A plugin Tracker needs a Destination. A Repo assigned to a plugin Tracker with
no Destination files nothing, and the Repos page shows that state.

Changing a Repo's Tracker or Destination does not move existing issues. Old
links keep their Tracker and Destination. A completed close reopens only on the
Repo's current Tracker and Destination. Any other new flake files a new issue.

### Delete a Repo or Project

Use `Delete repo` or `Delete project` on the Repos page. Type the name to
confirm the delete. Deleting a Repo removes its Projects, Tests, Runs,
Executions, Jobs, Reports, and Issue links. Deleting a Project keeps the Repo
and its other Projects.

After a delete commits, FlakeRadar comments on and closes issues that it filed
for the deleted Tests and Jobs. It makes no call for a disabled Tracker or a
Tracker with an unreadable credential. It never changes an issue that a person
linked. See [The API reference](api.md) for the delete routes.

## Upgrade from 0.5

Version 0.6 moves old GitHub Issue links to a default GitHub Tracker and removes
the old GitHub token and label settings. Follow
[Upgrading to 0.6](upgrading-to-0.6.md) before you start the new server.
