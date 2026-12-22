# MCP server for agents

FlakeRadar has an [MCP](https://modelcontextprotocol.io) server. AI agents can
use it to get the worst flaky tests in a repo. Each test comes with the data
that an agent needs to find and fix it. Agents can also link the issues that
they file.

The server uses the streamable HTTP transport. The endpoint accepts JSON-RPC
`POST` requests. It is not a web page. Its tools only read, except
`link_issue` and `unlink_issue`, which link a GitHub issue to a test or job.
See [Issues filed elsewhere](github-issues.md#issues-filed-elsewhere).

## Endpoint

```
https://<your-host>/mcp/
```

Include the trailing slash. The MCP app is mounted at `/mcp`, and `/mcp/` is
the endpoint. A request to `/mcp` without the slash does not get to the MCP
server.

## Sign-in

An MCP client signs in as a FlakeRadar user. There is no token to copy: you
give the client the `/mcp/` URL, your browser opens, you log in to FlakeRadar
and you approve the client. The client then holds its own short-lived tokens.

The API token and API tokens made on the admin page do not work on `/mcp/`.
They are for CI and scripts.

### Requirements

- Set [`FLAKERADAR_PUBLIC_URL`](configuration.md) to the URL that clients use:
  an `https://` URL, or `http://` on `localhost`, `127.0.0.1` or `[::1]`, with
  no path. Without it, the sign-in endpoints answer `404` and `/mcp/` refuses
  every request.
- Each person needs a FlakeRadar user account.

### What a client can do

A client acts for the user who approved it. It sees the repos that user sees,
and it can link and unlink issues only if that user can write and you did not
approve it as read-only. It can never administer. FlakeRadar reads the user's
access again on every request, so a change applies at once. A user who must
change their password gets `403` until they do.

Your account page lists the connected clients, and you can disconnect each one.
Disconnecting, changing or resetting the password, disabling the user and
deleting the user all end the sign-in. A client also has to sign in again after
30 days without use, or after `FLAKERADAR_PUBLIC_URL` changes.

The [Audit log](configuration.md) records each approval and disconnection, and
names the client on everything it does. When a password change or reset, a
disable or a delete ends sign-ins, that entry says how many in
`mcp_grants_ended`.

## Connect an MCP client

Use the URL `https://<your-host>/mcp/` and the streamable HTTP transport. Do not
set an `Authorization` header: a client that has one does not sign in. Remove
the header from a configuration made for an earlier release.

### Claude Code

```bash
claude mcp add --transport http flakeradar https://flakeradar.example.com/mcp/
claude mcp login flakeradar
```

Or run `/mcp` in a session, select `flakeradar` and follow the browser.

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

In `~/.cursor/mcp.json`, or `.cursor/mcp.json` in a project:

```json
{
  "mcpServers": {
    "flakeradar": { "url": "https://flakeradar.example.com/mcp/" }
  }
}
```

Then open the MCP settings and select the sign-in button next to `flakeradar`.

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
client finds everything from the `/mcp/` URL. It identifies itself with a
[Client ID Metadata Document](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization)
or with dynamic client registration. It must be a public client that uses PKCE
`S256`. Its redirect URI must be `https`, `http` on the loopback host (any
port), or a private scheme with a dot in it, or `cursor://`.

## Running it safely

- In production, always use HTTPS.
- To read a client's metadata document, FlakeRadar makes an outbound request to
  a URL that the client names. It connects only to public addresses, follows no
  redirect and reads at most 64 KiB. It uses no proxy, so where outbound traffic
  must go through one, these clients register dynamically instead. Set
  `FLAKERADAR_OAUTH_CLIENT_METADATA=false` to make no such request.
- Anyone who can reach the server can register a client. A registration gives
  no access until a user approves it, and an unused one is deleted after 24
  hours. The name on the approval page is what the client says about itself:
  check the redirect address too.
- Behind a reverse proxy, set `FLAKERADAR_TRUSTED_PROXIES`, or all clients share
  one registration limit.

## Tools

| Tool | Returns |
|---|---|
| `list_repos` | All repos, with their projects. |
| `list_projects(repo)` | The projects of one repo. |
| `top_flaky_tests(repo, project?, limit=20, include_suspect=true, file?, category?, new_within_days?, sort?)` | The worst tests first. `category` (network, environment, timing, assertion or other) filters by likely cause. `new_within_days=N` (1 to 90) lists only what became flaky in the last N days. `sort` is `score` (the default), `last_seen`, `proven` or `impact`, which lists the tests that broke the most CI runs first. |
| `search_tests(repo, query, project?, limit=20)` | Tests whose name, classname or file contains `query`. |
| `get_test(test_id \| repo+project+name[+classname], executions_limit=20)` | The location and GitHub permalink, the last failing commit, the latest failure message and traceback (4 KB maximum), recent executions, and up to 30 days of score history. |
| `top_flaky_jobs(repo, limit=20, include_suspect=true, new_within_days?, sort?)` | The worst CI jobs first. Scores count only unexplained failures. `new_within_days=N` (1 to 90) lists only what became flaky in the last N days. `sort` is `score` (the default), `last_seen`, `proven` or `impact`, which lists the jobs that broke the most CI runs first. |
| `search_jobs(repo, query, limit=20)` | Jobs whose name or pipeline contains `query`. |
| `get_job(job_id \| repo+name[+pipeline], executions_limit=20)` | Unexplained and explained failures, recent executions with the tests that explain them, and up to 30 days of score history. |
| `ci_run_failures(repo, ci_run_id, ci_run_attempt?)` | The failing tests of one CI run attempt (the latest by default) with their current tier and score, its failed jobs (explained or unexplained), and its report counts. |
| `link_issue(number, test_id \| job_id, replace=false, url?)` | Writes. Links GitHub issue `number`, in the repo of the test or job, so FlakeRadar shows it and files no issue of its own. A different linked issue is an error unless `replace` is true. Returns the test or job. |
| `unlink_issue(test_id \| job_id)` | Writes. Removes the issue link of a test or job. Returns the test or job. |
| `get_settings` | This instance's scoring, filing and digest settings, with no arguments: the eight scoring keys `flake_threshold`, `recover_threshold`, `score_window`, `score_decay`, `broken_streak`, `new_test_days`, `infra_fail_share` and `infra_min_tests`; the GitHub filing gates under `github`, namely `min_score`, `min_proven_flakes`, `min_failures`, `fixed_streak`, `close_fixed` and `reopen_days`; and the weekly digest schedule as `digest`, the text `mon@09` or `null` when digest sending is off. Read-only, and contains no credentials: never a token, database URL or Webhook URL. |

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
| `repo` | no | The repo's `owner/name`. |

The prompt text tells the agent to:

1. call `get_test` with that `test_id`;
2. read the latest failure message and the Failure details, and open the
   Location: the file, the line, and the GitHub permalink at the last failing
   commit;
3. check `score_history` and `clean_streak` to see whether a past fix held;
4. treat `failure_category` as a hint, not a diagnosis;
5. when it files a GitHub issue, call `link_issue` with that issue number and
   the `test_id`.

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

