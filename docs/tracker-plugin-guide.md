# Write a Tracker plugin

Use a plugin Tracker when your issue system is not a built-in Tracker. The
plugin is an HTTP service that implements the
[Tracker plugin API v1](tracker-plugins.md). It holds the credential for the
issue system. FlakeRadar stores only the shared Bearer token that it sends to
the plugin.

## Run the Python sample

The repository has a standard-library Python sample in
`samples/tracker-plugin/python/`. It keeps issues, comments and idempotency
records in memory. Use it to try the contract and the check command. A real
plugin needs durable storage for issues and keys.

```bash
PLUGIN_TOKEN='a-secret-token' python3 samples/tracker-plugin/python/plugin.py --port 8081
```

In another terminal, run the contract check. It creates real issues in the
named Destination and leaves them open.

```bash
printf '%s\n' 'a-secret-token' | \
  flakeradar tracker check http://127.0.0.1:8081 --destination QA
```

The command prints the plugin name, each passed step and final `PASS` or
`FAILED` text. It exits `0` when all steps pass, `1` for a contract or network
failure, and `2` for bad input. It reads the token from a prompt or the first
line of standard input. It never takes a token as an argument or an
environment variable. Run the sample unit tests with:

```bash
python3 -m unittest discover -s samples/tracker-plugin/python -v
```

## What the check runs

`flakeradar tracker check <url> --destination <destination>` calls the plugin
in order and stops at the first failure:

1. `describe`: name, contract version and limits.
2. `describe auth`: a wrong Bearer token must return `401` Problem Details.
3. `create issue`, then `create issue idempotency`: the same key with a
   different title and body must return the first issue.
4. `find by key` and `find by URL`: both must return that issue.
5. `read states`: the created issue is `found`, and an unknown ID is
   `not_found` when the batch limit is at least 2.
6. `comment`, then `comment idempotency`: both return `204`.
7. `comment body limit`: a comment body over `max_body_chars` must return `413`
   Problem Details.
8. `close completed`, its idempotent repeat, `reopen` and its idempotent repeat.
9. `close declined`, `close none`, and the matching state reads and reopens.
10. `find missing issue`: an unknown key must return `404` Problem Details.

The check needs `--destination` because it creates an issue. It has no delete
step, so the created issue stays open. Read the notice it prints before it sends
any request.

## Implement the plugin

1. Serve every path under `/v1` as JSON. Require
   `Authorization: Bearer <token>` on every request. Compare the token without
   leaking its length or timing, and answer `401` Problem Details when it is
   wrong.
2. Implement `GET /v1/describe`. Return a short display name, contract version
   `1.0`, `max_state_batch` from 1 to 1000 and `max_body_chars` from 1 to 65536.
   FlakeRadar caches this answer for one work batch (one Report), so each plugin
   Tracker gets one `describe` call per batch.
3. Reject a request body that breaks the schema or a limit. Answer a `body`
   over `max_body_chars` with `413`. Answer another broken field with `400` or
   `422`. Use `application/problem+json` with `type`, `title` and the matching
   `status`. Do not return an HTML error page.
4. Map your Destination to the place issues live, such as a Jira project key
   or a Linear team key. Apply the Tracker issue label, or create it in that
   system when it is missing.
5. Return a stable `id` that survives a move, and a display `key` and `url`.
   Map open, completed, declined and no-reason closed states to the contract.
6. Keep a durable record for each `(operation, Idempotency-Key)`. Store the
   first accepted 2xx answer before you return it. Return that same answer for
   a repeated key, even when the new Destination, body or title differs.
   FlakeRadar sends a new key when the Destination changes. Return `409` with
   `Retry-After` while the first request is still running. Keep the record
   while the issue or comment exists and for at least 24 hours after the first
   accepted answer. Never log a key.
7. Use a single stable state for `not_found` only when the issue is gone. If
   the token lost access or the system cannot tell, return an error instead.
   FlakeRadar keeps the link after an error answer.
   Report `moved` with `moved_to` and the issue when the new place is readable.

The [contract page](tracker-plugins.md) defines every request, response,
limit, error and idempotency rule. The exact schemas are in
[tracker-plugin-v1.openapi.json](tracker-plugin-v1.openapi.json) and the
<a href="../../reference/tracker-plugin.html">rendered reference</a>. For
system-specific details, see
[Map a plugin to Jira or Linear](tracker-plugin-jira-linear.md).

## What a Jira or Linear plugin author would miss

- Ignore request fields that you do not know. The contract adds fields and
  operations without a major version, and FlakeRadar ignores unknown response
  fields.
- The `url` in `/v1/issues/find` comes from a FlakeRadar API caller. Parse it
  and compare it. Never send a request to it.
- A key that you do not know is a new request. A crash can still make a
  duplicate between the upstream create and your durable record. To close that
  window, tag the issue with the key when you create it. Use a Jira issue
  property, a Linear label or a line in the description. Look for the tag
  before you create.
- Serve the configured address directly. A write that answers `3xx` fails and
  FlakeRadar retries it with the same key.
- Accept request bodies of at least 1 MiB. A 65536-code-point body is up to
  393 KiB after JSON escaping, and a 1000-item states batch is about 520 KiB.

## Add the Tracker in FlakeRadar

1. Open `/admin/trackers` and click `Create Tracker`.
2. Set `Kind` to `plugin`, then set `Name` and `Address`. The address is the
   final HTTP or HTTPS base URL, with no query, fragment, username or password.
   An `http://` address sends the Bearer token and the issue text without
   encryption. Use `https://` unless the plugin runs on a network you trust.
   FlakeRadar accepts a private or loopback host because only an admin sets the
   address.
3. Set the issue label. A plugin does not use the declined label because it
   reports `declined` itself.
4. Set an optional `Default Destination`. Assign Repos to this Tracker on
   `/admin/repos` and give each Repo a Destination when the Tracker has no
   default. A plugin Tracker without a Destination files nothing, and the Repo
   assignment answers `422`.
5. Save the Tracker, then open it and set its credential to the shared Bearer
   token that you configured in the plugin. The Jira or Linear credential stays
   in the plugin and never enters FlakeRadar.
6. Click `Test connection`. FlakeRadar calls `/v1/describe` and also checks
   that a wrong token answers `401`. It reports `Connected to <name>
   (contract <version>)`. Without a stored token the test answers `409`.

Changing a Tracker address or kind clears its stored credential and its
pending write keys. Replacing only the credential keeps pending keys.

## Troubleshooting

- Run `flakeradar tracker check <url> --destination <destination>` to find a
  contract failure. The failed step names the missing or wrong answer.
- Use `Test connection` on the Trackers page for a quick `describe` check and
  a wrong-token check.
- If a Repository's test or job has no issue, check the Tracker assignment,
  the Repo Destination, the Tracker health and the server log. A plugin Tracker
  without a Destination files nothing.
- Read [Issues are not filed](runbooks/issues-not-filed.md) for the log rows
  and repair steps. FlakeRadar logs `filed a Tracker issue` for a filing and
  `Tracker issue creation failed` with the status and Problem detail for a
  refusal. It never logs a Tracker token or a pending key.
