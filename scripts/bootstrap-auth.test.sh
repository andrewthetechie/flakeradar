#!/usr/bin/env bash
# Test scripts/bootstrap-auth.sh against a small stub that follows the auth
# contract (issue 430): open readiness, login with a matching Origin, a
# Set-Cookie, optional password change, and a token mint that answers
# {token, secret} once. The assertions cover the contract and these guarantees:
#
#   - stdout is exactly one line, the flkr_ secret, nothing else
#   - the admin password reaches the CLI on standard input, never argv
#   - the script creates the admin password file with mode 0600 or reuses it
#   - no password or token secret appears in stderr, argv or a request URL
#   - login carries a matching Origin and a mismatched Origin gets 403
#   - a throttled probe and a throttled sign-in get clear messages
#   - a forced password change updates the password file and re-logs in
#   - a normal CLI response with must_change_password false signs in once
#   - container mode uses a command prefix that ends in /flakeradar
#   - the token mint carries the cookie, the Origin, name, access and Repos
#   - the token expires after 365 days by default, and accepts another term or never
#   - --access and a Scope (--all-repos or --repo) must be given explicitly
#   - a dead install fails clearly
#
# Needs bash, curl, jq, python3 (the stub's standard-library server) and the
# usual POSIX tools.
set -uo pipefail

script="$(cd "$(dirname "$0")" && pwd)/bootstrap-auth.sh"
repo_root="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
server_pid=""
cleanup() {
  kill "$server_pid" 2>/dev/null
  if [ "${failures:-0}" -ne 0 ]; then
    printf 'bootstrap-auth test: work dir kept at %s\n' "$work" >&2
  else
    rm -rf "$work"
  fi
}
trap cleanup EXIT

pass() { printf 'ok   %s\n' "$*"; }
fail() { printf 'FAIL %s\n' "$*" >&2; failures=$((failures + 1)); }
failures=0
check() { # check <description> <expected> <actual>
  if [ "$2" = "$3" ]; then pass "$1"; else fail "$1: expected [$2], got [$3]"; fi
}
mode_of() {
  stat -c '%a' "$1" 2>/dev/null || stat -f '%Lp' "$1"
}

port=$((23456 + RANDOM % 2000))
base_url="http://127.0.0.1:$port"

# --- The stub: a python standard-library server following the contract -------
python3 - "$port" "$work" <<'PY' &
import json
import os
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

port, work = int(sys.argv[1]), sys.argv[2]
expected_origin = f"http://127.0.0.1:{port}"
# Like the real server on an HTTPS install: 3 failures for one username or one
# client address within 15 minutes make the next password attempt need a captcha.
CAPTCHA_AFTER = 3
FAILURE_MEMORY = 15 * 60
failures = {}

def note(kind, line):
    with open(f"{work}/{kind}.log", "a", encoding="utf-8") as f:
        f.write(line + "\n")

def audit(line):
    note("audit", line)

def record_failure(user):
    now = time.monotonic()
    for key in [("address", "127.0.0.1"), ("username", user)]:
        entries = [t for t in failures.get(key, []) if now - t < FAILURE_MEMORY]
        entries.append(now)
        failures[key] = entries

def clear_username_failures(user):
    failures.pop(("username", user), None)

def needs_captcha(user):
    now = time.monotonic()
    for key in [("address", "127.0.0.1"), ("username", user)]:
        if len([t for t in failures.get(key, []) if now - t < FAILURE_MEMORY]) >= CAPTCHA_AFTER:
            return True
    return False

def write_json(h, code, body):
    h.send_response(code)
    h.send_header("Content-Type", "application/json")
    h.end_headers()
    h.wfile.write(json.dumps(body).encode())

def password_path(user, kind):
    return os.path.join(work, f"{kind}-{user}")

def expected_password(user):
    current = password_path(user, "current-password")
    if os.path.exists(current):
        return open(current, encoding="utf-8").read().strip()
    cli = password_path(user, "cli-password")
    if os.path.exists(cli):
        return open(cli, encoding="utf-8").read().strip()
    return None

def session_user(cookie):
    for part in (cookie or "").split(";"):
        name, _, value = part.strip().partition("=")
        if name == "flakeradar_session" and value.startswith("sess-"):
            return value[len("sess-"):]
    return None

