#!/usr/bin/env bash
# Bootstrap a FlakeRadar install's authentication (issue 430, PR 4): create the
# first admin, sign in, handle a password change if the server asks, and mint
# one API token. Print only the token secret on standard output, so a caller
# can do:  secret="$(scripts/bootstrap-auth.sh ...)"
#
# The API token needs an explicit --access level and a Scope: either --all-repos
# or one or more --repo Repo names. The token expires after 365 days unless
# --token-expires gives another number of days or never.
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
#     --binary ./target/release/flakeradar --access write --all-repos
#
#   # A compose install that is already up. The container image has no shell and
#   # its entrypoint is /flakeradar. `exec` does not apply the entrypoint, so the
#   # command prefix must end in /flakeradar:
#   scripts/bootstrap-auth.sh --base-url http://127.0.0.1:8000 \
#     --container-cmd "docker compose exec -T flakeradar /flakeradar" \
#     --access write --all-repos \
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
                    --access read|write (--all-repos | --repo PATH...)
                    [--database-url URL] [--admin-user NAME] [--token-name NAME]
                    [--token-expires DAYS|never]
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
  --access LEVEL        The API token's access level: read or write. Required.
  --all-repos           The token covers every Repo. Give this or at least one
                        --repo, not both.
  --repo PATH           Scope the token to one Repo, e.g. owner/name or
                        group/subgroup/name. The option is repeatable.
                        Give this or --all-repos, not both.
  --token-expires DAYS|never
                        Days until the token expires, or never (default: 365).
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
             --admin-password-file "$RUNNER_TEMP/flakeradar-admin-password.txt" \
             --access read --all-repos)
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
access=""
all_repos=false
scope_named=false
repos=""
token_expires="365"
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
    --all-repos) all_repos=true; scope_named=true; shift ;;
    --repo)
      if [ -n "$repos" ]; then repos="$repos,$2"; else repos="$2"; fi
      scope_named=true
      shift 2
      ;;
    --token-expires) token_expires="$2"; shift 2 ;;
    --pidfile) pidfile="$2"; shift 2 ;;
    --ready-timeout) ready_timeout="$2"; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) fail "unknown argument: $1 (see --help)" ;;
  esac
done

[ -n "$base_url" ] || fail "--base-url is required"
[ -n "$admin_password_file" ] || fail "--admin-password-file needs a path"
for tool in curl jq; do
  command -v "$tool" >/dev/null 2>&1 || fail "$tool is required but not installed"
done
case "$base_url" in
  http://127.0.0.1:* | http://localhost:* | https://*) ;;
  *) fail "--base-url must be an http://127.0.0.1, http://localhost or https:// URL" ;;
esac
case "$access" in
  read | write) ;;
  "") fail "--access read|write is required" ;;
  *) fail "--access must be read or write" ;;
esac
[ "$scope_named" = true ] || fail "--all-repos or --repo PATH is required"
if [ "$all_repos" = true ] && [ -n "$repos" ]; then
  fail "give either --all-repos or --repo, not both"
fi
if [ "$all_repos" = false ] && [ -z "$repos" ]; then
  fail "a scoped token needs at least one --repo"
fi
case "$token_expires" in
  never) expires_at="never" ;;
  *[!0-9]* | '') fail "--token-expires must be a positive number of days or never" ;;
  *)
    [ "$token_expires" -gt 0 ] || fail "--token-expires must be a positive number of days or never"
    expires_at="$(jq -rn --argjson days "$token_expires" '(now + ($days * 86400)) | todateiso8601')" \
      || fail "could not compute the token expiry"
    ;;
esac
if [ -z "$binary" ] && [ -z "$container_cmd" ]; then
  fail "one of --binary or --container-cmd is required"
fi
if [ -n "$binary" ] && [ -n "$container_cmd" ]; then
  fail "--binary and --container-cmd are mutually exclusive"
fi

# The Origin the server compares cookie writes against (contract: a cookie
# write needs a matching Origin).
origin="${base_url%%/}"

