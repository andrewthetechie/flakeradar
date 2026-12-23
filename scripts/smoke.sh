#!/usr/bin/env bash
# Smoke-test a built FlakeRadar binary the way a deployment runs it.
#
# Usage: scripts/smoke.sh <binary> [database-url]
#
# The database URL defaults to $FLAKERADAR_DATABASE_URL. The script starts the
# binary from an empty temporary directory on a port of its own, waits for the
# database to be ready, bootstraps authentication with
# scripts/bootstrap-auth.sh (creates the first admin, signs in, handles a
# password change if the server asks, mints one API token whose secret comes
# back on stdout), uploads one JUnit Report with that token, waits for the
# processor and then checks every surface the binary carries: the read API
# (every read now needs a credential), the dashboard (when the build embedded
# one), the API docs, an MCP client's OAuth sign-in and tools, and the
# healthcheck subcommand. It ends by proving the enforcement: an
# unauthenticated read is refused and the MCP endpoint no longer accepts API
# tokens (it takes OAuth only).
#
# Bash, curl, jq (for bootstrap-auth.sh) and the usual POSIX tools only, so it
# runs on Linux, macOS and Git Bash on Windows.
set -euo pipefail

PROTOCOL_VERSION="2026-07-28"
MCP_TOOLS=12
# A PKCE verifier and its S256 challenge, for the MCP sign-in.
VERIFIER="flakeradar-test-verifier-0123456789-0123456789"
CHALLENGE="6Gli1VkwjLiUaSDhicPVqSpqdTfIwMRVm7odKw-gsBc"
REDIRECT="http://127.0.0.1:33418/callback"

fail() {
  printf 'smoke: FAIL: %s\n' "$*" >&2
  exit 1
}

note() {
  printf 'smoke: %s\n' "$*"
}

if [ "$#" -lt 1 ] || [ "$#" -gt 2 ]; then
  fail "usage: scripts/smoke.sh <binary> [database-url]"
fi

binary="$1"
database_url="${2:-${FLAKERADAR_DATABASE_URL:-}}"
command -v jq >/dev/null 2>&1 || fail "jq is required (bootstrap-auth.sh needs it)"
[ -n "$database_url" ] || fail "no database URL: pass one or set FLAKERADAR_DATABASE_URL"

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$script_dir/.." && pwd)"
fixture="$repo_root/actions/report/test/fixture-alpha.xml"
[ -f "$fixture" ] || fail "the JUnit fixture is missing at $fixture"

