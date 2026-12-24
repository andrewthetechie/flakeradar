#!/usr/bin/env bash
# Check the standard-library Tracker plugin sample and the deliberately broken
# plugins through the FlakeRadar binary's `tracker check` command.
#
# Usage: scripts/tracker-plugin-check.sh [PATH-TO-FLAKERADAR]
# The binary defaults to $FLAKERADAR_BIN or ./target/release/flakeradar.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SAMPLE="$ROOT/samples/tracker-plugin/python/plugin.py"
BROKEN="$ROOT/crates/flakeradar/tests/fixtures/plugins/broken_plugin.py"
BIN="${1:-${FLAKERADAR_BIN:-$ROOT/target/release/flakeradar}}"

if [[ ! -x "$BIN" ]]; then
  echo "error: FlakeRadar binary not found or not executable: $BIN" >&2
  exit 1
fi
if [[ ! -f "$SAMPLE" || ! -f "$BROKEN" ]]; then
  echo "error: plugin sample or broken plugin fixture is missing" >&2
  exit 1
fi

TMP="$(mktemp -d)"
PID=""
URL=""
TOKEN="$(python3 -c 'import secrets; print(secrets.token_urlsafe(24))')"

stop_plugin() {
  if [[ -n "$PID" ]]; then
    kill "$PID" 2>/dev/null || true
    wait "$PID" 2>/dev/null || true
    PID=""
  fi
  URL=""
}

cleanup() {
  stop_plugin
  rm -rf "$TMP"
}
trap cleanup EXIT

start_plugin() {
  local script="$1"
  shift
  local log="$TMP/listen.log"
  : > "$log"
  PLUGIN_TOKEN="$TOKEN" python3 -u "$script" --port 0 "$@" >/dev/null 2>"$log" &
  PID=$!
  URL=""
  local i
  for i in $(seq 1 100); do
    if grep -q '^Listening on http://' "$log" 2>/dev/null; then
      URL="$(sed -n 's/^Listening on \(http[^ ]*\).*/\1/p' "$log" | head -n 1)"
      break
    fi
    if ! kill -0 "$PID" 2>/dev/null; then
      break
    fi
    sleep 0.1
  done
  if [[ -z "$URL" ]]; then
    echo "error: plugin did not start: $script $*" >&2
    cat "$log" >&2
    exit 1
  fi
}

run_good() {
  local output status
  start_plugin "$SAMPLE"
  if output="$(printf '%s\n' "$TOKEN" | "$BIN" tracker check "$URL" --destination QA 2>&1)"; then
    status=0
  else
    status=$?
  fi
  stop_plugin
  if [[ "$status" -ne 0 ]]; then
    echo "error: tracker check failed on the sample plugin (exit $status)" >&2
    printf '%s\n' "$output" >&2
    exit 1
  fi
  if ! grep -Fq 'PASS: FlakeRadar Python sample implements FlakeRadar tracker plugin contract v1' <<<"$output"; then
    echo "error: tracker check did not print the sample pass line" >&2
    printf '%s\n' "$output" >&2
    exit 1
  fi
  if grep -Fq "$TOKEN" <<<"$output"; then
    echo "error: the token reached the tracker check output" >&2
    exit 1
  fi
  echo "sample plugin: pass"
}

run_usage() {
  local label="$1"
  shift
  local output status
  if output="$("$@" </dev/null 2>&1)"; then status=0; else status=$?; fi
  if [[ "$status" -ne 2 ]]; then
    echo "error: $label exited $status, expected 2" >&2
    printf '%s\n' "$output" >&2
    exit 1
  fi
  echo "usage error $label: exit 2"
}

run_fault() {
  local fault="$1"
  local expected="$2"
  local output status
  start_plugin "$BROKEN" --fault "$fault"
  if output="$(printf '%s\n' "$TOKEN" | "$BIN" tracker check "$URL" --destination QA 2>&1)"; then
    status=0
  else
    status=$?
  fi
  stop_plugin
  if [[ "$status" -ne 1 ]]; then
    echo "error: broken plugin $fault exited $status, expected 1" >&2
    printf '%s\n' "$output" >&2
    exit 1
  fi
  if ! grep -Fq "$expected" <<<"$output"; then
    echo "error: broken plugin $fault did not print $expected" >&2
    printf '%s\n' "$output" >&2
    exit 1
  fi
  if grep -Fq "$TOKEN" <<<"$output"; then
    echo "error: the token reached the tracker check output for $fault" >&2
    exit 1
  fi
  echo "broken plugin $fault: failed at $expected"
}

python3 -m unittest discover -s "$ROOT/samples/tracker-plugin/python" -v

run_good
run_usage "bad address" "$BIN" tracker check 'ftp://127.0.0.1:1' --destination QA
run_usage "empty destination" "$BIN" tracker check http://127.0.0.1:9 --destination ''
# The token is read before any request, so nothing needs to listen on port 9.
if output="$(printf '\n' | "$BIN" tracker check http://127.0.0.1:9 --destination QA 2>&1)"; then status=0; else status=$?; fi
if [[ "$status" -ne 2 ]]; then
  echo "error: empty token exited $status, expected 2" >&2
  printf '%s\n' "$output" >&2
  exit 1
fi
echo "usage error empty token: exit 2"
run_fault contract-version 'FAIL describe:'
run_fault bad-limits 'FAIL describe:'
run_fault no-auth 'FAIL describe auth:'
run_fault create-503 'FAIL create issue:'
run_fault create-malformed 'FAIL create issue:'
run_fault idempotency-duplicate 'FAIL create issue idempotency:'
run_fault bad-url 'FAIL create issue:'
run_fault comment-500 'FAIL comment:'
run_fault comment-limit-accepted 'FAIL comment body limit:'
run_fault comment-limit-400 'FAIL comment body limit:'
run_fault find-outside-destination 'FAIL find missing issue:'
run_fault states-mismatch 'FAIL read states:'
run_fault states-guess 'FAIL read states:'
run_fault close-wrong-state 'FAIL close completed:'
run_fault problem-html 'FAIL find missing issue:'

echo "all Tracker plugin checks passed"
