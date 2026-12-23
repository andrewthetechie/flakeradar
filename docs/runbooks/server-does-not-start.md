# The server does not start

## Symptom

The browser cannot connect. With Docker Compose, the `flakeradar` container
restarts again and again. A release binary exits with status 1.

## Confirm

```bash
docker compose ps
docker compose logs --tail 20 flakeradar
```

The server writes an `ERROR` line with `flakeradar exited with a failure`. The
lines after `Caused by:` give the cause:

```text
ERROR flakeradar: flakeradar exited with a failure error=reading the settings

Caused by:
    FLAKERADAR_SCORE_WINDOW: expected 1 or more, got '0'
```

For a release binary, run it in a terminal to see the same lines.

## Fix

Find your message. Each variable is in `.env`.

| Message contains | Cause | Fix |
|---|---|---|
| `FLAKERADAR_<NAME>: expected` | A setting has a value that FlakeRadar cannot use. The line shows the value. | Correct or remove the variable. See [Settings](../configuration.md#settings). |
| `must be 32 bytes in base64` | The encryption key has the wrong form. | Restore the key from your copy. See [The encryption key is lost or changed](encryption-key.md). |
| `_FILE, not both` | A key variable and its `_FILE` form are both set. | Remove one of them. |
| `reading the file FLAKERADAR_ENCRYPTION_KEY` | The server cannot read the key file. | Correct the path or the file permissions. |
| `is not a FLAKERADAR_* assignment` | A line of `.env` is not `KEY=value`. The message gives the line number. | Correct that line. |
| `must be a PostgreSQL URL` or `is not a URL` | `FLAKERADAR_DATABASE_URL` is wrong. | Use `postgresql://user:pass@host:5432/db`. |
| `connecting to the database` | PostgreSQL is down, or the address or password is wrong. | See [The database is not reachable](#the-database-is-not-reachable). |
| `this database was not created by FlakeRadar` | The database holds another application's tables. | Point `FLAKERADAR_DATABASE_URL` at an empty database. |
| `Migration file of version '...' is missing` | A newer version of FlakeRadar migrated this database. | Run that version or a newer one. To go back to the older version, [restore a backup](backup-restore.md) that you made before the upgrade. |
| `binding` | Another process uses the port. A release binary only. With Docker Compose a taken host port stops the container before this log line. | Stop that process, or set `FLAKERADAR_PORT`. With Docker Compose, change the host side of `ports` in `docker-compose.yml` instead, for example `127.0.0.1:8001:8000`. Use the new address in the commands of these runbooks. |

After you change `.env`, create the container again. `docker compose restart`
does not read the new values.

```bash
docker compose up -d flakeradar
```

For a release binary, start it again.

### The database is not reachable

```bash
docker compose ps db
docker compose logs --tail 20 db
```

If `db` is not `healthy`, start it:

```bash
docker compose up -d db
```

If the log of `flakeradar` says `password authentication failed`, the value of
`POSTGRES_PASSWORD` in `.env` differs from the password in the database volume.
PostgreSQL reads `POSTGRES_PASSWORD` only when it creates the volume. Set the
password in the database to the value from `.env`. Replace `NEW_PASSWORD`, and
use only letters and digits:

```bash
docker compose exec db psql -U flakeradar -d postgres -c "ALTER USER flakeradar PASSWORD 'NEW_PASSWORD';"
docker compose up -d --force-recreate flakeradar
```

For your own PostgreSQL server, test the URL with `psql "$FLAKERADAR_DATABASE_URL" -c 'SELECT 1'`.

## Check that it worked

```bash
curl -fsS http://127.0.0.1:8000/api/health/ready
```

The answer has `"database":true` and `"processor_leader":true`.