case "$binary" in
  /* | [A-Za-z]:[\\/]*) ;;
  *) binary="$(cd "$(dirname "$binary")" && pwd)/$(basename "$binary")" ;;
esac
[ -x "$binary" ] || fail "not an executable: $binary"

workdir="$(mktemp -d)"
log="$workdir/flakeradar.log"
pid=""

cleanup() {
  if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
    kill -TERM "$pid" 2>/dev/null || true
    # A process that ignores the signal must not keep the runner busy.
    for _ in 1 2 3 4 5 6 7 8 9 10; do
      kill -0 "$pid" 2>/dev/null || break
      sleep 0.5
    done
    kill -KILL "$pid" 2>/dev/null || true
  fi
  rm -rf "$workdir"
}
trap cleanup EXIT

# 1. Run the binary from an empty directory, so no .env and no stray file is
#    read. No token environment: after PR 4 the server has no shared token, and
#    credentials are bootstrapped below.
port=$((20000 + (RANDOM % 20000)))
base_url="http://127.0.0.1:$port"
# MCP sign-in needs a public URL, and accepts http on a loopback host only.
public_url="$base_url"
note "starting $binary on $base_url"
# Started from the temporary directory, in this shell, so `wait` sees it as a
# child and its exit status is the one the shutdown check reads.
pushd "$workdir" >/dev/null
FLAKERADAR_DATABASE_URL="$database_url" \
  FLAKERADAR_HOST=127.0.0.1 \
  FLAKERADAR_PORT="$port" \
  FLAKERADAR_PUBLIC_URL="$public_url" \
  "$binary" >"$log" 2>&1 &
pid=$!
popd >/dev/null

died() {
  printf 'smoke: FAIL: %s\n' "$*" >&2
  printf 'smoke: the binary log follows\n' >&2
  tail -n 40 "$log" >&2 || true
  exit 1
}

# A helper that answers the body of `url`, or fails the run.
fetch() {
  curl --fail-with-body -sS --max-time 10 "$@" || died "request failed: $*"
}

# 2. Wait for the database, not just the process: /api/health/ready says whether
#    the pool answers and the processor holds its lock.
ready=""
for _ in $(seq 1 60); do
  kill -0 "$pid" 2>/dev/null || died "the binary exited before it was ready"
  ready="$(curl -sS --max-time 2 "$base_url/api/health/ready" || true)"
  case "$ready" in
    *'"database":true'* | *'"database": true'*) break ;;
  esac
  ready=""
  sleep 0.5
done
[ -n "$ready" ] || died "/api/health/ready never reported database:true (last answer: $ready)"
note "ready: $ready"

# 2b. Bootstrap authentication: the first admin, a sign-in, and one API token.
#     The secret arrives on stdout and stays in this shell.
secret="$("$script_dir/bootstrap-auth.sh" --base-url "$base_url" \
  --binary "$binary" --database-url "$database_url" \
  --admin-password-file "$workdir/admin-password.txt" \
  --token-name smoke --access write --all-repos)" || died "bootstrap-auth.sh failed"
[ -n "$secret" ] || died "bootstrap-auth.sh returned no token secret"
note "authentication bootstrapped (admin created, token minted)"
api_header="$workdir/api-header.txt"
(umask 077; printf 'X-API-Key: %s\n' "$secret" > "$api_header")
bearer_header="$workdir/bearer-header.txt"
(umask 077; printf 'Authorization: Bearer %s\n' "$secret" > "$bearer_header")

# 3. Upload one JUnit Report, the way actions/report/report.sh does: an API
#    token with write access, sent as X-API-Key.
upload="$(curl --fail-with-body -sS --max-time 30 -X POST \
  "$base_url/api/ingest?repo=smoke/alpha&project=default&commit_sha=smoke-sha&branch=main&default_branch=main&ci_run_id=smoke-run-1&ci_job_id=smoke-job" \
  -H "@$api_header" \
  -H "Content-Type: application/xml" \
  --data-binary "@$fixture")" || died "POST /api/ingest failed"
report_id="$(printf '%s' "$upload" | sed -n 's/.*"report_id"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p')"
case "$upload" in
  *'"status":"pending"'* | *'"status": "pending"'*) ;;
  *) died "ingest did not queue a pending Report: $upload" ;;
esac
[ -n "$report_id" ] || died "ingest answered no Report id: $upload"
note "queued Report $report_id"

# 4. Wait for the processor to turn it into a Run.
status=""
for _ in $(seq 1 60); do
  kill -0 "$pid" 2>/dev/null || died "the binary exited while a Report was pending"
  body="$(curl -sS --max-time 5 -H "@$api_header" \
    "$base_url/api/reports/$report_id" || true)"
  status="$(printf '%s' "$body" | sed -n 's/.*"status"[[:space:]]*:[[:space:]]*"\([a-z]*\)".*/\1/p')"
  case "$status" in
    processed) break ;;
    failed) died "Report $report_id failed: $body" ;;
  esac
  status=""
  sleep 0.5
done
[ "$status" = "processed" ] || died "Report $report_id was never processed"
note "Report $report_id processed"

# 5. The Tests the Report carried are listed; the read needs the credential
#    too, and an unauthenticated read must be refused.
unauth_code="$(curl -sS --max-time 5 -o /dev/null -w '%{http_code}' \
  "$base_url/api/tests?repo=smoke/alpha")"
