# Notifications do not arrive

## Symptom

No message arrives in Slack or at your webhook URL.

## Confirm

```bash
docker compose logs --since 24h flakeradar | grep -i 'webhook\|Tier changes'
```

For a release binary, search its log for the same words.

| Log text | Cause | Fix |
|---|---|---|
| No line at all | No URL is set, or no test or job changed tier. | See below. |
| `sent a batch of Tier changes` | The endpoint accepted the message. | Look at the endpoint: the Slack channel, or your receiver. |
| `Webhook endpoint rejected the batch`, `status=4xx` | The URL is wrong or revoked, or the format does not fit. | Correct `FLAKERADAR_WEBHOOK_URLS` or `FLAKERADAR_WEBHOOK_FORMAT`. Slack needs `slack`. |
| `Webhook endpoint unreachable` | The server cannot connect to the host. | Check DNS, the firewall and the proxy. |
| `Webhook delivery failed`, `status=5xx` or `429` | The endpoint fails or limits the sender. | Repair the endpoint. |
| `Webhook queue full` | The endpoint was down for a long time. | Repair the endpoint. |

FlakeRadar sends a message only when a test or job becomes flaky, recovers, or
becomes broken. A flaky test that stays flaky sends nothing. See
[Events](../notifications.md#events).

## Steps

1. Correct the value in `.env`. See [Set up](../notifications.md#set-up).
2. Create the container again. `docker compose restart` does not read `.env`.

   ```bash
   docker compose up -d flakeradar
   ```

For a release binary, set the variable and restart the process.

A restart does not send lost messages again. FlakeRadar keeps no message queue
on disk. The dashboard shows the current tier of each test and job. See
[Delivery](../notifications.md#delivery).

## Check that it worked

Wait for the next tier change. The log has `sent a batch of Tier changes`, and
the message arrives.
