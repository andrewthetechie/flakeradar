#!/usr/bin/env bash
# Test scripts/bootstrap-auth.sh against a small stub that follows the auth
# contract (issue 430): open readiness, login with a matching Origin and a
# Set-Cookie, the forced password change, and a token mint that answers
# {token, secret} once. The assertions cover the contract the script depends
# on, and the guarantees the brief demands:
#
#   - stdout is exactly one line, the flkr_ secret, nothing else
#   - the generated passwords reach the CLI on standard input, never argv
#   - no secret appears in the script's stderr or in any request URL
#   - login carries a matching Origin; a mismatched Origin is refused
#   - the forced password change sends the generated pair and re-logs in
#   - the token mint carries the cookie, the Origin, name, access and Repos
#   - both modes work: a binary path and a container command
#   - a dead install fails clearly
#
# Needs bash, curl, jq and python3 (the stub's standard-library server).
set -uo pipefail

cd "$(dirname "$0")" || exit 1
script="./bootstrap-auth.sh"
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

port=$((23456 + RANDOM % 2000))
base_url="http://127.0.0.1:$port"

# --- The stub: a python standard-library server following the contract -------
python3 - "$port" "$work" <<'PY' &
import json
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

port, work = int(sys.argv[1]), sys.argv[2]
state = {"password_changed": False}

def write_json(h, code, body):
    h.send_response(code)
    h.send_header("Content-Type", "application/json")
    h.end_headers()
    h.wfile.write(json.dumps(body).encode())

class Handler(BaseHTTPRequestHandler):
    def log_message(self, *a):  # keep the run's output readable
        pass

    def note(self, line):
        with open(f"{work}/requests.log", "a", encoding="utf-8") as f:
            f.write(line + "\n")

    def do_GET(self):
        self.note(f"GET {self.path} Origin={self.headers.get('Origin')}")
        if self.path == "/api/health/ready":
            write_json(self, 200, {"database": True, "processor_leader": True})
        else:
            write_json(self, 404, {"detail": "no such route"})

    def do_POST(self):
        length = int(self.headers.get("Content-Length") or 0)
        body = json.loads(self.rfile.read(length) or b"{}")
        self.note(f"POST {self.path} Origin={self.headers.get('Origin')}")
        with open(f"{work}/bodies.log", "a", encoding="utf-8") as f:
            f.write(f"{self.path}\t{json.dumps(body)}\n")
        if not self.headers.get("Origin") == f"http://127.0.0.1:{port}":
            write_json(self, 403, {"detail": "cookie writes need a matching Origin"})
            return
        if self.path == "/api/auth/login":
            cookie = "sess-after-change" if state["password_changed"] else "sess-first"
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            # Path=/ is what the real session cookie carries (the contract's
            # __Host- prefix form requires it); without it curl scopes the
            # cookie to /api/auth and the token mint would never see it.
            self.send_header("Set-Cookie", f"flakeradar_session={cookie}; HttpOnly; Path=/")
            self.end_headers()
            self.wfile.write(json.dumps({
                "status": "ok",
                "user": {
                    "id": 1, "username": body["username"],
                    "access_level": "admin", "all_repos": True, "repos": [],
                    "must_change_password": not state["password_changed"],
                    "totp_enabled": False,
                },
            }).encode())
        elif self.path == "/api/account/password":
            marker = open(f"{work}/admin-password", encoding="utf-8").read().strip()
            if body["current_password"] != marker:
                write_json(self, 403, {"detail": "wrong current password"})
                return
            state["password_changed"] = True
            open(f"{work}/new-password", "w", encoding="utf-8").write(body["new_password"])
            self.send_response(204)
            self.end_headers()
        elif self.path == "/api/admin/tokens":
            if "flakeradar_session=" not in (self.headers.get("Cookie") or ""):
                write_json(self, 401, {"detail": "no valid credential"})
                return
            open(f"{work}/token-body.json", "w", encoding="utf-8").write(json.dumps(body))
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

# --- The fake binary: `admin create` records its stdin; bare invocation serves --
fakebin="$work/flakeradar"
cat >"$fakebin" <<EOF
#!/usr/bin/env bash
printf '%s\n' "\$*" >>"$work/argv.log"
case "\${1:-}" in
  admin) cat >"$work/admin-password" ;;
  *) sleep 300 ;;  # the "server": the bootstrap script backgrounds this
esac
EOF
chmod +x "$fakebin"

# --- The fake container command: a prefix that runs the CLI -------------------
fakecontainer="$work/fake-docker"
cat >"$fakecontainer" <<EOF
#!/usr/bin/env bash
# A stand-in for "docker compose exec -T app": the CLI invocation is what
# follows the prefix — "admin create <user>" lands at the end of the args —
# and standard input flows through. \$work is baked in at write time, since
# the test's variable is not exported into this script.
printf '%s\n' "\$*" >>"$work/container-argv.log"
args=("\$@")
last="\${args[\${#args[@]}-2]}"
if [ "\$last" = "admin" ]; then cat >"$work/container-admin-password"; fi
EOF
chmod +x "$fakecontainer"

