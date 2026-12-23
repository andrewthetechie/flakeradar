# The encryption key is lost or changed

The encryption key protects the authenticator secrets of 2FA and the Tracker
credentials.

## Symptom

- At sign-in, a User gets `Authenticator codes cannot be checked on this server. Use a recovery code.`
- Admins see a banner on each page: `2FA secrets cannot be decrypted.`
- Admins see a failing Tracker banner, and `flakeradar_tracker_failing` is 1.
- The server does not start, and the message names `FLAKERADAR_ENCRYPTION_KEY`.

## Confirm

```bash
docker compose logs flakeradar | grep 'stored'
```

The 2FA line has `affected=N`, the number of Users. The Tracker line lists
`id:name` entries. On `/admin/trackers`, an affected credential shows
`unreadable`.

## Get the old key back

Do this when you have the old key, for example in a copy of `.env`.

1. Set `FLAKERADAR_ENCRYPTION_KEY` in `.env` to the old key.
2. Create the container again:

   ```bash
   docker compose up -d flakeradar
   ```

To change to a new key without a new enrollment, set both values, then create
the container again:

```
FLAKERADAR_ENCRYPTION_KEY=<new key>
FLAKERADAR_ENCRYPTION_KEY_PREVIOUS=<old key>
```

With more than one server, follow the order in
[Encryption key](../configuration.md#encryption-key).

## The old key is lost

Users with 2FA must enroll again. Trackers with unreadable credentials need a
new credential.

1. Make a key, and set it as `FLAKERADAR_ENCRYPTION_KEY` in `.env`:

   ```bash
   openssl rand -base64 32
   ```

2. Create the container again:

   ```bash
   docker compose up -d flakeradar
   ```

3. Repair your admin account. The command asks for a new password:

   ```bash
   docker compose run --rm flakeradar admin reset-password admin --clear-2fa
   ```

4. For each other User with 2FA, sign in as an admin, open `/admin/users`, and
   click `Reset 2FA`.
5. Ask each User to turn on 2FA again at `/account`.
6. On `/admin/trackers`, replace each unreadable Tracker credential. Links stay
   on the Tracker.

For a release binary, change `.env` or the environment, restart the process,
and run `./flakeradar admin reset-password admin --clear-2fa`.

## Check that it worked

The admin warnings go away when no unreadable secret or Tracker credential
remains. To check the log also, restart the server and search the new lines:

```bash
docker compose restart flakeradar
sleep 10
docker compose logs --since 30s flakeradar | grep -c 'cannot be read'
```

The command prints `0`.

Keep a copy of the key with your [backup](backup-restore.md).

## Explanation

See [Two-factor authentication](../access-reference.md#two-factor-authentication).
