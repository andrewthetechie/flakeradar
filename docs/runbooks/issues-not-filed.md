# GitHub issues are not filed

## Symptom

A test or job is flaky in the dashboard, but its repository has no issue.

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
| `Tracker unreachable, skipping issue filing` | The server cannot connect to the Tracker. | Allow outbound HTTPS from the server to that address. |
| `Tracker rate limit; stopping the filing batch` | The Tracker limits the credential. | Wait. A later report starts filing again. |
| `Tracker issue creation failed` | The Tracker refused the issue. The line has the status and the answer. | Read the answer. |

If no line explains it, check in this order:

1. You enabled the Tracker, its credential is readable, and it has no failing
   banner. See [Trackers and Repos](../trackers.md).
2. The Repo uses that Tracker or a default Tracker exists, and its Destination
   is correct.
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
2. For an environment setting, create the container again. `docker compose
   restart` does not read `.env`.

   ```bash
   docker compose up -d flakeradar
   ```

3. Run the CI job of the flaky test again, so that a new report arrives.

For a release binary, set the variable and restart the process.

## Check that it worked

The log has `Tracker issue filed`, and the dashboard shows the issue link on
the test or job.