class Handler(BaseHTTPRequestHandler):
    def log_message(self, *a):  # keep the run's output readable
        pass

    def note(self, line):
        with open(f"{work}/requests.log", "a", encoding="utf-8") as f:
            f.write(line + "\n")

    def mode(self):
        path = f"{work}/stub-mode"
        if not os.path.exists(path):
            return ""
        return open(path, encoding="utf-8").read().strip()

    def refuse_foreign_origin(self):
        # same_site: an absent Origin passes; a foreign one is refused before
        # credentials, counts or writes.
        origin = self.headers.get("Origin")
        if origin is not None and origin != expected_origin:
            write_json(self, 403, {"detail": "The Origin does not match this instance"})
            return True
        return False

    def do_GET(self):
        self.note(f"GET {self.path} Origin={self.headers.get('Origin')}")
        if self.path == "/api/health/ready":
            write_json(self, 200, {"database": True, "processor_leader": True})
        else:
            write_json(self, 404, {"detail": "no such route"})

    def do_POST(self):
        length = int(self.headers.get("Content-Length") or 0)
        body = json.loads(self.rfile.read(length) or b"{}")
        username = body.get("username", "")
        self.note(f"POST {self.path} Origin={self.headers.get('Origin')} user={username}")
        if self.path == "/__test__/reset":
            failures.clear()
            self.send_response(204)
            self.end_headers()
            return
        if self.path == "/api/auth/login/totp":
            if self.refuse_foreign_origin():
                return
            if self.mode() == "probe-429":
                write_json(self, 429, {"detail": "Too many attempts; try again later."})
                return
            if self.mode() == "proxy-403":
                self.send_response(403)
                self.send_header("Content-Type", "text/html")
                self.end_headers()
                self.wfile.write(b"<html><body>Forbidden</body></html>")
                return
            if self.mode() == "proxy-401":
                write_json(self, 401, {"detail": "Authentication required"})
                return
            has_code = body.get("code") is not None
            has_recovery = body.get("recovery_code") is not None
            if has_code == has_recovery:
                write_json(self, 422, {"detail": "Send either code or recovery_code"})
                return
            record_failure("")
            audit("failed-login user=challenge")
            write_json(self, 401, {"detail": "Sign in again", "captcha_required": needs_captcha("")})
            return
        if self.path == "/api/auth/login":
            if self.refuse_foreign_origin():
                return
            if self.mode() == "sign-in-429":
                write_json(self, 429, {"detail": "Too many attempts; try again later."})
                return
            if self.mode() == "proxy-401":
                write_json(self, 401, {"detail": "Authentication required"})
                return
            if needs_captcha(username) and not body.get("captcha"):
                audit(f"captcha-required user={username}")
                write_json(self, 401, {"detail": "Solve the captcha and try again", "captcha_required": True})
                return
            if os.path.exists(password_path(username, "disabled")) or os.path.exists(password_path(username, "federated")):
                record_failure(username)
                audit(f"failed-login user={username}")
                write_json(self, 401, {"detail": "Invalid username or password", "captcha_required": needs_captcha(username)})
                return
            expected = expected_password(username)
            if expected is None or body.get("password") != expected:
                record_failure(username)
                audit(f"failed-login user={username}")
                write_json(self, 401, {"detail": "Invalid username or password", "captcha_required": needs_captcha(username)})
                return
            clear_username_failures(username)
            if os.path.exists(password_path(username, "totp")):
                audit(f"totp-required user={username}")
                write_json(self, 200, {"status": "totp_required", "ticket": "ticket-" + username})
                return
            force = os.path.exists(password_path(username, "force-change")) and not os.path.exists(password_path(username, "current-password"))
            audit(f"login-ok user={username}")
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            # Path=/ is what the real session cookie carries (the contract's
            # __Host- prefix form requires it); without it curl scopes the
            # cookie to /api/auth and the token mint would never see it.
            self.send_header("Set-Cookie", f"flakeradar_session=sess-{username}; HttpOnly; Path=/")
            self.end_headers()
            self.wfile.write(json.dumps({
                "status": "ok",
                "user": {
                    "id": 1, "username": username,
                    "access_level": "admin", "all_repos": True, "repos": [],
                    "must_change_password": force,
                    "totp_enabled": False,
                },
            }).encode())
        elif self.path == "/api/account/password":
            # Cookie writes need a matching Origin, also when it is absent.
            if self.headers.get("Origin") != expected_origin:
                write_json(self, 403, {"detail": "A cookie-authenticated write needs a matching Origin"})
                return
            user = session_user(self.headers.get("Cookie"))
            expected = expected_password(user) if user else None
            if expected is None or body.get("current_password") != expected:
                write_json(self, 403, {"detail": "wrong current password"})
                return
            with open(password_path(user, "current-password"), "w", encoding="utf-8") as f:
                f.write(body["new_password"] + "\n")
            with open(password_path(user, "new-password"), "w", encoding="utf-8") as f:
                f.write(body["new_password"] + "\n")
            self.send_response(204)
            self.end_headers()
        elif self.path == "/api/admin/tokens":
            if self.headers.get("Origin") != expected_origin:
                write_json(self, 403, {"detail": "A cookie-authenticated write needs a matching Origin"})
                return
            if "flakeradar_session=" not in (self.headers.get("Cookie") or ""):
                write_json(self, 401, {"detail": "no valid credential"})
                return
            with open(f"{work}/token-body.json", "w", encoding="utf-8") as f:
                f.write(json.dumps(body))
            write_json(self, 200, {
                "token": {"id": 7, "name": body["name"], "status": "active"},
                "secret": "flkr_test_secret_0123456789abcdef",
            })
        else:
            write_json(self, 404, {"detail": "no such route"})

ThreadingHTTPServer(("127.0.0.1", port), Handler).serve_forever()
PY
server_pid=$!
sleep 0.5

reset_stub() {
  curl -sS --max-time 5 -X POST "$base_url/__test__/reset" \
    -H "Content-Type: application/json" --data '{}' -o /dev/null
}

# --- The fake binary: `admin create` records its stdin, and a bare invocation serves --
fakebin="$work/flakeradar"
cat >"$fakebin" <<EOF
#!/usr/bin/env bash
printf '%s\\n' "\$*" >>"$work/argv.log"
if [ "\${1:-}" = "admin" ]; then
  last=""
  for arg in "\$@"; do last="\$arg"; done
  password="\$(cat)"
  if [ -e "$work/user-\$last" ]; then
    printf "creating User '%s': a User named '%s' already exists\\n" "\$last" "\$last"
    exit 1
  fi
  : > "$work/user-\$last"
  printf '%s\\n' "\$password" > "$work/cli-password-\$last"
