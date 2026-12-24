# Runbooks

A runbook repairs one failure. Find your symptom in the table.

| Symptom | Runbook |
|---|---|
| The server stops at start-up, or the container restarts again and again. | [The server does not start](server-does-not-start.md) |
| Uploads are accepted, but the dashboard does not change. | [Reports stay pending](queue-stuck.md) |
| An upload is refused, or the dashboard shows failed reports. | [Reports are refused or fail](failed-reports.md) |
| An API token is in a log, a commit or a chat. | [An API token leaked](leaked-token.md) |
| A sign-in link is in a log, a commit or a chat. | [A sign-in link leaked](leaked-link.md) |
| The provider button is missing, or a provider sign-in is refused. | [Nobody can sign in through the provider](nobody-can-sign-in-through-the-provider.md) |
| Authenticator codes are refused, or the server cannot read 2FA secrets. | [The encryption key is lost or changed](encryption-key.md) |
| A flaky test or job has no issue on its Tracker. | [Issues are not filed](issues-not-filed.md) |
| No message arrives in Slack or at your webhook. | [Notifications do not arrive](webhooks-not-delivered.md) |
| You must protect the data, or get it back. | [Back up and restore the database](backup-restore.md) |
| An admin lost the password or the authenticator. | [Recover a lost admin password or 2FA](../access.md#recover-a-lost-admin-password-or-2fa) |
| An upgrade from 0.4 to 0.5 failed. | [If something goes wrong](../upgrading-to-0.5.md#if-something-goes-wrong) |
| An upgrade from 0.5 to 0.6 failed, or start-up says `is a removed setting`. | [Upgrading to 0.6](../upgrading-to-0.6.md) |

## Before you start

Run `docker compose` commands in the directory that holds `docker-compose.yml`
and `.env`. The commands call the server at `http://127.0.0.1:8000`. Change the
address if your server listens elsewhere.

For a release binary, each runbook says what changes. Read the server log where
your service manager keeps the standard output of the process.
