#!/usr/bin/env bash
# Runs a FlakeRadar binary against the real OpenTelemetry Collector with the
# sample configuration, and checks that a span and a log record arrive.
#
# Usage: FLAKERADAR_DATABASE_URL=... scripts/otel-collector-test.sh <binary>
set -euo pipefail

binary=${1:?usage: otel-collector-test.sh <flakeradar binary>}
: "${FLAKERADAR_DATABASE_URL:?set it to an empty or FlakeRadar database}"
root=$(cd "$(dirname "$0")/.." && pwd)
image=otel/opentelemetry-collector:0.167.0
collector="flakeradar-otel-test-$$"
port=${FLAKERADAR_PORT:-18765}
server=

# shellcheck disable=SC2329 # the trap calls it
cleanup() {
  if [ -n "$server" ]; then kill "$server" 2>/dev/null || true; fi
  docker rm --force "$collector" >/dev/null 2>&1 || true
}
trap cleanup EXIT

# The sample prints a count for each batch; the test needs the records.
docker run --detach --name "$collector" --publish 127.0.0.1::4318 \
  --volume "$root/samples/otel/collector.yaml:/etc/otelcol/config.yaml:ro" \
  "$image" --config /etc/otelcol/config.yaml \
  --set exporters.debug.verbosity=detailed >/dev/null
endpoint="http://$(docker port "$collector" 4318/tcp | head -n 1)"

OTEL_EXPORTER_OTLP_ENDPOINT="$endpoint" FLAKERADAR_PORT="$port" "$binary" serve &
server=$!

for _ in $(seq 1 120); do
  if curl --silent --fail "http://127.0.0.1:$port/api/health/ready" >/dev/null; then break; fi
  sleep 0.5
done
curl --silent --fail "http://127.0.0.1:$port/api/auth/state" >/dev/null

# A stop sends what is queued.
kill "$server"
wait "$server"
server=

received=
for _ in $(seq 1 40); do
  received=$(docker logs "$collector" 2>&1)
  if grep -q 'GET /api/auth/state' <<<"$received" &&
    grep -q 'flakeradar listening' <<<"$received"; then
    echo "the collector received a span and a log record"
    exit 0
  fi
  sleep 0.5
done
echo "the collector did not receive both a span and a log record:" >&2
printf '%s\n' "$received" >&2
exit 1