else
  sleep 300
fi
EOF
chmod +x "$fakebin"

# --- The fake container command: exec does not apply ENTRYPOINT ---------------
# The stand-in refuses a prefix that does not name /flakeradar, as docker exec
# would fail to find an "admin" executable inside the distroless image.
fakecontainer="$work/fake-docker"
cat >"$fakecontainer" <<EOF
#!/usr/bin/env bash
printf '%s\\n' "\$*" >>"$work/container-argv.log"
while [ "\$#" -gt 0 ] && [ "\$1" != "/flakeradar" ]; do shift; done
if [ "\${1:-}" != "/flakeradar" ]; then
  printf 'exec: admin: executable file not found in \$PATH\\n' >&2
  exit 127
fi
shift
if [ "\${1:-}" != "admin" ] || [ "\${2:-}" != "create" ]; then
  exit 1
fi
last="\${3:-unknown}"
password="\$(cat)"
if [ -e "$work/user-\$last" ]; then
  printf "creating User '%s': a User named '%s' already exists\\n" "\$last" "\$last"
  exit 1
fi
: > "$work/user-\$last"
printf '%s\\n' "\$password" > "$work/cli-password-\$last"
EOF
chmod +x "$fakecontainer"

# --- 1. Binary mode with the default password file and a forced change --------
default_cwd="$work/default-cwd"
mkdir -p "$default_cwd"
touch "$work/force-change-force-admin"
out="$(
  cd "$default_cwd" || exit 1
  "$script" --base-url "$base_url" --binary "$fakebin" \
    --database-url "postgresql://localhost/fr-test" \
    --admin-user "force-admin" --token-name "ci" --access write --all-repos \
    2>"$work/err-default.log"
)"
code=$?

check "binary mode exits 0" "0" "$code"
check "stdout is exactly the secret" "flkr_test_secret_0123456789abcdef" "$out"
check "stdout carries exactly one line" "1" "$(printf '%s\n' "$out" | wc -l | tr -d '[:space:]')"

default_file="$default_cwd/flakeradar-admin-password.txt"
if [ -f "$default_file" ]; then
  pass "the default admin password file exists in the current directory"
else
  fail "the default admin password file was not created"
fi
check "the default password file mode is 0600" "600" "$(mode_of "$default_file")"
if [ -f "$work/current-password-force-admin" ]; then
  pass "the forced password change happened"
else
  fail "no forced password change happened"
fi
if [ -f "$work/new-password-force-admin" ]; then
  pass "the stub stored the new password"
else
  fail "the stub received no new password"
fi
if cmp -s "$default_file" "$work/current-password-force-admin"; then
  pass "the password file holds the new password after the forced change"
else
  fail "the password file does not hold the new password"
fi
if cmp -s "$work/cli-password-force-admin" "$work/current-password-force-admin"; then
  fail "the forced password change did not replace the initial password"
else
  pass "the forced password change replaced the initial password"
fi
if grep -qF "flakeradar-admin-password.txt" "$work/err-default.log"; then
  pass "stderr names the default password file"
else
  fail "stderr did not name the default password file"
fi

# The initial generated password went to the CLI's stdin, never its argv.
if [ -s "$work/cli-password-force-admin" ]; then
  pass "the CLI received the generated password on stdin"
else
  fail "the CLI received no password on stdin"
fi
if grep -qF "$(cat "$work/cli-password-force-admin")" "$work/argv.log"; then
  fail "a generated password leaked into the CLI's argv"
else
  pass "no generated password in the CLI's argv"
fi
if grep -q "admin create force-admin" "$work/argv.log"; then
  pass "the CLI created the requested admin"
else
  fail "the CLI never created the admin"
fi
# No secret or password in stderr, request URLs, or argv.
leaked=0
for secret in "$(cat "$work/cli-password-force-admin")" "$(cat "$work/current-password-force-admin")" "flkr_test_secret_0123456789abcdef"; do
  if [ -n "$secret" ] && grep -qF "$secret" "$work/err-default.log" "$work/requests.log" "$work/argv.log"; then
    leaked=1
  fi
done
if [ "$leaked" -eq 0 ]; then
  pass "no password or token secret in stderr, requests or argv"
else
  fail "a password or token secret leaked to stderr, requests or argv"
fi
if grep -q "POST /api/auth/login Origin=http://127.0.0.1:$port user=force-admin" "$work/requests.log"; then
  pass "login carries the matching Origin"
else
  fail "login did not carry the matching Origin"
fi
# One sign-in after the create, which asks for the change, and one on the new
# password: two sign-in requests for the forced-change run.
check "login ran twice for the forced change" "2" \
  "$(grep -c 'POST /api/auth/login.*user=force-admin' "$work/requests.log")"

token_body="$(cat "$work/token-body.json" 2>/dev/null || echo "{}")"
check "the token name" "ci" "$(printf '%s' "$token_body" | jq -r .name)"
check "the token access" "write" "$(printf '%s' "$token_body" | jq -r .access_level)"
check "the token scope" "true" "$(printf '%s' "$token_body" | jq -r .all_repos)"
check "the token repos are empty for all-repos" "[]" "$(printf '%s' "$token_body" | jq -c .repos)"
expires_at="$(printf '%s' "$token_body" | jq -r .expires_at)"
expiry_days="$(jq -rn --arg at "$expires_at" '(($at | fromdateiso8601) - now) / 86400 | round')"
check "the default token expiry is 365 days" "365" "$expiry_days"

