#!/usr/bin/env bash
# Bootstrap a FlakeRadar install's authentication (issue 430, PR 4): create the
# first admin, sign in, handle a password change if the server asks, and mint
# one API token. Print only the token secret on standard output, so a caller
# can do:  secret="$(scripts/bootstrap-auth.sh ...)"
#
# The admin password does not appear on standard output, standard error, or in
# process arguments. If --admin-password-file names an existing file, the script
# uses that password. Otherwise it generates a password, writes it to the file
# with mode 0600, and refuses to overwrite an existing file. Without
# --admin-password-file, the file is ./flakeradar-admin-password.txt (ignored by
# Git). The script names the file on standard error. In CI, put the file in
# $RUNNER_TEMP and do not upload it.
#
# The install starts here when it is not running yet, either from a binary path
# or from a container command:
#
#   # A local build: starts the binary on 127.0.0.1:8000 and leaves it running.
#   scripts/bootstrap-auth.sh --base-url http://127.0.0.1:8000 \
#     --binary ./target/release/flakeradar
#
#   # A compose install that is already up. The container image has no shell and
#   # its entrypoint is /flakeradar. `exec` does not apply the entrypoint, so the
#   # command prefix must end in /flakeradar:
#   scripts/bootstrap-auth.sh --base-url http://127.0.0.1:8000 \
#     --container-cmd "docker compose exec -T flakeradar /flakeradar" \
#     --admin-password-file "$RUNNER_TEMP/flakeradar-admin-password.txt"
#
# Request bodies go to curl over standard input. Standard output carries exactly
# one line, the token secret. Progress, the password file path, and errors go to
# standard error. The session cookie lives in a private temporary file that is
# removed on exit.
#
# Depends on curl, jq and the usual POSIX tools. The script needs a shell with /dev/urandom.
# See docs/access.md for the model this bootstraps.
set -euo pipefail

usage() {
  cat >&2 <<'USAGE'
usage: scripts/bootstrap-auth.sh --base-url URL (--binary PATH | --container-cmd CMD)
                    [--database-url URL] [--admin-user NAME] [--token-name NAME]
                    [--access read|write] [--all-repos] [--repo OWNER/NAME]...
                    [--admin-password-file FILE]
                    [--pidfile PATH] [--ready-timeout SECONDS]

  --base-url URL        The install's base URL, e.g. http://127.0.0.1:8000.
  --binary PATH         Server binary to start when --base-url does not answer
                        yet. Needs --database-url (or $FLAKERADAR_DATABASE_URL).
                        The server is left running; with --pidfile its PID is
                        written there for the caller to stop later.
  --container-cmd CMD   Command prefix that runs the `flakeradar` CLI inside an
                        already-running container. The image has no shell and
                        its entrypoint is /flakeradar. `exec` does not apply the
                        entrypoint, so end the prefix with /flakeradar, e.g.
                        "docker compose exec -T flakeradar /flakeradar". The
                        script never starts or stops the container.
  --database-url URL    Binary mode's database (default $FLAKERADAR_DATABASE_URL).
  --admin-user NAME     Admin username to create and sign in as (default: admin).
  --token-name NAME     The API token's name (default: bootstrap).
  --access LEVEL        The API token's access level: read or write (default: write).
  --all-repos           The token covers every Repo (default).
  --repo OWNER/NAME     Scope the token to one Repo. The option is repeatable
                        and implies a scoped token. --all-repos wins when both
                        are given.
  --admin-password-file FILE
                        Read the admin password from FILE when it exists.
                        Otherwise generate a password and write it to FILE with
                        mode 0600, refusing to overwrite. Default:
                        ./flakeradar-admin-password.txt (ignored by Git). The
                        path is written to standard error.
  --ready-timeout S     Seconds to wait for /api/health/ready (default: 120).

stdout: exactly one line, the token secret ("flkr_…"). Everything else goes to
standard error. Exit 0 on success.

Example (CI):
  secret=$(scripts/bootstrap-auth.sh --base-url http://127.0.0.1:8000 \
             --binary "$RUNNER_TEMP/bin/flakeradar" \
             --database-url "$FLAKERADAR_DATABASE_URL" \
             --admin-password-file "$RUNNER_TEMP/flakeradar-admin-password.txt")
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
admin_password_file="flakeradar-admin-password.txt"

while [ "$#" -gt 0 ]; do
  case "$1" in
    --base-url) base_url="$2"; shift 2 ;;
    --binary) binary="$2"; shift 2 ;;
    --container-cmd) container_cmd="$2"; shift 2 ;;
    --database-url) database_url="$2"; shift 2 ;;
    --admin-user) admin_user="$2"; shift 2 ;;
    --token-name) token_name="$2"; shift 2 ;;
    --admin-password-file) admin_password_file="$2"; shift 2 ;;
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
[ -n "$admin_password_file" ] || fail "--admin-password-file needs a path"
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
  # /api/health/ready is open. Its body says {"database":true,...} when the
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
  # server). Detach it from this script's process group so an interactive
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

