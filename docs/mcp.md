# MCP server for agents

FlakeRadar has an [MCP](https://modelcontextprotocol.io) server. AI agents can
use it to get the worst flaky tests in a repo. Each test comes with the data
that an agent needs to find and fix it. Agents can also link the issues that
they file.

The server uses the streamable HTTP transport. The endpoint accepts JSON-RPC
`POST` requests. It is not a web page. Its tools only read, except
`link_issue` and `unlink_issue`, which link an issue to a test or job.
See [Issues filed elsewhere](github-issues.md#issues-filed-elsewhere).

## Endpoint

```
https://<your-host>/mcp/
```

Include the trailing slash. The MCP app is mounted at `/mcp`, and `/mcp/` is
the endpoint. A request to `/mcp` without the slash does not get to the MCP
server.

## Sign-in

An MCP client signs in as a FlakeRadar user. You copy no token. Give the client
the `/mcp/` URL. When your browser opens, log in to FlakeRadar and approve the
client. A federated User signs in through the identity provider on the same
login page. The client then holds short-lived tokens.

`Approve` and `Deny` stay disabled until the page has had focus for one second.
The page must also see a pointer move or a key press. When the client can ask
for write access, `Read only` is selected first. Choose `Full access` to let
the client write.

`/mcp/` does not accept `FLAKERADAR_API_TOKEN` or the API tokens from the admin
page. Those tokens are for CI and scripts.

### Requirements

- Set [`FLAKERADAR_PUBLIC_URL`](configuration.md) to the URL that clients use.
  Use an `https://` URL, or `http://` on `localhost`, `127.0.0.1` or `[::1]`.
  The URL must have no path. Without it, the sign-in endpoints answer `404` and
  `/mcp/` refuses every request.
- Each person needs a FlakeRadar user account.

### What a client can do

A client acts for the user who approved it, and sees the repos that user sees.
It can link and unlink issues only if that user can write and the approval was
not read-only. It can never administer. FlakeRadar reads the user's access again
on each request, so a change applies at once. A user who must change their
password gets `403` until they change it.

Your account page lists the connected clients, and you can disconnect each one.
These actions end a sign-in:

- You disconnect the client.
- The user turns on 2FA or changes the password.
- An admin disables or deletes the user.
- An admin, or `flakeradar admin reset-password --clear-2fa`, resets the user's
  2FA.
- A federated user reaches the provider-login age
  (`FLAKERADAR_OIDC_LOGIN_MAX_AGE_HOURS`, default 24 hours, from 1 to 168). MCP
  requests stop until the user signs in through the provider again. A refresh
  answers `400` with `invalid_grant` and `Sign in through the identity provider
  again`. The connected client works again after that sign-in.

A client must also sign in again after 30 days without use, or after
`FLAKERADAR_PUBLIC_URL` changes.

The Audit log records each approval and disconnection. Each entry for a client's
action names the client. Turning on 2FA, a password change or reset, a disable, a
delete and a 2FA reset record the number of ended sign-ins in `mcp_grants_ended`.

Ending a session does not disconnect a client. If someone else used your
session, check the connected clients on your account page too.

The Audit log also records refused token requests (`mcp.token`) and refused
access tokens (`read.mcp`). An access token that only expired is normal and
gets no entry. A `get_test` or `get_job` by id outside the Scope writes one
`read.mcp` entry with the Repo and target after the tool answers. One entry
covers an address and a reason for one minute. Its `suppressed` field counts
the further refusals, including background work that was dropped.

## Connect an MCP client

Use the URL `https://<your-host>/mcp/` and the streamable HTTP transport. Do not
set an `Authorization` header, because a client that has one does not sign in.
If an earlier release gave you that header, remove it from the configuration.

### Claude Code

```bash
claude mcp add --transport http flakeradar https://flakeradar.example.com/mcp/
claude mcp login flakeradar
```

You can also run `/mcp` in a session, select `flakeradar` and follow the
instructions in the browser.

### Codex

```bash
codex mcp add flakeradar --url https://flakeradar.example.com/mcp/
codex mcp login flakeradar
```

The same server in `~/.codex/config.toml`:

```toml
[mcp_servers.flakeradar]
url = "https://flakeradar.example.com/mcp/"
```

### Cursor

Add the server to `~/.cursor/mcp.json`, or to `.cursor/mcp.json` in a project:

```json
{
  "mcpServers": {
    "flakeradar": { "url": "https://flakeradar.example.com/mcp/" }
  }
}
```

Cursor registers itself with FlakeRadar through dynamic client registration.
When Cursor asks you to sign in to `flakeradar`, follow the instructions in the
browser.

### VS Code

Run **MCP: Add Server** and choose HTTP, or put this in `.vscode/mcp.json`:

```json
{
  "servers": {
    "flakeradar": { "type": "http", "url": "https://flakeradar.example.com/mcp/" }
  }
}
```

VS Code opens a browser on the first connection.

### Other clients

FlakeRadar implements the MCP authorization specification of 2026-07-28, so a
client finds each sign-in endpoint from the `/mcp/` URL. A client must meet
these conditions:

- It identifies itself with a
  [Client ID Metadata Document](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization)
  or with dynamic client registration.
- It is a public client that uses PKCE `S256`.
- Its redirect URI is `https`, `http` on the loopback host (any port),
  `cursor://`, or a private scheme with a dot in it.

## Running it safely

- In production, always use HTTPS.
- To read a client's metadata document, FlakeRadar sends a request to a URL that
  the client names. It reads names through the system's resolver configuration
  and hosts file. It connects only to public addresses, follows no redirect and
  reads at most 64 KiB. It uses no proxy. If outbound traffic must go through a
  proxy, these clients cannot use their metadata documents. Set
  `FLAKERADAR_OAUTH_CLIENT_METADATA=false` to stop these requests.
- Anyone who can reach the server can register a client. A registration needs
  `Content-Type: application/json` and gives no access until a user approves it.
  FlakeRadar deletes an unused registration after 24 hours, and an approved one
  30 days after its last use.
- FlakeRadar limits registrations. One address can register 10 clients at
  once, then 1 each minute. One IPv6 /48 can register 20 at once, then 1 each
  30 seconds. All addresses together can register 100 at once, then 1 each
  6 seconds.
- FlakeRadar reads a metadata document from port 443 only. It runs at most 8
  fetches at once. One user can start 5 fetches at once, then 1 each 10 seconds.
  The server cancels a lookup that does not answer at the 5-second deadline,
  so it holds no fetch slot after that.
- FlakeRadar keeps at most 1,000 unused registrations. When all of them are
  less than one hour old, registration answers `503` with `Retry-After`. Clients
  that use a metadata document do not register, so a flood does not stop them.
- One sign-in can renew its token 30 times an hour and 200 times a day. Over
  that, the server answers `429` with `Retry-After`.
- A client that uses a refresh token a second time loses its sign-in. The one
  exception is the 10 seconds after the first use, when the second request is
  only refused.
- The client chooses the name on the approval page. Check the redirect address
  too.
- Behind a reverse proxy, set `FLAKERADAR_TRUSTED_PROXIES` to the proxy peer.
  With Docker Compose on the host, use the Compose bridge gateway: `172.18.0.1`
  on a host with only the default Docker network. Without the right value, all
  clients share one registration limit and one Audit log `ip`.

## Tools

| Tool | Returns |
|---|---|
| `list_repos` | All repos, with their projects. |
| `list_projects(repo)` | The projects of one repo. |
| `top_flaky_tests(repo, project?, limit=20, include_suspect=true, file?, category?, new_within_days?, sort?)` | The worst tests first. `category` (network, environment, timing, assertion or other) filters by likely cause. `new_within_days=N` (1 to 90) lists only what became flaky in the last N days. `sort` is `score` (the default), `last_seen`, `proven` or `impact`, which lists the tests that broke the most CI runs first. |
| `search_tests(repo, query, project?, limit=20)` | Tests whose name, classname or file contains `query`. |
| `get_test(test_id \| repo+project+name[+classname], executions_limit=20)` | The location and source permalink on the Repo's Forge when known, the last failing commit, the latest failure message and traceback (4 KB maximum), recent executions, and up to 30 days of score history. |
| `top_flaky_jobs(repo, limit=20, include_suspect=true, new_within_days?, sort?)` | The worst CI jobs first. Scores count only unexplained failures. `new_within_days=N` (1 to 90) lists only what became flaky in the last N days. `sort` is `score` (the default), `last_seen`, `proven` or `impact`, which lists the jobs that broke the most CI runs first. |
| `search_jobs(repo, query, limit=20)` | Jobs whose name or pipeline contains `query`. |
| `get_job(job_id \| repo+name[+pipeline], executions_limit=20)` | Unexplained and explained failures, recent executions with the tests that explain them, and up to 30 days of score history. |
| `ci_run_failures(repo, ci_run_id, ci_run_attempt?)` | The failing tests of one CI run attempt (the latest by default) with their current tier and score, its failed jobs (explained or unexplained), and its report counts. |
| `link_issue(key \| url, test_id \| job_id, replace=false)` | Writes. Links an issue by its key (such as `#12`) or URL on the Repo's Tracker, in the Repo itself or in its Destination, so FlakeRadar shows it and files no issue of its own. A credentialled Tracker reads the issue first; when the Tracker cannot answer, the call fails and stores nothing. A different linked issue is an error unless `replace` is true. Returns the test or job. |
| `unlink_issue(test_id \| job_id)` | Writes. Removes the issue link of a test or job. Returns the test or job. |
| `get_settings` | This instance's scoring, filing and digest settings, with no arguments: the eight scoring keys `flake_threshold`, `recover_threshold`, `score_window`, `score_decay`, `broken_streak`, `new_test_days`, `infra_fail_share` and `infra_min_tests`; the filing gates shared by every Tracker under `filing`, namely `min_score`, `min_proven_flakes`, `min_failures`, `fixed_streak`, `close_fixed` and `reopen_days`; and the weekly digest schedule as `digest`, the text `mon@09` or `null` when digest sending is off. Read-only, and contains no credentials: never a token, database URL or Webhook URL. |

The read tools have the MCP annotation `readOnlyHint: true`. The two write
tools have `readOnlyHint: false`, so your client can ask you before it calls
them.

## Prompts

The server has one prompt, `investigate_flaky_test`. It walks an agent through
investigating one flaky test with the tools above, so every investigation
reads the same evidence.

| Argument | Required | Meaning |
|---|---|---|
| `test_id` | yes | The test's id, from `top_flaky_tests` or `search_tests`, as a positive integer in a string. |
| `repo` | no | The repo's path, such as `owner/name` or `group/subgroup/name`. |

The prompt text tells the agent to:

1. call `get_test` with that `test_id`;
2. read the latest failure message and the Failure details, and open the
   Location: the file, the line, and the source permalink on the Repo's Forge,
   when known, at the last failing commit;
3. check `score_history` and `clean_streak` to see whether a past fix held;
4. treat `failure_category` as a hint, not a diagnosis;
5. when it files an issue, call `link_issue` with that issue number and the
   `test_id`.

It also says that quarantine stays a human decision: the prompt tells the
agent to recommend it, and no tool quarantines anything.

The prompt is a fixed template: the server builds it from the arguments only,
so it reads no database row and calls no model. An unknown prompt name, a
missing `test_id`, or a `test_id` that is not a positive integer answers a
JSON-RPC error with code `-32602` (invalid params).

## Subscriptions

`subscriptions/listen` — the subscription request of MCP protocol revision
`2026-07-28` — is acknowledged with no notification types and completes at
once, because the tool, prompt and resource lists do not change while a server
runs. The server therefore sends no list-changed or resource notification, and
holds no connection open. Reconnect to see the lists of a new release.