# --- 2. Container mode with an existing password file and no forced change ----
existing_file="$work/existing-admin-password.txt"
printf '%s\n' 'Existing-Pass-1!' > "$existing_file"
chmod 600 "$existing_file"
cp "$existing_file" "$work/existing-before.txt"
out2="$("$script" --base-url "$base_url" \
  --container-cmd "$fakecontainer compose exec -T flakeradar /flakeradar" \
  --admin-user "container-admin" --token-name "smoke" --access read \
  --repo "demo/shop" --repo "demo/other" --token-expires 30 \
  --admin-password-file "$existing_file" 2>"$work/err-container.log")"
code2=$?
check "container mode exits 0" "0" "$code2"
check "container mode mints the secret" "flkr_test_secret_0123456789abcdef" "$out2"
if grep -qF "/flakeradar admin create container-admin" "$work/container-argv.log"; then
  pass "container mode ran the CLI after /flakeradar in the prefix"
else
  fail "container mode never reached the CLI after /flakeradar"
fi
if cmp -s "$existing_file" "$work/existing-before.txt"; then
  pass "the existing password file was not overwritten"
else
  fail "the existing password file changed"
fi
check "the existing password file keeps mode 0600" "600" "$(mode_of "$existing_file")"
if cmp -s "$work/cli-password-container-admin" "$existing_file"; then
  pass "the existing password reached the CLI on stdin"
else
  fail "the existing password did not reach the CLI"
fi
# The create first, then one sign-in: no probe attempt.
check "container mode signs in once with no forced change" "1" \
  "$(grep -c 'POST /api/auth/login.*user=container-admin' "$work/requests.log")"
check "only the forced case changed a password" "1" \
  "$(grep -c 'POST /api/account/password' "$work/requests.log")"
body2="$(cat "$work/token-body.json")"
check "the scoped repos" '["demo/shop","demo/other"]' "$(printf '%s' "$body2" | jq -c .repos)"
check "the scoped access" "read" "$(printf '%s' "$body2" | jq -r .access_level)"
body2_expiry="$(printf '%s' "$body2" | jq -r .expires_at)"
body2_days="$(jq -rn --arg at "$body2_expiry" '(($at | fromdateiso8601) - now) / 86400 | round')"
check "the chosen token expiry is 30 days" "30" "$body2_days"
if grep -qF "Existing-Pass-1!" "$work/err-container.log" "$work/container-argv.log" "$work/requests.log"; then
  fail "the existing password leaked to stderr, container argv or requests"
else
  pass "the existing password stayed out of stderr, container argv and requests"
fi

# A prefix without /flakeradar fails, as docker exec would in the image.
wrong_file="$work/wrong-prefix-password.txt"
"$script" --base-url "$base_url" --container-cmd "$fakecontainer compose exec -T flakeradar" \
  --access write --all-repos --admin-user "wrong-prefix-admin" --admin-password-file "$wrong_file" \
  >/dev/null 2>"$work/err-wrong-prefix.log"
wrong_code=$?
if [ "$wrong_code" -ne 0 ]; then
  pass "a container prefix without /flakeradar fails"
else
  fail "a container prefix without /flakeradar succeeded"
fi
if grep -qF "ends with /flakeradar" "$work/err-wrong-prefix.log"; then
  pass "the failed prefix error names /flakeradar"
else
  fail "the failed prefix error does not name /flakeradar"
fi

# --- 3. Binary mode with a missing explicit password file ---------------------
generated_dir="$work/generated-dir"
mkdir -p "$generated_dir"
generated_file="$generated_dir/admin-password.txt"
out3="$("$script" --base-url "$base_url" --binary "$fakebin" \
  --database-url "postgresql://localhost/fr-test" \
  --admin-user "file-admin" --token-name "first" --access write --all-repos \
  --token-expires never \
  --admin-password-file "$generated_file" 2>"$work/err-file.log")"
code3=$?
check "explicit file mode exits 0" "0" "$code3"
check "explicit file mode mints the secret" "flkr_test_secret_0123456789abcdef" "$out3"
if [ -f "$generated_file" ]; then
  pass "the explicit password file was created"
else
  fail "the explicit password file was not created"
fi
check "the explicit password file mode is 0600" "600" "$(mode_of "$generated_file")"
if cmp -s "$generated_file" "$work/cli-password-file-admin"; then
  pass "the explicit password file matches the password sent to the CLI"
else
  fail "the explicit password file does not match the CLI password"
fi
if grep -qF "$generated_file" "$work/err-file.log"; then
  pass "stderr names the explicit password file"
else
  fail "stderr did not name the explicit password file"
fi
body3="$(cat "$work/token-body.json")"
check "explicit file mode signs in once with no forced change" "1" \
  "$(grep -c 'POST /api/auth/login.*user=file-admin' "$work/requests.log")"
check "the explicit file token name" "first" "$(printf '%s' "$body3" | jq -r .name)"
check "the explicit file token access" "write" "$(printf '%s' "$body3" | jq -r .access_level)"
check "a never-expiring token sends null" "null" "$(printf '%s' "$body3" | jq -c .expires_at)"

