# GitHub issues are not filed

## Symptom

A test or job is flaky in the dashboard, but its repository has no issue.

## Confirm

```bash
docker compose logs --since 24h flakeradar | grep 'GitHub'
```

For a release binary, search its log for `GitHub`.

| Log text | Cause | Fix |
|---|---|---|
| No line at all | The server has no token. | Set `FLAKERADAR_GITHUB_TOKEN`. |
| Only `GitHub batch finished` with `linked=0 skipped_repos=0 stopped=None` | No test or job passed the [filing gate](../github-issues.md#filing-gate). | Do the checks below. |
| `GitHub issue creation skipped for this Repo`, `status=401` | The token is wrong or expired. | Make a new token. |
| The same text, `status=403`, `404` or `410` | The token has no `Issues: write` permission for the Repo, the Repo name is wrong, or issues are off. | Correct the token or the repository. |
| `GitHub unreachable, skipping issue filing` | The server cannot connect to `api.github.com`. | Allow outbound HTTPS from the server. |
| `GitHub rate limit; stopping the filing batch` | GitHub limits the token. | Wait. A later report starts filing again. |
| `GitHub issue creation failed` | GitHub refused the issue. The line has the status and the answer. | Read the answer. |
| `Tracker issue creation skipped for this Repo` with `Forgejo answered 404` (a Forgejo Tracker) | Issues are off in the repository, or the account of the token cannot see it. | Turn issues on in the repository, or give the account of the token access to it. |

If no line explains it, check in this order:

1. `FLAKERADAR_GITHUB_TOKEN` is set, and the server started after you set it.
2. The score is at least `FLAKERADAR_GITHUB_ISSUE_MIN_SCORE`, and the other
   minimums are met. With the default minimums a `suspect` test gets no
   issue; the gate reads the score, not the tier.
3. Nobody acknowledged the test or job.
4. The test or job has no issue link already.
5. A new report arrived for it. FlakeRadar files issues only after it processes
   a report.

## Steps

1. Correct the value in `.env`. See
   [Turn on issue filing](../github-issues.md#turn-on-issue-filing).
2. Create the container again. `docker compose restart` does not read `.env`.

   ```bash
   docker compose up -d flakeradar
   ```

3. Run the CI job of the flaky test again, so that a new report arrives.

For a release binary, set the variable and restart the process.

## Check that it worked

The log has `filed a GitHub issue`, and the dashboard shows the issue link on
the test or job.