[ "$unauth_code" = "401" ] || died "an unauthenticated read answered $unauth_code, not 401"
note "an unauthenticated read is refused (401)"
tests="$(fetch "$base_url/api/tests?repo=smoke/alpha&include_stable=true" \
  -H "@$api_header")"
for name in test_cart_total_sums_line_items test_refund_requires_an_order; do
  case "$tests" in
    *"$name"*) ;;
    *) died "/api/tests does not list $name: $tests" ;;
  esac
done
note "/api/tests lists both Tests"

# 6. The dashboard, when this build embedded one. An API-only build answers the
#    API's 404 here, and the script says so rather than pretending it checked.
index_code="$(curl -sS --max-time 5 -o "$workdir/index.html" -w '%{http_code}' "$base_url/")"
case "$index_code" in
  200)
    grep -q '<div id="root"' "$workdir/index.html" \
      || died "/ did not serve the dashboard's root element"
    asset="$(grep -o '/assets/[A-Za-z0-9._-]*' "$workdir/index.html" | head -n 1)"
    [ -n "$asset" ] || died "/ served an index.html that names no asset"
    asset_code="$(curl -sS --max-time 10 -o "$workdir/asset" -w '%{http_code}' "$base_url$asset")"
    [ "$asset_code" = "200" ] || died "$asset answered $asset_code"
    [ -s "$workdir/asset" ] || died "$asset served an empty body"
    note "the dashboard and $asset are served"
    ;;
  404)
    note "no dashboard is embedded in this build; / answers 404"
    ;;
  *) died "/ answered $index_code" ;;
esac

# 7. The API docs and the document they render.
docs_code="$(curl -sS --max-time 10 -o "$workdir/docs.html" -w '%{http_code}' "$base_url/docs")"
[ "$docs_code" = "200" ] || died "/docs answered $docs_code"
openapi_code="$(curl -sS --max-time 10 -o "$workdir/openapi.json" -w '%{http_code}' "$base_url/openapi.json")"
[ "$openapi_code" = "200" ] || died "/openapi.json answered $openapi_code"
grep -q '"openapi"' "$workdir/openapi.json" || died "/openapi.json is not an OpenAPI document"
note "/docs and /openapi.json are served"

# 8. The MCP endpoint takes OAuth only: an API token must be refused.
cat >"$workdir/tools-list.json" <<EOF
{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"$PROTOCOL_VERSION","io.modelcontextprotocol/clientCapabilities":{}}}}
EOF
mcp_code="$(curl -sS --max-time 15 -o /dev/null -w '%{http_code}' -X POST "$base_url/mcp/" \
  -H "@$bearer_header" \
  -H "Content-Type: application/json" \
  -H "Accept: application/json, text/event-stream" \
  -H "MCP-Protocol-Version: $PROTOCOL_VERSION" \
  -H "Mcp-Method: tools/list" \
  --data-binary "@$workdir/tools-list.json")" || died "POST /mcp/ failed"
[ "$mcp_code" = "401" ] || died "the MCP endpoint answered an API token with $mcp_code, not 401"
note "the MCP endpoint refuses API tokens (OAuth only)"

# 8b. A User approves an MCP client, which then lists the tools. The User's name
#     is unique to this run, so a database used before still works.
username="smoke-$port-$$"
password="smoke-$RANDOM$RANDOM-Aa1!"
printf '%s\n' "$password" | FLAKERADAR_DATABASE_URL="$database_url" \
  "$binary" admin create "$username" >"$workdir/admin.log" 2>&1 \
  || died "flakeradar admin create failed: $(cat "$workdir/admin.log")"

# The text value of the field `$1` in the JSON on stdin.
json_text() {
  sed -n "s/.*\"$1\"[[:space:]]*:[[:space:]]*\"\([^\"]*\)\".*/\1/p"
}