# --- 3a. A mismatched Origin is refused before anything is created ----------
# The stub (like the real server) expects the origin http://127.0.0.1:PORT,
# while --base-url says localhost. Readiness ignores the Origin, so the script
# must discover the mismatch with its origin probe before it writes a password
# file or creates the User.
origin_file="$work/origin-admin-password.txt"
token_requests_before="$(grep -c 'POST /api/admin/tokens' "$work/requests.log" || true)"
out_origin="$("$script" --base-url "http://localhost:$port" --binary "$fakebin" \
  --database-url "postgresql://localhost/fr-test" \
  --admin-user "origin-admin" --token-name "origin-probe" --access read --all-repos \
  --admin-password-file "$origin_file" 2>"$work/err-origin.log")"
code_origin=$?
if [ "$code_origin" -ne 0 ]; then
  pass "a mismatched Origin exits non-zero"
else
  fail "a mismatched Origin succeeded"
fi
if [ -z "$out_origin" ]; then
  pass "a mismatched Origin prints no token"
else
  fail "a mismatched Origin printed a token"
fi
if grep -qF "The Origin does not match this instance" "$work/err-origin.log"; then
  pass "a mismatched Origin is refused clearly"
else
  fail "a mismatched Origin is not refused clearly"
fi
if grep -qF "Set --base-url to match FLAKERADAR_PUBLIC_URL" "$work/err-origin.log"; then
  pass "the Origin refusal tells the user to match FLAKERADAR_PUBLIC_URL"
else
  fail "the Origin refusal does not tell the user to match FLAKERADAR_PUBLIC_URL"
fi
if grep -qF "unset FLAKERADAR_PUBLIC_URL" "$work/err-origin.log"; then
  fail "the Origin refusal suggests unsetting FLAKERADAR_PUBLIC_URL"
else
  pass "the Origin refusal does not suggest unsetting FLAKERADAR_PUBLIC_URL"
fi
if grep -qF "without it the server accepts only http://HOST" "$work/err-origin.log"; then
  pass "the Origin refusal explains why an https install needs FLAKERADAR_PUBLIC_URL"
else
  fail "the Origin refusal does not explain why an https install needs FLAKERADAR_PUBLIC_URL"
fi
if [ ! -e "$origin_file" ]; then
  pass "a mismatched Origin creates no password file"
else
  fail "a mismatched Origin created a password file"
fi
check "a mismatched Origin creates no admin" "0" \
  "$(grep -c 'admin create origin-admin' "$work/argv.log" || true)"
check "a mismatched Origin mints no token" "$token_requests_before" \
  "$(grep -c 'POST /api/admin/tokens' "$work/requests.log" || true)"

# --- 3b. A rerun signs in and skips admin create ---------------------------
rerun_file="$work/rerun-admin-password.txt"
printf '%s\n' 'Rerun-Pass-1!' > "$rerun_file"
chmod 600 "$rerun_file"
failed_before="$(grep -c '^failed-login ' "$work/audit.log" 2>/dev/null || true)"
captcha_before="$(grep -c '^captcha-required ' "$work/audit.log" 2>/dev/null || true)"
out5="$("$script" --base-url "$base_url" --binary "$fakebin" \
  --database-url "postgresql://localhost/fr-test" \
  --admin-user "rerun-admin" --token-name "rerun-one" --access read --all-repos \
  --admin-password-file "$rerun_file" 2>"$work/err-rerun1.log")"
code5=$?
check "the first rerun-admin run exits 0" "0" "$code5"
check "the first rerun-admin run mints the secret" "flkr_test_secret_0123456789abcdef" "$out5"
check "the first rerun-admin run created the User once" "1" \
  "$(grep -c 'admin create rerun-admin' "$work/argv.log")"

for run in two three; do
  out_run="$("$script" --base-url "$base_url" --binary "$fakebin" \
    --database-url "postgresql://localhost/fr-test" \
    --admin-user "rerun-admin" --token-name "rerun-$run" --access read --all-repos \
    --admin-password-file "$rerun_file" 2>"$work/err-rerun-$run.log")"
  run_code=$?
  check "the $run run exits 0" "0" "$run_code"
  check "the $run run mints the secret" "flkr_test_secret_0123456789abcdef" "$out_run"
done
check "a rerun does not create the User again" "3" \
  "$(grep -c 'admin create rerun-admin' "$work/argv.log")"
if grep -qF "User 'rerun-admin' already exists" "$work/err-rerun-two.log" &&
  grep -qF "the password in '$rerun_file' signs in as 'rerun-admin'; no change made" "$work/err-rerun-two.log"; then
  pass "a rerun says the User exists and the password signs in"
else
  fail "a rerun did not say the User exists and the password signs in"
fi
body6="$(cat "$work/token-body.json")"
check "a rerun mints the requested token" "rerun-three" "$(printf '%s' "$body6" | jq -r .name)"
check "three runs in a row write no failed-login Audit entry" "$failed_before" \
  "$(grep -c '^failed-login ' "$work/audit.log" 2>/dev/null || true)"
check "three runs in a row ask for no captcha" "$captcha_before" \
  "$(grep -c '^captcha-required ' "$work/audit.log" 2>/dev/null || true)"
if grep -q "captcha" "$work/err-rerun1.log" "$work/err-rerun-two.log" "$work/err-rerun-three.log"; then
  fail "a run in a row mentions a captcha"
else
  pass "no run in a row mentions a captcha"
fi

