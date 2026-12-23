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
| `"database":false` | The server cannot reach PostgreSQL. |
| `"processor_leader":false` | No process processes reports. A short time during a restart is normal. |
| `oldest_pending_age_seconds` increases between two calls | The processor does not complete reports. |

Then read the processor's log lines:

```bash
docker compose logs --since 15m flakeradar | grep -E 'worker\.|Report worker|ERROR'
```

## Steps

1. If the answer is `"database":false`, repair the database first. See
   [The database is not reachable](server-does-not-start.md#the-database-is-not-reachable).
   The server connects again without a restart.
2. Restart the server. Pending reports are in the database, so a restart loses
   none of them.

   ```bash
   docker compose restart flakeradar
   ```

3. If `processor_leader` stays `false`, another process holds the processor
   lock. Find it:

   ```bash
   docker compose exec db sh -c 'psql -U flakeradar -d "$POSTGRES_DB" -c "SELECT a.pid, a.client_addr, a.backend_start, a.state FROM pg_locks l JOIN pg_stat_activity a USING (pid) WHERE l.locktype = '\''advisory'\'' AND l.granted;"'
   ```

   With more than one replica, one of them holds the lock. That replica is the
   one whose logs matter.
4. If the holder is a server that no longer runs, end its database session.
   Replace `PID` with the number from step 3:

   ```bash
   docker compose exec db sh -c 'psql -U flakeradar -d "$POSTGRES_DB" -c "SELECT pg_terminate_backend(PID);"'
   ```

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
