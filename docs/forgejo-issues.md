# Forgejo issues

FlakeRadar can open a Forgejo issue when a test or job becomes flaky. It can
also link issues that other tools or people filed, and it keeps each link
current.

## Turn on issue filing

Add a Forgejo Tracker on the [Trackers page](trackers.md) in the web UI. Set
the address to the Forgejo server's web address, such as `https://codeberg.org`,
or the address of a self-hosted server. When the server runs under a subpath,
include the subpath in the address, such as
`https://forgejo.example.com/forgejo`.

Create a personal access token with the `write:issue` scope for an account that
can read and write issues in the repositories where FlakeRadar files issues.
Enter the token as the Tracker's credential. The credential is stored encrypted
with `FLAKERADAR_ENCRYPTION_KEY` and is never shown again. Test connection checks
that the token can read issues on the server. A token with only `read:issue`
passes the test. The first filing then fails with `403`, and the Trackers page
shows the error.

Set the issue label and the declined label on the Tracker. A new Tracker uses
`flakeradar` and `wontfix`. FlakeRadar creates a missing issue label in each
Destination and reuses one that exists. Forgejo assigns labels by numeric ID,
and it drops an unknown ID without an error. FlakeRadar checks the label after
it creates an issue and adds the label again when the answer did not apply it.
When the label is still missing after that, FlakeRadar keeps the issue and
writes `tracker.forgejo.label_missing` to the log. The issue has no
`flakeradar` label; the link in FlakeRadar is correct. Add the label by hand.

Forgejo accepts issue titles up to 255 characters, and FlakeRadar shortens a
longer title to 255.

FlakeRadar is tested against Forgejo 17. Gitea may work with a Forgejo Tracker
when its address is set, but it is not tested.

To turn off this feature, disable the Tracker or remove its credential on the
[Trackers page](trackers.md). A failing enabled Tracker shows admins a banner and
sets the `flakeradar_tracker_failing` gauge. No Notification is sent.

## Source links

On Forgejo Actions or Gitea Actions, the report action sends `forge_kind=forgejo`
and `forge_address` from `GITHUB_SERVER_URL`. A Repo with JUnit uploads then gets
Forgejo source links without a Source forge or a Forgejo Tracker. The action
detects Forgejo Runner 7 and later from `FORGEJO_ACTIONS`, and Forgejo Runner 6
or Gitea from `GITEA_ACTIONS`. A runner that names no Forge kind sends no Forge
metadata, and the upload keeps the Repo's other Forge sources. A raw `curl`
upload from either runner sends `forge_kind=forgejo` and `forge_address` from
`GITHUB_SERVER_URL`. See [Source links](github-issues.md#source-links).

## Declined issues

A maintainer on Forgejo marks an issue as accepted, and therefore declined, by
closing it with the Tracker's declined label. FlakeRadar reads a closed issue
with that label as declined: it keeps the link, marks the link `declined`, and
files no new issue. When someone reopens the issue, the link is open again.
When it closes an issue as completed, it removes the declined label so that the
close counts as completed.

## Issues turned off

When issues are turned off in a repository, Forgejo answers `404` for issue
reads. FlakeRadar then checks whether the Tracker can still read issues in that
Destination. With issues turned off, or with a token that lost access, the link
stays and the Tracker reports an error. With issues enabled and readable, a
`404` means the issue is gone: the link clears and filing is possible again.

The filing gate, duplicate rules and the fixed-fix comment work like they do
for GitHub. See [GitHub issues](github-issues.md#filing-gate) for those rules.

Other tools and people can link issues on the Test or Job with a key or a URL.
The key is `#12`, and the URL is
`https://forgejo.example.com/owner/repo/issues/12`. The issue must be in the
Repo or its Destination. See [Issues filed elsewhere](github-issues.md#issues-filed-elsewhere).
