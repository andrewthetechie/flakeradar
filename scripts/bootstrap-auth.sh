#!/usr/bin/env bash
# Bootstrap a FlakeRadar install's authentication (issue 430, PR 4): create the
# first admin, sign in, answer the forced password change, and mint one API
# token — then print only the token secret on standard output, so a caller can
# do:  secret="$(scripts/bootstrap-auth.sh ...)"
#
# The install itself is started here when it is not running yet, either from a
# binary path or from a container command:
#
#   # A local build: starts the binary on 127.0.0.1:8000 and leaves it running.
#   scripts/bootstrap-auth.sh --base-url http://127.0.0.1:8000 \
#     --binary ./target/release/flakeradar
#
#   # A compose install that is already up: the container command runs the
#   # `flakeradar` CLI inside the container for `admin create`.
#   scripts/bootstrap-auth.sh --base-url http://127.0.0.1:8000 \
#     --container-cmd "docker compose exec -T app"
#
# Credentials are generated inside the script and never appear in process
# arguments (bodies go to curl over stdin), in the terminal, or in the output:
# stdout carries exactly one line, the token secret. Everything else — progress
# and errors — goes to standard error. The admin's passwords and the session
# cookie live only in memory and in a root-private temporary file that is
# removed on exit.
#
# Depends on curl, jq and the usual POSIX tools; on a shell with /dev/urandom.
# See docs/access.md for the model this bootstraps.
set -euo pipefail

usage() {
  cat >&2 <<'USAGE'
usage: scripts/bootstrap-auth.sh --base-url URL (--binary PATH | --container-cmd CMD)
                    [--database-url URL] [--admin-user NAME] [--token-name NAME]
                    [--access read|write] [--all-repos] [--repo OWNER/NAME]...
                    [--pidfile PATH] [--ready-timeout SECONDS]

  --base-url URL        The install's base URL, e.g. http://127.0.0.1:8000.
  --binary PATH         Server binary to start when --base-url does not answer
                        yet. Needs --database-url (or $FLAKERADAR_DATABASE_URL).
                        The server is left running; with --pidfile its PID is
                        written there for the caller to stop later.
  --container-cmd CMD   Command prefix that runs the `flakeradar` CLI inside an
                        already-running container, e.g.
                        "docker compose exec -T app". The script never starts
                        or stops the container.
  --database-url URL    Binary mode's database (default $FLAKERADAR_DATABASE_URL).
  --admin-user NAME     Admin username to create and sign in as (default: admin).
  --token-name NAME     The API token's name (default: bootstrap).
  --access LEVEL        The API token's access level: read or write (default: write).
  --all-repos           The token covers every Repo (default).
  --repo OWNER/NAME     Scope the token to one Repo; repeatable. Implies a
                        scoped token, so --all-repos wins when both are given.
  --ready-timeout S     Seconds to wait for /api/health/ready (default: 120).

stdout: exactly one line, the token secret ("flkr_…"). Everything else goes to
standard error. Exit 0 on success.

Example (CI):
  secret=$(scripts/bootstrap-auth.sh --base-url http://127.0.0.1:8000 \
             --binary "$RUNNER_TEMP/bin/flakeradar" \
             --database-url "$FLAKERADAR_DATABASE_URL")
  echo "::add-mask::$secret"
USAGE
}

fail() {
  printf 'bootstrap-auth: FAIL: %s\n' "$*" >&2
  exit 1
}

note() {
  printf 'bootstrap-auth: %s\n' "$*" >&2
}

# --- Options ----------------------------------------------------------------

base_url=""
binary=""
container_cmd=""
database_url="${FLAKERADAR_DATABASE_URL:-}"
admin_user="admin"
token_name="bootstrap"
access="write"
all_repos=true
repos=""
pidfile=""
ready_timeout=120

