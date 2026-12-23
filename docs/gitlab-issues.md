# GitLab issues

FlakeRadar can open a GitLab issue when a test or job becomes flaky. It keeps
each issue link current and follows the same [filing gate](github-issues.md#filing-gate),
[duplicate rules](github-issues.md#duplicate-issues) and
[fixed-note rules](github-issues.md#when-the-fix-holds) as GitHub.

## Turn on issue filing

Add a GitLab Tracker on the [Trackers page](trackers.md) in the web UI:

- **Address:** `https://gitlab.com`, a self-managed GitLab web address such as
  `https://gitlab.example.com`, or a server under a subpath such as
  `https://example.com/gitlab`. Do not append `/api/v4`; FlakeRadar derives the
  REST base from the web address. An address that already ends with `/api/v4`
  is accepted too.
- **Credential:** a project or group access token with the `api` scope. The
  token is stored encrypted with `FLAKERADAR_ENCRYPTION_KEY` and is never shown
  again. GitLab access tokens expire by default, within 365 days at most; enter
  a new one with **Replace credential** before it expires, so links stay where
  they are.
- **Issue label:** the label FlakeRadar applies when it opens an issue. It is
  `flakeradar` by default, and GitLab creates a missing label for you.
- **Declined label:** the label that means the team accepts the flake. It is
  `wontfix` by default.

A Repo's issues go to its Destination. The Destination is the Repo's own
Destination when set, else the Tracker's default Destination, else the Repo
name. On GitLab a Destination is a project path, including a nested group such
as `group/subgroup/app`. FlakeRadar URL-encodes the project path in each REST
request.

FlakeRadar opens one issue for each flaky test or job, with the Tracker's issue
label. It opens issues after it processes a report, never while it accepts an
upload. GitLab accepts issue descriptions up to 1,048,576 characters, and
FlakeRadar shortens a longer body to that limit.

To turn off filing for a Tracker, disable it or remove its credential on the
Trackers page. Its existing links stay where they are.

If an issue that you expect is missing, follow
[Issues are not filed](runbooks/issues-not-filed.md).

## Issue state and declined issues

GitLab has no "not planned" close reason. FlakeRadar reads a closed issue as
**declined** when it carries the Tracker's declined label. Closing an issue as
completed, or closing it without the declined label, clears the link and
remembers the close for the reopen window. Closing an issue as declined keeps
the link and files nothing new. Reopening it makes the link open again.

A moved issue shows as closed with a `moved_to_id` in the GitLab API. FlakeRadar
reads that field before it treats the close as completed, keeps the link and
marks it moved when the new project cannot be read.

A missing issue clears the link only when the token can still read issues in the
Destination. A token that lost access keeps the link and reports a Tracker
problem.

When GitLab returns `429 Too Many Requests`, FlakeRadar stops that Tracker's
batch and honours the `Retry-After` header.

## Linking an issue filed elsewhere

Another tool or a person can link a GitLab issue to a test or job. Pass the
issue key (`#12` or `12`) or its URL. Both GitLab issue URL forms work:

- `https://gitlab.com/group/project/-/issues/12`
- `https://gitlab.com/group/project/-/work_items/12`

The issue must be in the Repo's Tracker, in the Repo itself or in its
Destination. Anything else answers `422`. When the Tracker has a credential,
FlakeRadar reads the issue before it stores the link. A GitLab Tracker without
a credential accepts links and builds the URL, but files and checks nothing.

```bash
curl -X PUT "https://flakeradar.example.com/api/tests/$TEST_ID/issue" \
  -H "X-API-Key: $FLAKERADAR_TOKEN" -H "Content-Type: application/json" \
  -d '{"key": "#12"}'
```

- For a job, use `/api/jobs/{id}/issue`.
- The MCP tool `link_issue` takes the same `key` or `url`.
- GitLab REST documentation: [Issues API](https://docs.gitlab.com/api/issues/)
  and [REST authentication](https://docs.gitlab.com/api/rest/authentication/).
