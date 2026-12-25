# Issues are not filed

## Symptom

A test or job is flaky in the dashboard, but its Tracker has no issue.

## Confirm

Open the Trackers page in the web UI. Each Tracker shows its last success, last
error and a **Test connection** button. A refused connection or a visible error
names the cause without showing the credential. A failing enabled Tracker also
shows an admin banner on every page and sets the `flakeradar_tracker_failing`
gauge. No Notification is sent for a Tracker failure.

For the server log, run:

```bash
docker compose logs --since 24h flakeradar | grep -E 'Tracker|tracker\.'
```

| Log text or page state | Cause | Fix |
|---|---|---|
| The Trackers page lists no Tracker, or the Repo uses a Tracker with no credential | No Tracker files for that Repo. | Add a Tracker, or set its credential on the Trackers page. |
| `Tracker batch finished` with `linked=0 skipped_repos=0 stopped=None` | No test or job passed the [filing gate](../github-issues.md#filing-gate). | Check the minimums below. |
| `Tracker issue creation skipped for this Repo`, `status=401` | The credential is wrong or expired. GitLab access tokens expire by default. | Enter a new credential on the Trackers page. |
| The same text, `status=403`, `404` or `410` | The credential lacks issue permission for the Destination, the Destination path is wrong, or issues are off there. | Correct the credential or the Destination. |
| The same text, `status=405` | The Destination was renamed or transferred. | Update the Repo's Destination or the Tracker's default Destination. |
| `Tracker unreachable, skipping issue filing` | The server cannot connect to the Tracker address. | Check the address and outbound HTTPS. Start the plugin service when the Tracker is a plugin. |
| `Tracker rate limit; stopping the filing batch` | The Tracker limits the credential. GitLab sends `Retry-After`. | Wait. A later report starts filing again. |
| `Tracker issue creation failed` | The Tracker refused the issue. The line has the status and the answer. | Read the answer. For a plugin, also run `flakeradar tracker check`. |
| `plugin answered an invalid ...` | The plugin broke the contract. | Run `flakeradar tracker check` and fix the named step. |
| `Tracker issue filing could not store its write key` | The database refused the pending key write. | Inspect the database connection. |
| `Tracker issue filing could not check for a live Issue link; skipped the row` | The database refused the read. | Inspect the database connection; the next Report files the test. |
| `Tracker filing could not read its pending creates` | The database refused the read. | Inspect the database connection; the next Report files the test. |
| `a live Issue link appeared before the create; skipped it` | Someone linked the Issue during the batch. | None. |
| `status=404` on a sync check and a Tracker problem | The token cannot read the Destination. | Restore access; links are kept. |
| `Tracker issue creation skipped for this Repo` with `Forgejo answered 404` (a Forgejo Tracker) | Issues are off in the repository, or the account of the token cannot see it. | Turn issues on in the repository, or give the account of the token access to it. |
| `tracker.forgejo.label_missing` (a Forgejo Tracker) | Forgejo created the issue without its label. The issue link is correct. | Add the label on the issue in Forgejo. |

For a plugin Tracker, run the contract check against its address. It creates
real issues in the named Destination and says so before it sends a request:

```bash
flakeradar tracker check http://127.0.0.1:8081 --destination QA
```

Enter or pipe the plugin Bearer token. The check prints the first failed step
or ends with `PASS`. `Test connection` on `/admin/trackers` calls
`/v1/describe` and checks that a wrong token answers `401`. It does not create
an issue. A Repo with no Destination on a plugin Tracker files nothing. The
Repo assignment API answers `422` with
`the plugin Tracker needs a Destination for this Repo`.

If the log has no line that explains it, check in this order:

1. The Repo resolves to an enabled Tracker with a readable credential and the
   right Destination, and no failing banner appears. A plugin Tracker also
   needs a Destination from the Repo or the Tracker's default. See
   [Trackers and Repos](../trackers.md).
2. The score is at least `FLAKERADAR_ISSUE_MIN_SCORE`, and the other minimums
   are met. With the default minimums a `suspect` test gets no issue; the gate
   reads the score, not the tier.
3. Nobody acknowledged the test or job.
4. The test or job has no issue link already. A link in the `declined` state
   blocks filing until someone reopens the issue or removes the link.
5. A new report arrived for it. FlakeRadar files issues after it processes a
   report. A stopped filing batch leaves pending create rows that a leader term
   that starts after the stop, for example after a restart, files without a new
   report, for up to seven days, including Job candidates of a report whose
   Test filing stopped. Fixed notes of that report wait for the next report,
   and outcomes still waiting in the queue at exit are lost until the next
   report that touches the test or job.

## Steps

1. Correct the Tracker's address, credential, Destination or label on the
   Trackers page. Changes apply without a restart. Changing the address or kind
   clears the stored credential and pending keys, including the hand-back rows
   a stopped filing batch left, so enter the credential again. A stopped batch
   then waits for the next report that touches its tests or jobs. Replacing
   only the credential keeps pending keys. See
   [Trackers and Repos](../trackers.md) and
   [Turn on issue filing](../github-issues.md#turn-on-issue-filing).
2. For a repository that uses the wrong Tracker, assign it on the Repos page.
   Old links stay on the Tracker and Destination they were made on. Give a
   plugin Repo a Destination when the Tracker has no default Destination.
3. For an environment setting, create the container again. `docker compose
   restart` does not read `.env`.

   ```bash
   docker compose up -d flakeradar
   ```

4. Click `Test connection` for a built-in Tracker, or run
   `flakeradar tracker check` for a plugin.
5. Run the CI job of the flaky test again, so that a new report arrives.

For a release binary, do the same in its web UI; for an environment setting,
set the variable and restart the process.

## Check that it worked

The log has `filed a Tracker issue`, and the dashboard shows the issue link on
the test or job.