# --- A temporary, root-private cookie jar ------------------------------------

jar="$(mktemp)"
response="$(mktemp)"
cli_error="$(mktemp)"
chmod 600 "$jar" "$response" "$cli_error"
cleanup() { rm -f "$jar" "$response" "$cli_error"; }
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
  # pool answers and the processor holds its lock. The body is read whole before
  # the match: with pipefail, `grep -q` can end the pipe while curl still writes.
  local body
  body="$(curl -sS --max-time 2 "$base_url/api/health/ready" 2>/dev/null)" || return 1
  grep -q '"database"[[:space:]]*:[[:space:]]*true' <<<"$body"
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

# --- Check the Origin before creating anything --------------------------------

# POST /api/auth/login/totp checks its Origin before it reads the ticket, and a
# body with neither code nor recovery_code stops with 422 before any guard count
# or row. A probe with a ticket that cannot exist gets 422 when the Origin
# matches and 403 when it does not. Neither counts a failed sign-in, writes an
# Audit entry or needs a captcha.
origin_code="$(printf '{"ticket":"origin-probe"}' |
  curl -sS --max-time 15 -X POST "$base_url/api/auth/login/totp" \
    -H "Origin: $origin" \
    -H "Content-Type: application/json" \
    -o "$response" \
    -w '%{http_code}' \
    --data @-)" || fail "could not check the Origin at $base_url/api/auth/login/totp"
origin_detail="$(jq -r '.detail // empty' "$response" 2>/dev/null || true)"
case "$origin_code:$origin_detail" in
  "422:Send either code or recovery_code") ;;
  "403:The Origin does not match this instance")
    fail "the install refused the Origin '$origin' (HTTP 403: $origin_detail). Set --base-url to match FLAKERADAR_PUBLIC_URL, then run the script again. An https install needs FLAKERADAR_PUBLIC_URL set; without it the server accepts only http://HOST. Nothing was created."
    ;;
  429:*)
    fail "the Origin probe at $base_url/api/auth/login/totp is throttled (HTTP 429: $origin_detail). Wait, then run the script again. Nothing was created."
    ;;
  *)
    fail "the Origin probe at $base_url/api/auth/login/totp answered HTTP $origin_code (detail: '$origin_detail'). Could not confirm the Origin. Check --base-url and the proxy in front of the install. Nothing was created."
    ;;
esac
note "the Origin '$origin' matches this install"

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

# --- Create the first admin when needed, then sign in ------------------------

# Signs in with `password`, storing the HTTP status in login_code and the body
# in login_body. A wrong password answers 401 with no status field.
login() {
  login_code="$(printf '{"username":"%s","password":"%s"}' "$admin_user" "$1" |
    curl -sS --max-time 15 -X POST "$base_url/api/auth/login" \
      -H "Origin: $origin" \
      -H "Content-Type: application/json" \
      -c "$jar" \
      -o "$response" \
      -w '%{http_code}' \
      --data @-)" || return 1
  login_body="$(<"$response")"
}

login_status() {
  printf '%s' "$login_body" | jq -r '.status // empty'
}

login_field() {
  printf '%s' "$login_body" | jq -r --arg key "$1" '.[$key] // empty' 2>/dev/null || true
}

# The CLI reads the password from standard input and never takes it as an
# argument (docs/access.md).
create_admin() {
  # The CLI prints its failure and its log lines to standard output, so both
  # streams go to the same file: the refusal must find "already exists" in it.
  if [ -n "$container_cmd" ]; then
    # shellcheck disable=SC2086,SC2046
    printf '%s\n' "$admin_password" |
      $container_cmd admin create "$admin_user" >"$cli_error" 2>&1
  else
    printf '%s\n' "$admin_password" |
      FLAKERADAR_DATABASE_URL="$database_url" "$binary" admin create "$admin_user" \
        >"$cli_error" 2>&1
  fi
}