# An existing User with another password is refused clearly, without a change.
wrong_pass_file="$work/rerun-wrong-password.txt"
printf '%s\n' 'Wrong-Pass-1!' > "$wrong_pass_file"
chmod 600 "$wrong_pass_file"
cp "$wrong_pass_file" "$work/wrong-before.txt"
out7="$("$script" --base-url "$base_url" --binary "$fakebin" \
  --database-url "postgresql://localhost/fr-test" \
  --admin-user "rerun-admin" --token-name "rerun-wrong" --access read --all-repos \
  --admin-password-file "$wrong_pass_file" 2>"$work/err-rerun-wrong.log")"
code7=$?
if [ "$code7" -ne 0 ]; then
  pass "an existing User with another password exits non-zero"
else
  fail "an existing User with another password succeeded"
fi
if [ -z "$out7" ]; then
  pass "the refused rerun prints no token"
else
  fail "the refused rerun printed a token"
fi
if grep -qF "User 'rerun-admin' already exists, but the password in '$wrong_pass_file' does not sign in" "$work/err-rerun-wrong.log"; then
  pass "the refused rerun names the User and password file"
else
  fail "the refused rerun does not give a clear refusal"
fi
if grep -qF "admin reset-password rerun-admin" "$work/err-rerun-wrong.log"; then
  pass "the refusal names the way to set the password"
else
  fail "the refusal does not name the reset command"
fi
if grep -qF "disabled" "$work/err-rerun-wrong.log" &&
  grep -qF "Federated User" "$work/err-rerun-wrong.log"; then
  pass "the refusal names a disabled or Federated User as possibilities"
else
  fail "the refusal does not name a disabled or Federated User"
fi
check "the wrong-password attempt tried admin create once" "4" \
  "$(grep -c 'admin create rerun-admin' "$work/argv.log")"
if cmp -s "$work/cli-password-rerun-admin" "$rerun_file"; then
  pass "the refused rerun did not overwrite the existing User password"
else
  fail "the refused rerun overwrote the existing User password"
fi
if cmp -s "$wrong_pass_file" "$work/wrong-before.txt"; then
  pass "the refused rerun leaves the password file unchanged"
else
  fail "the refused rerun changed the password file"
fi

# --- 3c. The Origin probe and error messages ---------------------------------
# A proxy's HTML 403 is not an Origin mismatch on this instance, and a proxy's
# 401 is not proof that the Origin matches: neither may create a password file
# or a User.
for proxy_mode in proxy-403 proxy-401; do
  printf '%s\n' "$proxy_mode" > "$work/stub-mode"
  proxy_file="$work/$proxy_mode-password.txt"
  proxy_user="$proxy_mode-admin"
  "$script" --base-url "$base_url" --binary "$fakebin" \
    --database-url "postgresql://localhost/fr-test" \
    --admin-user "$proxy_user" --token-name "proxy" --access read --all-repos \
    --admin-password-file "$proxy_file" >/dev/null 2>"$work/err-$proxy_mode.log"
  proxy_code=$?
  if [ "$proxy_code" -ne 0 ]; then
    pass "a $proxy_mode probe answer fails the script"
  else
    fail "a $proxy_mode probe answer succeeded"
  fi
  if grep -qF "Could not confirm the Origin" "$work/err-$proxy_mode.log"; then
    pass "a $proxy_mode probe answer is reported as an unconfirmed Origin"
  else
    fail "a $proxy_mode probe answer is not reported as an unconfirmed Origin"
  fi
  if grep -qF "FLAKERADAR_PUBLIC_URL" "$work/err-$proxy_mode.log"; then
    fail "a $proxy_mode probe answer is blamed on FLAKERADAR_PUBLIC_URL"
  else
    pass "a $proxy_mode probe answer does not blame FLAKERADAR_PUBLIC_URL"
  fi
  if [ ! -e "$proxy_file" ]; then
    pass "a $proxy_mode probe answer creates no password file"
  else
    fail "a $proxy_mode probe answer created a password file"
  fi
  check "a $proxy_mode probe answer creates no admin" "0" \
    "$(grep -c "admin create $proxy_user" "$work/argv.log" || true)"
done
rm -f "$work/stub-mode"

# The second step refuses the probe before tickets, counts or Audit entries.
if grep -q 'POST /api/auth/login/totp Origin=' "$work/requests.log"; then
  pass "the Origin probe used the second-step route"
else
  fail "the Origin probe did not use the second-step route"
fi
if grep -q 'POST /api/auth/login.*user=origin-probe' "$work/requests.log"; then
  fail "the script still probes the password login route"
else
  pass "the script never probes the password login route"
fi

# --- 3d. A second factor, a disabled User and a Federated User ---------------
reset_stub
totp_file="$work/totp-password.txt"
printf '%s\n' 'Totp-Pass-1!' > "$totp_file"
chmod 600 "$totp_file"
"$script" --base-url "$base_url" --binary "$fakebin" \
  --database-url "postgresql://localhost/fr-test" \
  --admin-user "totp-admin" --token-name "totp-one" --access read --all-repos \
  --admin-password-file "$totp_file" >/dev/null 2>"$work/err-totp1.log"
check "the totp-admin setup exits 0" "0" "$?"
touch "$work/totp-totp-admin"
out_totp="$("$script" --base-url "$base_url" --binary "$fakebin" \
  --database-url "postgresql://localhost/fr-test" \
  --admin-user "totp-admin" --token-name "totp-two" --access read --all-repos \
  --admin-password-file "$totp_file" 2>"$work/err-totp2.log")"