while [ "$#" -gt 0 ]; do
  case "$1" in
    --base-url) base_url="$2"; shift 2 ;;
    --binary) binary="$2"; shift 2 ;;
    --container-cmd) container_cmd="$2"; shift 2 ;;
    --database-url) database_url="$2"; shift 2 ;;
    --admin-user) admin_user="$2"; shift 2 ;;
    --token-name) token_name="$2"; shift 2 ;;
    --access) access="$2"; shift 2 ;;
    --all-repos) all_repos=true; shift ;;
    --repo)
      if [ -n "$repos" ]; then repos="$repos,$2"; else repos="$2"; fi
      all_repos=false
      shift 2
      ;;
    --pidfile) pidfile="$2"; shift 2 ;;
    --ready-timeout) ready_timeout="$2"; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) fail "unknown argument: $1 (see --help)" ;;
  esac
done

[ -n "$base_url" ] || fail "--base-url is required"
case "$base_url" in
  http://127.0.0.1:* | http://localhost:* | https://*) ;;
  *) fail "--base-url must be an http://127.0.0.1, http://localhost or https:// URL" ;;
esac
case "$access" in
  read | write) ;;
  *) fail "--access must be read or write" ;;
esac
if [ -z "$binary" ] && [ -z "$container_cmd" ]; then
  fail "one of --binary or --container-cmd is required"
fi
if [ -n "$binary" ] && [ -n "$container_cmd" ]; then
  fail "--binary and --container-cmd are mutually exclusive"
fi

for tool in curl jq; do
  command -v "$tool" >/dev/null 2>&1 || fail "$tool is required but not installed"
done

# The Origin the server compares cookie writes against (contract: a cookie
# write needs a matching Origin).
origin="${base_url%%/}"

# --- A temporary, root-private cookie jar ------------------------------------

jar="$(mktemp)"
chmod 600 "$jar"
cleanup() { rm -f "$jar"; }
trap cleanup EXIT

# --- Server start (binary mode), or wait for an install that is already up ---