# Creating the admin first avoids a sign-in probe that would count a failed
# login and ask for a captcha on the next run. A sign-in runs only after the
# create succeeds, or after it says the User already exists.
admin_created=false
if create_admin; then
  admin_created=true
  note "admin '$admin_user' created; the password is in '$admin_password_file'"
elif grep -qF "already exists" "$cli_error"; then
  note "User '$admin_user' already exists; checking that the password in '$admin_password_file' signs in"
else
  if [ -n "$container_cmd" ]; then
    fail "flakeradar admin create failed — check the admin password policy, whether the user '$admin_user' already exists, and that the container command ends with /flakeradar."
  else
    fail "flakeradar admin create failed — check the admin password policy and whether the user '$admin_user' already exists."
  fi
fi

if ! login "$admin_password"; then
  fail "POST /api/auth/login failed"
fi
case "$login_code" in
  200)
    case "$(login_status)" in
      ok)
        if [ "$admin_created" = true ]; then
          note "admin '$admin_user' created and signed in"
        else
          note "the password in '$admin_password_file' signs in as '$admin_user'; no change made"
        fi
        ;;
      totp_required)
        if [ "$admin_created" = true ]; then
          fail "login answered totp_required — a fresh admin cannot have 2FA yet"
        fi
        fail "User '$admin_user' has a second factor: login answered totp_required. Sign in with an authenticator code, or run 'flakeradar admin reset-password $admin_user --clear-2fa' on the server to clear the second factor, then run the script again. No token was created."
        ;;
      "")
        fail "login answered nothing usable: $login_body"
        ;;
      *)
        fail "login answered an unknown status: $login_body"
        ;;
    esac
    ;;
  401)
    login_detail="$(login_field detail)"
    captcha_required="$(login_field captcha_required)"
    if [ "$captcha_required" = true ] || [ "$login_detail" = "Solve the captcha and try again" ]; then
      fail "the sign-in needs a captcha (HTTP 401, captcha_required: $login_detail). Too many failed sign-ins came from this address recently. Wait 15 minutes or sign in from another address, then run the script again. No token was created."
    fi
    if [ "$login_detail" = "Invalid username or password" ]; then
      if [ "$admin_created" = true ]; then
        fail "the new User '$admin_user' could not sign in (HTTP 401: $login_detail). Check the server log and the password policy, then run the script again."
      fi
      fail "User '$admin_user' already exists, but the password in '$admin_password_file' does not sign in (HTTP 401: $login_detail). The password can be wrong, the User can be disabled, or it can be a Federated User, which has no FlakeRadar password. Put the matching password in '$admin_password_file'; enable a disabled User on /admin/users; or run 'flakeradar admin reset-password $admin_user' on the server to set a password (a Federated User becomes a local User). No change was made."
    fi
    fail "POST /api/auth/login answered HTTP 401: $login_body"
    ;;
  429)
    fail "the sign-in is throttled (HTTP 429: $login_body). Wait, then run the script again. No token was created."
    ;;
  *)
    fail "POST /api/auth/login failed with HTTP $login_code: $login_body"
    ;;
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
  if ! login "$admin_new_password"; then
    fail "re-login failed"
  fi
  case "$login_code:$(login_status)" in
    200:ok) ;;
    *) fail "re-login answered HTTP $login_code: $login_body" ;;
  esac
fi

# --- Mint the API token ---------------------------------------------------------

# --access and the Scope are required above, so the body cannot omit them.
# An explicit --token-expires becomes an RFC 3339 instant; never becomes null.
token_body="$(jq -cn \
  --arg name "$token_name" \
  --arg level "$access" \
  --argjson all_repos "$all_repos" \
  --arg repos "$repos" \
  --arg expires_at "$expires_at" \
  '{name: $name, access_level: $level, all_repos: $all_repos,
    repos: ($repos | split(",") | map(select(length > 0))),
    expires_at: (if $expires_at == "never" then null else $expires_at end)}')" \
  || fail "could not build the token request"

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