registration="$(fetch -X POST "$base_url/oauth/register" \
  -H "Content-Type: application/json" \
  -d "{\"client_name\":\"smoke\",\"redirect_uris\":[\"$REDIRECT\"]}")"
client_id="$(printf '%s' "$registration" | json_text client_id)"
[ -n "$client_id" ] || died "registration answered no client_id"
fetch -X POST "$base_url/api/auth/login" -c "$workdir/cookies" \
  -H "Content-Type: application/json" \
  -d "{\"username\":\"$username\",\"password\":\"$password\"}" >/dev/null
shown="$(fetch -b "$workdir/cookies" \
  "$base_url/api/oauth/authorize?response_type=code&client_id=$client_id&redirect_uri=$REDIRECT&code_challenge=$CHALLENGE&code_challenge_method=S256")"
request_id="$(printf '%s' "$shown" | json_text request_id)"
[ -n "$request_id" ] || died "the authorization request was not accepted: $shown"
decided="$(fetch -X POST "$base_url/api/oauth/authorize" -b "$workdir/cookies" \
  -H "Origin: $public_url" -H "Content-Type: application/json" \
  -d "{\"request_id\":\"$request_id\",\"decision\":\"approve\",\"read_only\":true}")"
code="$(printf '%s' "$decided" | sed -n 's/.*[?&]code=\([A-Za-z0-9_-]*\).*/\1/p')"
[ -n "$code" ] || died "the approval answered no code"
issued="$(fetch -X POST "$base_url/oauth/token" \
  --data-urlencode "grant_type=authorization_code" --data-urlencode "code=$code" \
  --data-urlencode "client_id=$client_id" --data-urlencode "redirect_uri=$REDIRECT" \
  --data-urlencode "code_verifier=$VERIFIER")"
access_token="$(printf '%s' "$issued" | json_text access_token)"
[ -n "$access_token" ] || died "the code exchange answered no access token"
note "an MCP client signed in"
(umask 077; printf 'Authorization: Bearer %s\n' "$access_token" > "$bearer_header")

tools="$(curl --fail-with-body -sS --max-time 15 -X POST "$base_url/mcp/" \
  -H "@$bearer_header" \
  -H "Content-Type: application/json" \
  -H "Accept: application/json, text/event-stream" \
  -H "MCP-Protocol-Version: $PROTOCOL_VERSION" \
  -H "Mcp-Method: tools/list" \
  --data-binary "@$workdir/tools-list.json")" || died "POST /mcp/ tools/list failed"
tool_count="$(printf '%s' "$tools" | grep -o '"inputSchema"' | wc -l | tr -d '[:space:]')" || true
[ "$tool_count" = "$MCP_TOOLS" ] || died "tools/list carried $tool_count tools, expected $MCP_TOOLS"
note "MCP tools/list carries $MCP_TOOLS tools"

# 9. The healthcheck subcommand, from the same empty directory, exits 0.
(
  cd "$workdir"
  FLAKERADAR_DATABASE_URL="$database_url" FLAKERADAR_PORT="$port" "$binary" healthcheck \
    >"$workdir/healthcheck.log" 2>&1
) || died "flakeradar healthcheck failed: $(cat "$workdir/healthcheck.log")"
note "flakeradar healthcheck exited 0"

# 10. Stop the process and confirm it shut down cleanly.
kill -TERM "$pid"
set +e
wait "$pid"
exit_code=$?
set -e
pid=""
case "$(uname -s)" in
  MINGW* | MSYS* | CYGWIN*)
    # A native Windows process cannot receive SIGTERM, so Git Bash terminates it
    # and the exit status says nothing about the shutdown path. The in-process
    # shutdown test in crates/flakeradar/tests/server.rs covers it instead.
    note "stopped on Windows (exit $exit_code); a graceful SIGTERM exit is not provable here"
    ;;
  *)
    [ "$exit_code" = "0" ] || died "the binary exited $exit_code on SIGTERM, not 0"
    note "the binary shut down cleanly"
    ;;
esac

note "OK"
