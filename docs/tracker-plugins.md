# Tracker plugins

A Tracker of kind `plugin` connects FlakeRadar to an issue system through a
small HTTP service. The plugin holds the credential for that system, such as a
Jira API token or a Linear key. FlakeRadar holds only the shared Bearer token
that it sends to the plugin. The plugin implements the Tracker plugin API v1.

The contract is in [tracker-plugin-v1.openapi.json](tracker-plugin-v1.openapi.json).
The site also serves the rendered
<a href="../../reference/tracker-plugin.html">Tracker plugin API reference</a>.
For a step-by-step guide, see [Write a Tracker plugin](tracker-plugin-guide.md).
For Jira and Linear details, see
[Map a plugin to Jira or Linear](tracker-plugin-jira-linear.md).

## Versioning

The major version is the `/v1` path prefix. `Describe.contract_version` is
`1.0` and matches `1` or `1.<minor>`. Additive fields and operations keep the
major version. An incompatible change needs `/v2`.

## Authentication and transport

Every request carries `Authorization: Bearer <token>`, the Tracker credential
an admin saved in FlakeRadar. The plugin must check it and answer `401` Problem
Details for a wrong token. Never include a token in an error body or a log line.

FlakeRadar gives each call 15 seconds and reads at most 2 MiB of response body.
Writes never follow a redirect. Reads follow a same-origin redirect with the
token and stop at a cross-origin redirect.

## Operations

All requests and responses are JSON. IDs, Destinations and labels are JSON
strings, never URL path segments.

| Method and path | Request | Success |
|---|---|---|
| `GET /v1/describe` | none | `200` with `name`, `contract_version`, `max_state_batch`, `max_body_chars`. Also the connection check. |
| `POST /v1/issues` | `Idempotency-Key` header and `{destination, title, body, label}` | `201` with `Issue`. |
| `POST /v1/issues/comment` | `Idempotency-Key` header and `{destination, id, body}` | `204`. |
| `POST /v1/issues/close` | `{destination, id, reason}` | `204`. `reason` is `completed`, `declined` or `none`. |
| `POST /v1/issues/reopen` | `{destination, id}` | `204`. |
| `POST /v1/issues/find` | `{destination, key}` or `{destination, url}` | `200` with `Issue`. |
| `POST /v1/issues/states` | `{"issues": [{"destination", "id"}]}` | `200` with `{"results": [...]}` in request order. |

`title` is plain text of 1 to 512 printable characters. `body` is Markdown of
1 to 65536 characters. FlakeRadar shortens each issue body and each comment to
the plugin's `max_body_chars` before it sends it. `label` is 1 to 100 printable
characters.
A `close` on an already closed issue succeeds and keeps its existing reason. A
`reopen` on an open issue succeeds.

`find` needs exactly one of `key` and `url`. A missing issue, or an issue
outside the Destination, answers `404` Problem Details.

## Issue object and states

An `Issue` has `id`, `key`, `url`, `state` and `close_reason`. `status_name` is
optional display text.

- `id` is the stable identity in the plugin's system. It does not change when
  the issue moves.
- `key` and `url` are for display and links. They may change on a move.
- `state` is `open` or `closed`.
- `close_reason` is `completed`, `declined` or `none`. An open issue must have
  `none`. A closed issue with `none` re-arms filing like `completed`.

Each state result has one `outcome`:

- `found`: carries the `issue`.
- `not_found`: the issue is gone. It carries neither `issue` nor `moved_to`.
- `moved`: carries `moved_to` and an `issue` when the new Destination is
  readable. `issue` is `null` when it is not readable.

A plugin that cannot tell answers with an error instead of a guessed state.

Only a `not_found` result re-arms a link. An error answer to `POST
/v1/issues/states` or to `GET /v1/describe` keeps every link, also a `404` or a
`410`. The Tracker shows the error. FlakeRadar trusts a `not_found` result
without a second proof, so a plugin that answers `not_found` for every item
re-arms up to `max_state_batch` links in one call.

## Limits

`Describe` reports:

- `max_state_batch`: 1 to 1000. FlakeRadar splits a state read into calls of at
  most this many items.
- `max_body_chars`: 1 to 65536. FlakeRadar shortens issue bodies and comments
  to this many Unicode code points.

An issue-state sync pass sends the due links in calls of up to `max_state_batch`
items, one `POST /v1/issues/states` request per call.

A request body longer than `max_body_chars` answers `413`. A request that breaks
the schema or another limit answers `400` or `422`.

## Idempotency

`Create issue` and `Comment` require an `Idempotency-Key` header of 1 to 200
URL-safe characters. The operation and the key value scope the key.

A repeated key returns the first accepted 2xx result with the same status and
body and performs no second write. This holds even when the Destination, title
or body is different now. FlakeRadar sends a new key when the Destination
changes. While the first request with a key is still running, return `409`
Conflict with `Retry-After`. A `409` is retryable.

Keep the accepted result while the issue or comment exists and for at least 24
hours after the first accepted answer. FlakeRadar stores each pending key before
its call. It reuses the key after a lost answer or a restart. It keeps the key
after a timeout, transport failure, `429`, 5xx, `409`, `401` or `403`. It clears
the key after an accepted result or another 4xx refusal. An admin change to the
Tracker address or kind clears its pending keys. FlakeRadar never logs a key.

## Errors

Every error is an RFC 9457 Problem Details document with
`Content-Type: application/problem+json`. It carries `type`, `title` and the
`status` matching the HTTP status. `detail` and `instance` are optional.
`detail` must not contain the credential.

Common statuses:

- `400`, `413`, `422`: a malformed, oversized or invalid request.
- `401`: the Bearer token is wrong or missing.
- `403`: the token cannot use the Destination.
- `404`: the issue or Destination does not exist.
- `409`: a create or comment with this key is still running. Retry after
  `Retry-After`.
- `410`: the issue is gone.
- `429`: rate limited. Retry after `Retry-After` seconds.
- `5xx`: temporary server failure. FlakeRadar records the Tracker error and
  continues the batch, as it does for the three forge kinds. For `Create issue`
  and `Comment`, it keeps the `Idempotency-Key`, so a later Report retries the
  same write without a duplicate.

`Retry-After` is a non-negative number of seconds. A `429` stops the batch for
that Tracker. A `5xx` or an idempotency `409` costs only the failed call, and
FlakeRadar tries that row again on a later Report. Any other non-2xx answer is
permanent. A malformed 2xx body or a result that breaks the schema is an
error, not a guessed state.
