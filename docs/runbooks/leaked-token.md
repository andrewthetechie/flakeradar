# An API token leaked

## Symptom

A token secret is in a log, a commit, a chat or another place that other people
can read. A token secret starts with `flkr_`.

## Confirm

On `/admin/tokens`, find the token. Compare the last four characters in the
`Secrets` column with the leaked secret. Note the `token #N` and the
`secret #N`.

## Steps

1. Stop the old secret. Click `Rotate`, choose `No overlap`, and click
   `Rotate`. Copy the new secret. The old secret stops at once. The token keeps
   its name, access level and Scope.

   If no system must use this token again, click `Revoke`, then
   `Revoke token`. Revocation is permanent.
2. Put the new secret in the CI system or script that uses the token.
3. Find what the leaked secret did. Open `/admin/audit`, set `Caller kind` to
   `api_token` and `Caller id` to `N`. Read the `Actions` and `Reads` tabs. See
   [Find the use of a token](../access.md#example-find-the-use-of-a-token).
4. Look for IP addresses and Repos that you do not expect. A `write` token can
   upload reports, link issues, and retry or delete failed reports.
5. Remove the leaked text from the place where you found it.

These steps are the same for Docker Compose and for a release binary.

## Check that it worked

```bash
curl -s -o /dev/null -w '%{http_code}\n' -H "X-API-Key: <the old secret>" http://127.0.0.1:8000/api/reports/summary
```

The answer is `401`. The old secret is dead by the time this check runs, so
typing it here stays harmless. Run this check only after the rotation. The
same command with the new secret answers `200`.

## Explanation

See [API tokens](../access.md#api-tokens) and
[Refused credentials and requests](../access-reference.md#refused-credentials-and-requests).
