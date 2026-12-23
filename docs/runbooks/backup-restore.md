# Back up and restore the database

PostgreSQL holds all FlakeRadar data. The `.env` file holds the encryption key,
which is not in the database. Back up both.

## Back up

The server can stay in operation.

```bash
mkdir -p ~/flakeradar-backup
chmod 700 ~/flakeradar-backup
docker compose exec -T db sh -c 'pg_dump -U flakeradar -d "$POSTGRES_DB"' > ~/flakeradar-backup/flakeradar.sql
cp .env ~/flakeradar-backup/env
```

The files hold secrets. Keep them where only you can read them.

For a release binary, use a `pg_dump` with the same major version as your
server, or a newer one:

```bash
pg_dump "$FLAKERADAR_DATABASE_URL" > ~/flakeradar-backup/flakeradar.sql
```

Check the dump. The last lines contain `PostgreSQL database dump complete`.

```bash
tail -n 5 ~/flakeradar-backup/flakeradar.sql
```

## Restore

Use this procedure when data is lost or damaged. It replaces the whole
database. Data that arrived after the backup is lost.

### Docker Compose

1. If you lost `.env`, copy it back first. Docker Compose reads the database
   password from it.

   ```bash
   cp ~/flakeradar-backup/env .env
   ```

2. Stop the server. Start the database and wait until it is ready.

   ```bash
   docker compose stop flakeradar
   docker compose up -d --wait db
   ```

3. Replace the database with an empty one. This command deletes the current
   data, so check the dump first.

   ```bash
   docker compose exec -T db sh -c 'psql -U flakeradar -d postgres -v ON_ERROR_STOP=1 -c "DROP DATABASE IF EXISTS \"$POSTGRES_DB\" WITH (FORCE);" -c "CREATE DATABASE \"$POSTGRES_DB\" OWNER flakeradar;"'
   ```

4. Load the dump.

   ```bash
   docker compose exec -T db sh -c 'psql -U flakeradar -d "$POSTGRES_DB" -q -v ON_ERROR_STOP=1' < ~/flakeradar-backup/flakeradar.sql
   ```

5. Start the server.

   ```bash
   docker compose up -d flakeradar
   ```

### Release binary

Stop FlakeRadar. Create a new, empty database, load the dump into it, and point
FlakeRadar at it. The old database stays as it is. Replace the host and the
user. `psql` asks for the password, so the password stays out of the shell
history:

```bash
psql "postgresql://flakeradar@localhost:5432/postgres" -c 'CREATE DATABASE flakeradar_restored'
psql "postgresql://flakeradar@localhost:5432/flakeradar_restored" -q -v ON_ERROR_STOP=1 -f ~/flakeradar-backup/flakeradar.sql
```

Set `FLAKERADAR_DATABASE_URL` to the new database, then start FlakeRadar. Give
it the same `FLAKERADAR_ENCRYPTION_KEY` as before.

## Check that it worked

```bash
curl -fsS http://127.0.0.1:8000/api/health/ready
```

Then sign in and open the dashboard. Your Repos and Tests are there. Your API
tokens work again, as they were at the time of the backup. A token that you
revoked after the backup is active again, so revoke it again.

The same is true of a password that you changed after the backup, a User you
disabled, and the sessions you ended. All are as they were at the time of
the backup. Change them again.

## Explanation

See [Use an empty database](../deployment.md#use-an-empty-database) and
[Encryption key](../configuration.md#encryption-key).
