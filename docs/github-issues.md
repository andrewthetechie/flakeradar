# GitHub issues

FlakeRadar can open a GitHub issue when a test or job becomes flaky. It can
also link issues that other tools or people filed, and it keeps each link
current. For GitLab, read [GitLab issues](gitlab-issues.md); for Forgejo,
read [Forgejo issues](forgejo-issues.md).

## Turn on issue filing

Add a GitHub Tracker on the [Trackers page](trackers.md) in the web UI and enter a fine-grained
PAT with Issues:write on your repos. The credential is stored encrypted with
`FLAKERADAR_ENCRYPTION_KEY` and is never shown again. Set the Tracker's issue
label there too. A new Tracker uses `flakeradar`. A Destination on a Tracker or
on a Repo assignment may not contain a `.`, `..` or empty path part.

GitHub Enterprise may work through a custom Tracker address, but it is not
tested.

When a test or job passes the [filing gate](#filing-gate), FlakeRadar opens an
issue in the repo of that test or job. For a test, the issue contains:

- the repo, project, file and line.
- a source link to the test at its last failing commit, when the Repo's Forge is known.
- the score and the threshold that applied.
- the proven flake count.
- the suite and classname.
- the last failing commit and branch.
- the last 10 executions.
- a sample failure traceback.

FlakeRadar opens one issue for each test or job, with the Tracker's issue label.
It opens issues after it processes a report, never while it accepts an upload.
When GitHub returns a rate-limit error, FlakeRadar stops that batch. A stop or
loss of leadership ends the batch after the call that is in flight. FlakeRadar
keeps a pending create row for each test or job the batch did not reach,
including the Job candidates of a report whose Test filing stopped. A leader
term that starts after the stop, for example after a restart, files them, for
up to seven days. Fixed notes of a report whose filing stopped are not saved;
the next report that touches that test or job posts them. Outcomes still
waiting in the queue when the process exits are lost; the next report that
touches the test or job files it. GitHub accepts issue titles
up to 256 characters, and FlakeRadar shortens a longer title to 256.

To turn off this feature, disable the Tracker or remove its credential on the
[Trackers page](trackers.md). A failing enabled Tracker shows admins a banner and
sets the `flakeradar_tracker_failing` gauge. No Notification is sent.

If an issue that you expect is missing, follow
[Issues are not filed](runbooks/issues-not-filed.md).

## Other issue systems

A plugin Tracker connects FlakeRadar to another issue system and holds that
system's credential. See [Tracker plugins](tracker-plugins.md) for the contract,
[Write a Tracker plugin](tracker-plugin-guide.md) for the check command and
sample, and [Map a plugin to Jira or Linear](tracker-plugin-jira-linear.md) for
Jira and Linear details.

## Source links

A Test's issue body and its history carry a link to the file and line at the
last failing commit. The link uses the first known Forge:

1. The Source forge set on the Repo.
2. The Repo's Tracker, when its kind is GitHub, GitLab or Forgejo. A disabled
   Tracker still counts.
3. The Forge named by the newest JUnit upload of the Repo that named one. An
   upload without a Forge leaves the stored upload Forge unchanged, and a
   duplicate upload does not replace it.
4. `https://github.com`, when a Pipeline report of the Repo names the `github`
   provider.
5. Otherwise there is no link.

A JUnit upload names its Forge with the optional `forge_kind` and
`forge_address` parameters. FlakeRadar stores the newest accepted upload Forge
on the Repo, so processing an older Report later cannot replace it. A write
token can name the Forge for a Repo in its Scope. The address must be an
absolute `http://` or `https://` web base without a username, password, query or
fragment. FlakeRadar never calls that address; it only builds links from it.
An admin sees the newest upload Forge and where the effective Forge comes from
on `/admin/repos`, and can override it with the manual Source forge or a Forge
Tracker. An admin can also clear the upload Forge on `/admin/repos`; the next
JUnit upload that names a Forge sets it again.

Set or clear the Source forge on `/admin/repos`: select `Edit assignment` and
choose `Source forge`. Choose `Automatic` to let the Repo's Tracker and
Pipelines decide, or choose GitHub, GitLab or Forgejo and enter its web
address. Every Repo that existed before this release starts with GitHub set,
so choose `Automatic` to let the Tracker decide. Repo names and their paths in
links are lowercase. A GitHub or Forgejo Repo with more than two path parts
gets no link. File names are URL-encoded in the link.

A Repo with only JUnit uploads that name no Forge and no forge Tracker has no
source link until you set its Source forge or an upload names a Forge.
`/admin/repos` shows `No known Forge, so no source links.` for it.

## Filing gate

`FLAKERADAR_FLAKE_THRESHOLD` makes a test or job flaky — it stays flaky until its
score falls below `FLAKERADAR_RECOVER_THRESHOLD` ([ADR 0012](adr/0012-tier-hysteresis.md)) —
but it does not control issues. Three independent minimums control issues. FlakeRadar
opens an issue only when a test meets each minimum that is not zero:

```
FLAKERADAR_ISSUE_MIN_SCORE=0.30          # minimum flakiness score (0..1)
FLAKERADAR_ISSUE_MIN_PROVEN_FLAKES=0     # minimum same-commit fail+pass count
FLAKERADAR_ISSUE_MIN_FAILURES=0          # minimum failures in the recent window (each failed retry counts)
```

Set a minimum to `0` to ignore that signal. You can use score, proven flakes,
failures, or any combination. With the defaults, only the score counts (score
0.30 or higher).

If you get false positives, increase these minimums. Do not change the tier
threshold for this. If all three minimums are `0` and the Tracker has a credential,
FlakeRadar opens an issue for each test that it processes. Keep `MIN_SCORE`
above 0.

When `FLAKERADAR_FIXED_STREAK` is set, it adds a fourth signal. A test or
job that already has that clean streak gets no new issue. Its fix holds, so it
is not a current flake. See [When the fix holds](#when-the-fix-holds).
A failure resets the streak and makes filing possible again.

A test or job that a person acknowledged is the other case that sends nothing:
FlakeRadar opens no new issue for it while the acknowledgement lasts, whatever
its score — the flake is known and owned, so the tracker needs no second copy.
An acknowledged test or job that already has an issue link keeps that link.
When the acknowledgement ends, the gate above applies again.

For a job, the failure count includes only unexplained failures.

## Duplicate issues

FlakeRadar stores the Issue link on the test or job. While the test or job has
that link, FlakeRadar opens no new issue for it.

At each maintenance interval, FlakeRadar asks GitHub for the state of each
stored issue. When an issue is closed as completed, FlakeRadar clears the link
and remembers the close. When a later report makes the test or job flaky again
within `REOPEN_DAYS` days (default `30`), FlakeRadar
reopens that issue with the comment "FlakeRadar reopened this issue: the flaky
test or CI job it tracks is flaky again." instead of opening a new one. An
issue that was deleted is never reopened: the next report opens a new issue.
Setting `FLAKERADAR_REOPEN_DAYS=0` turns reopening off, so every
re-flake opens a new issue.

An issue closed as not planned is the exception. The team has said that the
flake is known and accepted. Thus FlakeRadar keeps the link, sets its state to
`declined`, and files nothing new. When someone reopens the issue, FlakeRadar
sets the state back to `open`.

To file a new issue for a link that a not-planned close holds, remove the link
with one of these:

- `DELETE /api/tests/{id}/issue`
- `DELETE /api/jobs/{id}/issue`
- the MCP tool `unlink_issue`

This clears the link, and makes filing possible again.

The dashboard shows a link to the issue on the leaderboard row and in the
detail panel. It marks a link with state `declined`. The API and the MCP server
return the link as an `issue` object with `tracker`, `tracker_kind`, `key`,
`url` and `state` (`open`, `declined` or `moved`). The object is `null` when the
test or job has no link. It appears in `/api/tests`, `/api/tests/{id}/history`,
and the `get_test` and `top_flaky_tests` tools.

## When the fix holds

```
FLAKERADAR_FIXED_STREAK=0                # the clean streak that posts the note
FLAKERADAR_CLOSE_FIXED=false             # also close the issue when the note posts
FLAKERADAR_PUBLIC_URL=                   # dashboard URL used for the link in the note
```

`FIXED_STREAK` is `0` by default, which turns this feature off. When it
is set, FlakeRadar watches each test or job with a linked issue. The clean
streak is the number of consecutive passing runs on the default branch. When
the clean streak reaches the setting, FlakeRadar comments one time on the
issue:

> FlakeRadar: N passing runs on `<default branch>` since the last failure
> (score now X). The fix appears to hold.

FlakeRadar posts the comment after it processes a report, like filing.

The comment does not repeat while the fix holds. If the test or job fails
again, the clean streak goes back to `0`, and a later streak makes a new
comment. When you link the test or job to a different issue, a new comment is
also possible.

With `CLOSE_FIXED` set to `true`, FlakeRadar also closes the issue as
completed when it posts the comment. The next maintenance sync then clears the
link as usual, and a later flake can open a new issue. See
[Duplicate issues](#duplicate-issues).

With `FLAKERADAR_PUBLIC_URL` set, the comment has a link to that test or job in the
dashboard. Leave it empty to post only the sentence.

## Issues filed elsewhere

Another tool or a person can file the issue instead, for example a triage bot,
an agent, or you. Link the issue to the test or job. FlakeRadar then treats it
as an issue that it filed itself:

- The dashboard and the API show the link.
- FlakeRadar files no duplicate.
- A link added while a filing batch runs stops the create for that test or job.
  A link added during the one Tracker call leaves the new issue open, and
  FlakeRadar keeps the link you added.
- The maintenance sync clears the link when the issue is closed.

There is one difference. An [admin delete](api.md#delete-a-repo-or-a-project)
closes only the issues that FlakeRadar filed. It never comments on or closes an
issue that you linked.

```bash
curl -X PUT "https://flakeradar.example.com/api/tests/$TEST_ID/issue" \
  -H "X-API-Key: $FLAKERADAR_TOKEN" -H "Content-Type: application/json" \
  -d '{"key": "#123"}'
```

Send `url` instead of `key` when the caller has the issue URL. When the Tracker
has a credential, FlakeRadar reads the issue before storing the link; if the
Tracker cannot answer, the route answers `503` and stores nothing. A forge
Tracker without a credential accepts links and builds the URL.

- For a job, use `/api/jobs/{id}/issue`. Get the id from `/api/tests`,
  `/api/jobs` or the MCP tools.
- The issue must be in the Repo itself or in its Destination. `url` is optional.
  If you send it, it must be the URL of that issue in the Repo or Destination.
  Otherwise the request fails with `422`.
- If the test or job already has a link to a different issue, the request fails
  with `409`. Add `?replace=true` to replace the link. The same number again
  succeeds and keeps the existing link.
- `DELETE` on the same path removes the link.
- Agents can use the MCP tools `link_issue` and `unlink_issue`.

The sync uses the credential of the Repo's Tracker. Without a credential, a
link stays until you delete it. The token must be able to read the issues of
each repo where you link issues. When GitHub answers `404`, FlakeRadar probes
the repo's `has_issues`: with issues on, the issue is treated as deleted and its
link clears; with issues off or the repo unreadable, the link stays and the
Tracker reports the problem.
