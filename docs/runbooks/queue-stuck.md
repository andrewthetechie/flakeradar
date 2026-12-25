# Reports stay pending

## Symptom

CI uploads answer `202`, but the dashboard does not change. The
`FlakeRadarQueueStuck` alert from [Monitoring](../monitoring.md#metrics) fires.

## Confirm

This request needs no token:

```bash
curl -sS http://127.0.0.1:8000/api/health/ready
```

| Answer | Meaning |
|---|---|
| `"database":false`, status `503` | The server cannot reach PostgreSQL. |
| `"processor_leader":false` | No process holds the processor lock. A short time during a restart is normal. |
| `pending_reports` above 0, and `oldest_pending_age_seconds` increases between two calls | No report gets processed. `processor_leader` can be `true`, because another database session can hold the lock. |

Then read the processor's log lines:

```bash
docker compose logs --since 15m flakeradar | grep -E 'worker|ERROR'
```

A database session whose application name is not `flakeradar` can hold the
processor lock. After 60 seconds, the log holds one warning with the message `a
database session that is not FlakeRadar holds the Report processor lock`. The
log holds one `the Report processor lock outage ended` message when the outage
ends. Another FlakeRadar replica holding the lock is a working leader and does
not log the warning. A 0.5 server sets no application name, so a 0.6 standby
names a 0.5 leader in this warning. Stop every 0.5 server before you start 0.6.
See [Upgrading to 0.6](../upgrading-to-0.6.md).

A processing transaction that holds the transaction processing lock makes the
leader wait. Once per such outage, the log holds one warning with the message
`another Report-processing transaction holds the processing lock. This leader
waits`.

## Steps

1. If the answer is `"database":false`, repair the database first. See
   [The database is not reachable](server-does-not-start.md#the-database-is-not-reachable).
   The server connects again without a restart.
2. Restart the server. Pending reports are in the database, so a restart loses
   none of them. With more than one replica, restart each one.

   ```bash
   docker compose restart flakeradar
   ```

3. If reports stay pending, or the log names a session that is not FlakeRadar,
   find the database sessions that hold the processor lock (`726300002`) or the
   processing transaction lock (`726300005`):

   ```bash
   docker compose exec db sh -c 'psql -U flakeradar -d "$POSTGRES_DB" -c "SELECT a.pid, a.client_addr, a.backend_start, a.state, l.objid AS lock_key FROM pg_locks l JOIN pg_stat_activity a USING (pid) WHERE l.locktype = '\''advisory'\'' AND l.objid IN (726300002, 726300005) AND l.objsubid = 1 AND l.granted ORDER BY l.objid, a.pid;"'
   ```

4. Compare `backend_start`, which is in UTC, with the time of your restart. A
   session that is older than the restart does not belong to the new server.
   End it. Replace `PID` with the number from step 3:

   ```bash
   docker compose exec db sh -c 'psql -U flakeradar -d "$POSTGRES_DB" -c "SELECT pg_terminate_backend(PID);"'
   ```

5. A session with `lock_key` `726300005` holds an open Report-processing
   transaction. If the queue stays stuck and that session is `idle in
   transaction` or started before the restart, end it with the same command.
   Its transaction rolls back, the lock is released, and the pending Report is
   processed on a later poll. Do not end a session that is actively processing
   a Report from a working leader.

For a release binary, restart the process with your service manager. Run the
SQL with `psql "$FLAKERADAR_DATABASE_URL" -c '...'`.

## Check that it worked

Run the request from [Confirm](#confirm) again. `processor_leader` is `true`,
and `pending_reports` decreases to 0.

Reports that the processor could not process have the status `failed`. See
[Reports are refused or fail](failed-reports.md).

## Explanation

Only one process processes reports. See
[More than one replica](../deployment.md#more-than-one-replica).