started_pid=""
if [ -n "$binary" ]; then
  case "$binary" in
    /* | [A-Za-z]:[\\/]*) ;;
    *) binary="$(cd "$(dirname "$binary")" && pwd)/$(basename "$binary")" ;;
  esac
  [ -x "$binary" ] || fail "not an executable: $binary"
  if [ -z "$database_url" ]; then
    fail "binary mode needs a database: pass --database-url or set FLAKERADAR_DATABASE_URL"
  fi
fi

ready() {
  # /api/health/ready is open; its body says {"database":true,...} when the
  # pool answers and the processor holds its lock.
  curl -sS --max-time 2 "$base_url/api/health/ready" 2>/dev/null | grep -q '"database"[[:space:]]*:[[:space:]]*true'
}

if [ -n "$binary" ] && ! ready; then
  note "starting the server at $base_url"
  # The token environment of PR 1-3 is gone: a fresh install has no token, only
  # the admin this script creates next.
  FLAKERADAR_DATABASE_URL="$database_url" \
    FLAKERADAR_HOST=127.0.0.1 \
    FLAKERADAR_PORT="${base_url##*:}" \
    "$binary" >/dev/null 2>&1 &
  started_pid=$!
  if [ -n "$pidfile" ]; then printf '%s\n' "$started_pid" >"$pidfile"; fi
  # The child outlives this script on purpose (the caller keeps using the
  # server); detach it from this script's process group so an interactive
  # Ctrl-C on the script does not take the server down mid-demo.
  disown "$started_pid" 2>/dev/null || true
fi

note "waiting up to ${ready_timeout}s for $base_url/api/health/ready"
i=0
while [ "$i" -lt "$ready_timeout" ]; do
  if ready; then break; fi
  if [ -n "$started_pid" ] && ! kill -0 "$started_pid" 2>/dev/null; then
    fail "the server exited during startup — is the database URL right?"
  fi
  i=$((i + 1))
  sleep 1
done
ready || fail "$base_url/api/health/ready never became ready"
note "the install is ready"

# --- The generated credentials -----------------------------------------------

# A password that always satisfies the policy (12+ characters, letter, digit,
# special): fixed, high-entropy scaffolding around random base64. Read from
# standard input by `flakeradar admin create`; never printed, never an argument.
gen_password() {
  printf 'Br0k3n-R4dar-%s!7' "$(head -c 18 /dev/urandom | base64 | tr -d '\n' | tr '+/' 'Xx')"
}

admin_password="$(gen_password)"
# The admin's own password must be replaced at first sign-in (the CLI sets
# must_change_password), so generate the replacement up front too.
admin_new_password="$(gen_password)"

# --- Create the first admin ---------------------------------------------------

# The CLI reads the password from standard input and never takes it as an
# argument (docs/access.md).
if [ -n "$container_cmd" ]; then
  # shellcheck disable=SC2086,SC2046
  if ! printf '%s\n' "$admin_password" | $container_cmd admin create "$admin_user" >/dev/null 2>&1; then
    fail "flakeradar admin create failed — does the user '$admin_user' already exist? A fresh install needs a fresh database."
  fi
else
  if ! printf '%s\n' "$admin_password" | FLAKERADAR_DATABASE_URL="$database_url" \
    "$binary" admin create "$admin_user" >/dev/null 2>&1; then
    fail "flakeradar admin create failed — does the user '$admin_user' already exist? A fresh install needs a fresh database."
  fi
fi
note "admin '$admin_user' created (password generated, not shown)"

# --- Sign in ------------------------------------------------------------------

login() {
  printf '{"username":"%s","password":"%s"}' "$admin_user" "$1" |
    curl -sS --max-time 15 -X POST "$base_url/api/auth/login" \
      -H "Origin: $origin" \
      -H "Content-Type: application/json" \
      -c "$jar" \
      --data @-
}

login_body="$(login "$admin_password")" || fail "POST /api/auth/login failed"
case "$(printf '%s' "$login_body" | jq -r '.status // empty')" in
  ok) ;;
  totp_required) fail "login answered totp_required — a fresh admin cannot have 2FA yet" ;;
  "") fail "login answered nothing usable: $login_body" ;;
  *) fail "login answered an unknown status: $login_body" ;;
esac

must_change="$(printf '%s' "$login_body" | jq -r '.user.must_change_password // false')"
if [ "$must_change" = "true" ]; then
  note "the admin must choose a new password; replacing the generated one"
  change_code="$(printf '{"current_password":"%s","new_password":"%s"}' \
    "$admin_password" "$admin_new_password" |
    curl -sS --max-time 15 -o /dev/null -w '%{http_code}' -X POST \
      "$base_url/api/account/password" \
      -H "Origin: $origin" \
      -H "Content-Type: application/json" \
      -b "$jar" \
      --data @-)"
  [ "$change_code" = "204" ] || fail "the forced password change answered $change_code"
  # The change ends the other sessions; sign in again on the new password so
  # the token mint below runs on a session that is certainly valid.
  login_body="$(login "$admin_new_password")" || fail "re-login failed"
  case "$(printf '%s' "$login_body" | jq -r '.status // empty')" in
    ok) ;;
    *) fail "re-login answered: $login_body" ;;
  esac
  note "the admin's password is now the second generated one (still not shown)"
fi

# --- Mint the API token ---------------------------------------------------------

repos_json="$(printf '%s' "$repos" | awk -v RS=, '{ if (NR > 1) printf ","; printf "\042%s\042", $0 }')"
token_body="$(printf '{"name":"%s","access_level":"%s","all_repos":%s,"repos":[%s],"expires_at":null}' \
  "$token_name" "$access" "$all_repos" "$repos_json")"

if [ "$all_repos" = "false" ] && [ -z "$repos" ]; then
  fail "a scoped token needs at least one --repo"
fi

mint() {
  printf '%s' "$token_body" |
    curl -sS --max-time 15 -X POST "$base_url/api/admin/tokens" \
      -H "Origin: $origin" \
      -H "Content-Type: application/json" \
      -b "$jar" \
      --data @-
}

mint_body="$(mint)" || fail "POST /api/admin/tokens failed"
secret="$(printf '%s' "$mint_body" | jq -r '.secret // empty')"
case "$secret" in
  flkr_*) ;;
  "") fail "the token create answered no secret: $mint_body" ;;
  *) fail "the token secret has an unexpected prefix" ;;
esac

# --- The one line of output -----------------------------------------------------

# Nothing else writes to stdout: every note above went to standard error.
printf '%s\n' "$secret"
note "token '$token_name' ($access) created; the secret is on stdout, nowhere else"