# --- 1. Binary mode: bootstrap a fresh install --------------------------------
out="$("$script" --base-url "$base_url" --binary "$fakebin" \
  --database-url "postgresql://localhost/fr-test" \
  --admin-user "bootstrap-admin" --token-name "ci" --access write 2>"$work/err.log")"
code=$?

check "binary mode exits 0" "0" "$code"
check "stdout is exactly the secret" "flkr_test_secret_0123456789abcdef" "$out"
check "stdout carries exactly one line" "1" "$(printf '%s\n' "$out" | wc -l | tr -d '[:space:]')"

# The generated admin password went to the CLI's stdin, never its argv.if [ -s "$work/admin-password" ]; then pass "the CLI received the generated password on stdin"; else fail "the CLI received no password on stdin"; fi
if grep -qF "$(cat "$work/admin-password")" "$work/argv.log"; then
  fail "a generated password leaked into the CLI's argv"
else
  pass "no generated password in the CLI's argv"
fi
if grep -q "admin create bootstrap-admin" "$work/argv.log"; then pass "the CLI created the requested admin"; else fail "the CLI never created the admin"; fi

# No secret or password anywhere in stderr, in request URLs, or in paths.
if grep -qF "$(cat "$work/admin-password")" "$work/err.log" "$work/requests.log"; then
  fail "a generated password leaked to stderr or a request URL"
else
  pass "no generated password on stderr or in request URLs"
fi
if grep -qF "flkr_test_secret" "$work/err.log" "$work/requests.log"; then
  fail "the token secret leaked to stderr or a request URL"
else
  pass "the token secret is not on stderr or in request URLs"
fi

# Login: matching Origin, then the forced password change with the same Origin.
if grep -q "POST /api/auth/login Origin=http://127.0.0.1:$port" "$work/requests.log"; then pass "login carries the matching Origin"; else fail "login did not carry the matching Origin"; fi
if [ -f "$work/new-password" ]; then pass "the forced password change sent a new password"; else fail "no forced password change happened"; fi
check "login ran twice (after the password change)" "2" \
  "$(grep -c 'POST /api/auth/login' "$work/requests.log")"

# The token mint carried name, access, scope and the session cookie.
token_body="$(cat "$work/token-body.json" 2>/dev/null || echo "{}")"
check "the token name" "ci" "$(printf '%s' "$token_body" | jq -r .name)"
check "the token access" "write" "$(printf '%s' "$token_body" | jq -r .access_level)"
check "the token scope" "true" "$(printf '%s' "$token_body" | jq -r .all_repos)"

# --- 2. Container mode: scoped token, stdin through the prefix ------------------
out2="$("$script" --base-url "$base_url" --container-cmd "$fakecontainer compose exec -T app" \
  --admin-user "bootstrap-admin" --token-name "smoke" --access read \
  --repo "demo/shop" --repo "demo/other" 2>"$work/err2.log")"
code2=$?
check "container mode exits 0" "0" "$code2"
check "container mode mints the secret" "flkr_test_secret_0123456789abcdef" "$out2"
body2="$(cat "$work/token-body.json")"
check "the scoped repos" '["demo/shop","demo/other"]' "$(printf '%s' "$body2" | jq -c .repos)"
check "the scoped access" "read" "$(printf '%s' "$body2" | jq -r .access_level)"
if grep -q "admin create bootstrap-admin" "$work/container-argv.log"; then pass "container mode ran the CLI through the prefix"; else fail "container mode never reached the CLI"; fi

# --- 3. A dead install fails clearly, quickly -----------------------------------
"$script" --base-url "http://127.0.0.1:1" --container-cmd "$fakecontainer x" \
  --admin-user nobody --ready-timeout 2 >/dev/null 2>"$work/fail.log"
code3=$?
if [ "$code3" -ne 0 ]; then pass "a dead install exits non-zero"; else fail "a dead install exited 0"; fi
if grep -q "FAIL" "$work/fail.log"; then pass "a dead install explains itself on stderr"; else fail "no clear error for a dead install"; fi

# --- 4. Origin enforcement is real: a mismatched Origin is refused ---------------
refused="$(printf '{"username":"x","password":"y"}' |
  curl -sS --max-time 5 -X POST "$base_url/api/auth/login" \
    -H "Origin: http://evil.example" -H "Content-Type: application/json" --data @- \
    -o /dev/null -w '%{http_code}')"
check "the stub refuses a mismatched Origin with 403" "403" "$refused"

if [ "$failures" -ne 0 ]; then
  printf 'bootstrap-auth test: %s assertion(s) failed\n' "$failures" >&2
  exit 1
fi
printf 'bootstrap-auth test: all assertions passed\n'