totp_code=$?
if [ "$totp_code" -ne 0 ] && [ -z "$out_totp" ]; then
  pass "a second factor stops the script without a token"
else
  fail "a second factor did not stop the script without a token"
fi
if grep -qF "second factor" "$work/err-totp2.log" &&
  grep -qF -- "--clear-2fa" "$work/err-totp2.log"; then
  pass "a second factor gets a clear message with the way to clear it"
else
  fail "a second factor does not get a clear message"
fi
rm -f "$work/totp-totp-admin"

for kind in disabled federated; do
  reset_stub
  kind_file="$work/$kind-password.txt"
  printf '%s\n' 'Kind-Pass-1!' > "$kind_file"
  chmod 600 "$kind_file"
  "$script" --base-url "$base_url" --binary "$fakebin" \
    --database-url "postgresql://localhost/fr-test" \
    --admin-user "$kind-admin" --token-name "$kind-one" --access read --all-repos \
    --admin-password-file "$kind_file" >/dev/null 2>"$work/err-${kind}1.log"
  check "the $kind-admin setup exits 0" "0" "$?"
  touch "$work/$kind-$kind-admin"
  cp "$kind_file" "$work/$kind-before.txt"
  out_kind="$("$script" --base-url "$base_url" --binary "$fakebin" \
    --database-url "postgresql://localhost/fr-test" \
    --admin-user "$kind-admin" --token-name "$kind-two" --access read --all-repos \
    --admin-password-file "$kind_file" 2>"$work/err-${kind}2.log")"
  kind_code=$?
  if [ "$kind_code" -ne 0 ] && [ -z "$out_kind" ]; then
    pass "a $kind User stops the script without a token"
  else
    fail "a $kind User did not stop the script without a token"
  fi
  if grep -qF "disabled" "$work/err-${kind}2.log" &&
    grep -qF "Federated User" "$work/err-${kind}2.log" &&
    grep -qF "reset-password $kind-admin" "$work/err-${kind}2.log"; then
    pass "a $kind User gets a clear message that names both possible kinds"
  else
    fail "a $kind User does not get a clear message"
  fi
  if cmp -s "$kind_file" "$work/$kind-before.txt"; then
    pass "a $kind User leaves the password file unchanged"
  else
    fail "a $kind User changed the password file"
  fi
done

# --- 3e. A captcha_required refusal is named clearly -------------------------
reset_stub
captcha_file="$work/captcha-password.txt"
printf '%s\n' 'Captcha-Pass-1!' > "$captcha_file"
chmod 600 "$captcha_file"
"$script" --base-url "$base_url" --binary "$fakebin" \
  --database-url "postgresql://localhost/fr-test" \
  --admin-user "captcha-admin" --token-name "captcha-one" --access read --all-repos \
  --admin-password-file "$captcha_file" >/dev/null 2>"$work/err-captcha1.log"
check "the captcha-admin setup exits 0" "0" "$?"
for _ in 1 2 3; do
  curl -sS --max-time 5 -X POST "$base_url/api/auth/login" \
    -H "Origin: $base_url" -H "Content-Type: application/json" \
    --data '{"username":"captcha-trigger","password":"wrong-password"}' \
    -o /dev/null
done
out_captcha="$("$script" --base-url "$base_url" --binary "$fakebin" \
  --database-url "postgresql://localhost/fr-test" \
  --admin-user "captcha-admin" --token-name "captcha-two" --access read --all-repos \
  --admin-password-file "$captcha_file" 2>"$work/err-captcha2.log")"
captcha_code=$?
if [ "$captcha_code" -ne 0 ] && [ -z "$out_captcha" ]; then
  pass "a captcha_required login stops the script without a token"
else
  fail "a captcha_required login did not stop the script without a token"
fi
if grep -qF "captcha_required" "$work/err-captcha2.log" &&
  grep -qF "Wait 15 minutes" "$work/err-captcha2.log"; then
  pass "a captcha_required login gets a clear message"
else
  fail "a captcha_required login does not get a clear message"
fi

# --- 3f. A throttled probe and sign-in are named clearly ---------------------
reset_stub
printf '%s\n' "probe-429" > "$work/stub-mode"
probe_429_file="$work/probe-429-password.txt"
probe_429_out="$("$script" --base-url "$base_url" --binary "$fakebin" \
  --database-url "postgresql://localhost/fr-test" \
  --admin-user "probe-429-admin" --token-name "probe-429" --access read --all-repos \
  --admin-password-file "$probe_429_file" 2>"$work/err-probe-429.log")"
probe_429_code=$?
if [ "$probe_429_code" -ne 0 ] && [ -z "$probe_429_out" ]; then
  pass "a throttled probe stops the script without a token"
else
  fail "a throttled probe did not stop the script without a token"
fi
if grep -qF "Origin probe at $base_url/api/auth/login/totp is throttled (HTTP 429:" "$work/err-probe-429.log" &&
  grep -qF "Wait, then run the script again" "$work/err-probe-429.log" &&
  grep -qF "Nothing was created" "$work/err-probe-429.log"; then
  pass "a throttled probe gets a clear message"
else
  fail "a throttled probe does not get a clear message"
fi
if [ ! -e "$probe_429_file" ]; then
  pass "a throttled probe creates no password file"
else
  fail "a throttled probe created a password file"
fi
check "a throttled probe creates no admin" "0" \
  "$(grep -c 'admin create probe-429-admin' "$work/argv.log" || true)"