# --- The admin password file -------------------------------------------------

# A password that always satisfies the policy (12+ characters, letter, digit,
# special): fixed, high-entropy scaffolding around random base64. Read from
# standard input by `flakeradar admin create`. The script never prints it and
# never passes it as an argument.
gen_password() {
  printf 'Br0k3n-R4dar-%s!7' "$(head -c 18 /dev/urandom | base64 | tr -d '\n' | tr '+/' 'Xx')"
}

# Reads the first line of the password file into admin_password, or fails.
read_admin_password_file() {
  local file="$1"
  local line=""
  [ -f "$file" ] || fail "admin password file '$file' is not a regular file"
  [ -r "$file" ] || fail "cannot read admin password file '$file'"
  IFS= read -r line < "$file" || true
  line="${line%$'\r'}"
  [ -n "$line" ] || fail "admin password file '$file' is empty"
  admin_password="$line"
}

# Generates an admin password and writes it to a new file with mode 0600.
create_admin_password_file() {
  local file="$1"
  if [ -e "$file" ] || [ -L "$file" ]; then
    fail "admin password file '$file' exists; refusing to overwrite"
  fi
  local dir
  dir="$(dirname "$file")"
  [ -d "$dir" ] || fail "admin password file directory does not exist: '$dir'"
  admin_password="$(gen_password)"
  if ! (umask 077; set -C; printf '%s\n' "$admin_password" > "$file") 2>/dev/null; then
    fail "could not create admin password file '$file' (does it already exist?)"
  fi
  chmod 600 "$file" 2>/dev/null || fail "could not set mode 0600 on '$file'"
  note "admin password written to '$file' (mode 0600)"
}

if [ -e "$admin_password_file" ]; then
  read_admin_password_file "$admin_password_file"
  note "using admin password from '$admin_password_file'"
else
  create_admin_password_file "$admin_password_file"
fi

# --- Create the first admin ---------------------------------------------------

# The CLI reads the password from standard input and never takes it as an
# argument (docs/access.md).
if [ -n "$container_cmd" ]; then
  # shellcheck disable=SC2086,SC2046
  if ! printf '%s\n' "$admin_password" | $container_cmd admin create "$admin_user" >/dev/null 2>&1; then
    fail "flakeradar admin create failed — check the admin password policy, whether the user '$admin_user' already exists, and that the container command ends with /flakeradar."
  fi
else
  if ! printf '%s\n' "$admin_password" | FLAKERADAR_DATABASE_URL="$database_url" \
    "$binary" admin create "$admin_user" >/dev/null 2>&1; then
    fail "flakeradar admin create failed — check the admin password policy and whether the user '$admin_user' already exists."
  fi
fi
note "admin '$admin_user' created; the password is in '$admin_password_file'"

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

# The CLI does not force a password change. With another server that asks, the
# script changes the password and writes the new one to the password file before
# it continues.
must_change="$(printf '%s' "$login_body" | jq -r '.user.must_change_password // false')"
if [ "$must_change" = "true" ]; then
  admin_new_password="$(gen_password)"
  staged_password_file="${admin_password_file}.tmp.$$"
  if ! (umask 077; set -C; printf '%s\n' "$admin_new_password" > "$staged_password_file") 2>/dev/null; then
    fail "could not stage a replacement admin password at '$staged_password_file'"
  fi
  chmod 600 "$staged_password_file" 2>/dev/null || {
    rm -f "$staged_password_file"
    fail "could not set mode 0600 on '$staged_password_file'"
  }
  note "the server asks for a password change; new password staged at '$staged_password_file'"
  change_code="$(printf '{"current_password":"%s","new_password":"%s"}' \
    "$admin_password" "$admin_new_password" |
    curl -sS --max-time 15 -o /dev/null -w '%{http_code}' -X POST \
      "$base_url/api/account/password" \
      -H "Origin: $origin" \
      -H "Content-Type: application/json" \
      -b "$jar" \
      --data @-)"
  if [ "$change_code" != "204" ]; then
    rm -f "$staged_password_file"
    fail "the forced password change answered $change_code"
  fi
  if ! mv -f "$staged_password_file" "$admin_password_file"; then
    fail "the admin password changed; move '$staged_password_file' to '$admin_password_file' to keep sign-in"
  fi
  chmod 600 "$admin_password_file" 2>/dev/null || fail "could not set mode 0600 on '$admin_password_file'"
  note "admin password file '$admin_password_file' now holds the new password"
  # The change ends the other sessions. Sign in again on the new password so
  # the token mint below runs on a session that is certainly valid.
  login_body="$(login "$admin_new_password")" || fail "re-login failed"
  case "$(printf '%s' "$login_body" | jq -r '.status // empty')" in
    ok) ;;
    *) fail "re-login answered: $login_body" ;;
  esac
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
