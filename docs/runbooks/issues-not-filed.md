# Issues are not filed

## Symptom

A test or job is flaky in the dashboard, but no issue appears in its issue
system.

## Confirm

```bash
docker compose logs --since 24h flakeradar | grep 'Tracker'
```

For a release binary, search its log for `Tracker`.

| Log text | Cause | Fix |
|---|---|---|
| No line at all | No Tracker is ready for the Repo, or no test or job passed the [filing gate](../github-issues.md#filing-gate). | Use the list below. |
| Only `Tracker batch finished` with `linked=0 skipped_repos=0 stopped=None` | No candidate passed the filing gate. | Use the list below. |
| `Tracker issue creation skipped for this Repo`, `status=401` | The Tracker credential is wrong or expired. | Enter a new credential on `/admin/trackers`. |
| The same text with `status=403`, `404` or `410` | The credential lacks permission, the address or Destination is wrong, or the Destination has issues turned off. | Fix the Tracker address, Destination or credential. |
| `Tracker unreachable, skipping issue filing` | FlakeRadar cannot connect to the Tracker address. | Allow the connection, or start the plugin service. |
| `Tracker rate limit; stopping the filing batch` | The Tracker returned `429`. | Wait. A later report starts filing again. |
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

1. The Tracker must be enabled and have a usable credential. Without
   `FLAKERADAR_ENCRYPTION_KEY`, no credential can be saved. If the stored
   credential cannot be decrypted, enter it again.
2. The Repo uses a Tracker. A Repo with no choice uses the default Tracker. A
   plugin Tracker also needs a Destination from the Repo or the Tracker's
   default.
3. The score and the other filing minimums are met. With the default minimums a
   `suspect` test gets no issue. The gate reads the score, not the tier.
4. Nobody acknowledged the test or job.
5. The test or job has no live issue link already.
6. A new report arrived for it. FlakeRadar files issues only after it processes
   a report.

## Steps

1. Open `/admin/trackers` and fix the Tracker. Changing the address or kind
   clears the stored credential and pending keys, so enter the credential
   again. Replacing only the credential keeps pending keys.
2. Open `/admin/repos` and assign the Repo to a Tracker. Give a plugin Repo a
   Destination when the Tracker has no default Destination.
3. Click `Test connection` for a built-in Tracker, or run
   `flakeradar tracker check` for a plugin.
4. Run the CI job of the flaky test again, so that a new report arrives.

## Check that it worked

The log has `filed a Tracker issue`, and the dashboard shows the issue link on
the test or job.