rm -f "$work/stub-mode"

token_requests_before="$(grep -c 'POST /api/admin/tokens' "$work/requests.log" || true)"
printf '%s\n' "sign-in-429" > "$work/stub-mode"
sign_in_429_file="$work/sign-in-429-password.txt"
sign_in_429_out="$("$script" --base-url "$base_url" --binary "$fakebin" \
  --database-url "postgresql://localhost/fr-test" \
  --admin-user "sign-in-429-admin" --token-name "sign-in-429" --access read --all-repos \
  --admin-password-file "$sign_in_429_file" 2>"$work/err-sign-in-429.log")"
sign_in_429_code=$?
if [ "$sign_in_429_code" -ne 0 ] && [ -z "$sign_in_429_out" ]; then
  pass "a throttled sign-in stops the script without a token"
else
  fail "a throttled sign-in did not stop the script without a token"
fi
if grep -qF "the sign-in is throttled (HTTP 429:" "$work/err-sign-in-429.log" &&
  grep -qF "Wait, then run the script again" "$work/err-sign-in-429.log" &&
  grep -qF "No token was created" "$work/err-sign-in-429.log"; then
  pass "a throttled sign-in gets a clear message"
else
  fail "a throttled sign-in does not get a clear message"
fi
check "a throttled sign-in mints no token" "$token_requests_before" \
  "$(grep -c 'POST /api/admin/tokens' "$work/requests.log" || true)"
check "a throttled sign-in still created the admin once" "1" \
  "$(grep -c 'admin create sign-in-429-admin' "$work/argv.log" || true)"
rm -f "$work/stub-mode"

# Options without a default fail before the server is touched.
for case_args in \
  "--all-repos:--access read|write is required" \
  "--access write:--all-repos or --repo PATH is required" \
  "--access write --all-repos --repo demo/shop:give either --all-repos or --repo, not both" \
  "--access write --all-repos --token-expires 0:--token-expires must be a positive number of days or never"; do
  case_opts="${case_args%%:*}"
  expected_text="${case_args#*:}"
  # shellcheck disable=SC2086
  "$script" --base-url "$base_url" --binary "$fakebin" \
    --database-url "postgresql://localhost/fr-test" --admin-user "missing-admin" \
    --admin-password-file "$work/missing-password.txt" $case_opts \
    >/dev/null 2>"$work/err-missing.log"
  missing_code=$?
  if [ "$missing_code" -ne 0 ]; then
    pass "a missing or invalid token option fails ($case_opts)"
  else
    fail "a missing or invalid token option succeeded ($case_opts)"
  fi
  if grep -qF -- "$expected_text" "$work/err-missing.log"; then
    pass "the error names the required token option ($case_opts)"
  else
    fail "the error does not name the required token option ($case_opts)"
  fi
done

if grep -qx 'flakeradar-admin-password.txt' "$repo_root/.gitignore"; then
  pass ".gitignore names the default admin password file"
else
  fail ".gitignore does not name the default admin password file"
fi

# --- 4. A dead install fails clearly, quickly ---------------------------------
"$script" --base-url "http://127.0.0.1:1" --container-cmd "$fakecontainer x" \
  --access write --all-repos --admin-user nobody --ready-timeout 2 --admin-password-file "$work/dead-password.txt" \
  >/dev/null 2>"$work/fail.log"
code4=$?
if [ "$code4" -ne 0 ]; then pass "a dead install exits non-zero"; else fail "a dead install exited 0"; fi
if grep -q "FAIL" "$work/fail.log"; then pass "a dead install explains itself on stderr"; else fail "no clear error for a dead install"; fi
if [ ! -e "$work/dead-password.txt" ]; then pass "a failed start creates no password file"; else fail "a failed start created a password file"; fi

# --- 5. Origin enforcement is real: a mismatched Origin gets 403 -------------
refused="$(printf '{"username":"x","password":"y"}' |
  curl -sS --max-time 5 -X POST "$base_url/api/auth/login" \
    -H "Origin: http://evil.example" -H "Content-Type: application/json" --data @- \
    -o /dev/null -w '%{http_code}')"
check "the stub refuses a mismatched Origin with 403" "403" "$refused"

reset_stub
no_origin_code="$(printf '{"username":"x","password":"y"}' |
  curl -sS --max-time 5 -X POST "$base_url/api/auth/login" \
    -H "Content-Type: application/json" --data @- \
    -o "$work/no-origin.json" -w '%{http_code}')"
check "the stub lets a login with no Origin pass same_site" "401" "$no_origin_code"
check "the 401 body carries captcha_required" "false" \
  "$(jq -r '.captcha_required' "$work/no-origin.json")"
probe_no_origin="$(printf '{"ticket":"x"}' |
  curl -sS --max-time 5 -X POST "$base_url/api/auth/login/totp" \
    -H "Content-Type: application/json" --data @- \
    -o "$work/probe-no-origin.json" -w '%{http_code}')"
check "the stub lets the second-step probe pass same_site with no Origin" "422" "$probe_no_origin"
check "the second-step probe answers the code detail" "Send either code or recovery_code" \
  "$(jq -r '.detail' "$work/probe-no-origin.json")"

if [ "$failures" -ne 0 ]; then
  printf 'bootstrap-auth test: %s assertion(s) failed\n' "$failures" >&2
  exit 1
fi
printf 'bootstrap-auth test: all assertions passed\n'
