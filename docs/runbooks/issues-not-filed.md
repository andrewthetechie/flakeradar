# Issues are not filed

## Symptom

A test or job is flaky in the dashboard, but no issue appears in its issue
system.

## Confirm

Open `/admin/trackers` as an admin User. The Tracker row shows its enabled
state, credential state, last success, last error, and live Issue link count.
Use `Test connection` to call the Tracker.

```bash
docker compose logs --since 24h flakeradar | grep 'Tracker'
```

For a release binary, search its log for `Tracker`.

| Log text | Cause | Fix |
|---|---|---|
| No line at all | You disabled the Tracker, or it has no credential. | Enable the Tracker and enter its credential on `/admin/trackers`. |
| Only `Tracker batch finished` with `linked=0 skipped_repos=0 stopped=None` | No test or job passed the [filing gate](../github-issues.md#filing-gate). | Do the checks below. |
| `Tracker issue creation skipped for this Repo`, `status=401` | The credential is wrong or expired. | Enter a new credential on `/admin/trackers`. |
| The same text, `status=403`, `404` or `410` | The credential lacks `Issues: write` for the Repo, the Repo or Destination is wrong, or issues are off. | Correct the credential, Tracker address, or Repo assignment. |
| `Tracker unreachable, skipping issue filing` | The server cannot connect to the Tracker. | Allow outbound HTTPS from the server to that address, or start the plugin service. |
| `Tracker rate limit; stopping the filing batch` | The Tracker limits the credential. | Wait. A later report starts filing again. |
| `Tracker issue creation failed` | The Tracker refused the issue. The line has the status and the answer. | Read the answer. For a plugin, also run `flakeradar tracker check`. |
| `plugin answered an invalid ...` | The plugin broke the contract. | Run `flakeradar tracker check` and fix the named step. |
| `Tracker issue filing could not store its write key` | The database refused the pending key write. | Inspect the database connection. |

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

If no line explains the missing issue, check in this order:

1. You enabled the Tracker, its credential is readable, and it has no failing
   banner. See [Trackers and Repos](../trackers.md).
2. The Repo uses that Tracker or a default Tracker exists, and its Destination
   is correct. A plugin Tracker also needs a Destination from the Repo or the
   Tracker's default.
3. The score is at least `FLAKERADAR_ISSUE_MIN_SCORE`, and the other minimums
   are met. With the default minimums a `suspect` test gets no issue. The gate
   reads the score, not the tier.
4. Nobody acknowledged the test or job.
5. The test or job has no issue link already.
6. A new report arrived for it. FlakeRadar files issues only after it processes
   a report.

## Steps

1. Correct the Tracker, credential, Repo assignment, or setting. See
   [Trackers and Repos](../trackers.md) and
   [Turn on issue filing](../github-issues.md#turn-on-issue-filing).
   Changing the address or kind clears the stored credential and pending keys,
   so enter the credential again. Replacing only the credential keeps pending
   keys.
2. For an environment setting, create the container again. `docker compose
   restart` does not read `.env`.

   ```bash
   docker compose up -d flakeradar
   ```

3. Click `Test connection` for a built-in Tracker, or run
   `flakeradar tracker check` for a plugin.
4. Run the CI job of the flaky test again, so that a new report arrives.

For a release binary, set the variable and restart the process.

## Check that it worked

The log has `filed a Tracker issue`, and the dashboard shows the issue link on
the test or job.
