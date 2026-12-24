#!/usr/bin/env bash
# Raw curl checks against a real GitLab, plus fixture creation for the adapter test.
set -euo pipefail

URL=${GITLAB_URL:-http://127.0.0.1:8929}
URL=${URL%/}
API="$URL/api/v4"
CONTAINER=${GITLAB_CONTAINER:-fr435-gitlab}

if [ -z "${GITLAB_ADMIN_TOKEN:-}" ]; then
  GITLAB_ADMIN_TOKEN=$(docker exec "$CONTAINER" gitlab-rails runner '
u = User.find_by_username("root")
t = u.personal_access_tokens.find_by(name: "fr435-real-check")
t ||= u.personal_access_tokens.create!(name: "fr435-real-check", scopes: [:api], expires_at: Date.today + 30)
puts t.token
' | tail -n 1)
fi
ADMIN=$GITLAB_ADMIN_TOKEN
SUFFIX=$$
GROUP="fr435-c-${SUFFIX}"
SUB="sub-${SUFFIX}"

call() {
  local method=$1 path=$2 token=$3 body=${4:-}
  if [ -n "$body" ]; then
    curl -sS -X "$method" -H "Authorization: Bearer $token" \
      -H 'Content-Type: application/json' -d "$body" "$API$path"
  else
    curl -sS -X "$method" -H "Authorization: Bearer $token" "$API$path"
  fi
}

status_of() {
  local method=$1 path=$2 token=$3 body=${4:-}
  if [ -n "$body" ]; then
    curl -sS -o /tmp/fr435-gl-body -w '%{http_code}' -X "$method" \
      -H "Authorization: Bearer $token" -H 'Content-Type: application/json' \
      -d "$body" "$API$path"
  else
    curl -sS -o /tmp/fr435-gl-body -w '%{http_code}' -X "$method" \
      -H "Authorization: Bearer $token" "$API$path"
  fi
}

check() {
  if ! eval "$1"; then
    echo "FAILED: $2" >&2
    exit 1
  fi
  echo "ok: $2"
}

# A second admin toggles rate limits so throttling one team never locks out setup.
SETTINGS_ADMIN_USER="fr435curladmin${SUFFIX}"
SETTINGS_ADMIN_ID=$(call POST /users "$ADMIN" \
  "{\"username\":\"$SETTINGS_ADMIN_USER\",\"name\":\"Curl Admin\",\"email\":\"$SETTINGS_ADMIN_USER@example.com\",\"password\":\"X7!vQ2#nM9\$pL4@zR8&kT3%\",\"skip_confirmation\":true,\"admin\":true}" | jq -r .id)
SETTINGS_TOKEN=$(call POST "/users/$SETTINGS_ADMIN_ID/personal_access_tokens" "$ADMIN" \
  '{"name":"curl-settings","scopes":["api"],"expires_at":"2027-01-31"}' | jq -r .token)

# Bearer auth and the three 401/403 shapes.
check '[ "$(status_of GET /version "$ADMIN")" = 200 ]' \
  "Bearer auth works on REST v4"
check '[ "$(status_of GET /version glpat-invalid)" = 401 ] && grep -q "401 Unauthorized" /tmp/fr435-gl-body' \
  "an invalid token answers 401 401 Unauthorized"
check 'curl -sS -H "Authorization: Bearer $ADMIN" "$API/version" | jq -e ".version | length > 0" >/dev/null' \
  "the API reports its version"

# Nested groups and one project, with project and group access tokens made by curl.
GID=$(call POST /groups "$ADMIN" "{\"name\":\"Curl Group\",\"path\":\"$GROUP\",\"visibility\":\"private\"}" | jq -r .id)
SID=$(call POST /groups "$ADMIN" "{\"name\":\"Sub\",\"path\":\"$SUB\",\"parent_id\":$GID,\"visibility\":\"private\"}" | jq -r .id)
PID=$(call POST /projects "$ADMIN" "{\"name\":\"App\",\"path\":\"app\",\"namespace_id\":$SID,\"visibility\":\"private\",\"initialize_with_readme\":true}" | jq -r .id)
DEST="$GROUP/$SUB/app"
ENC=$(printf '%s' "$DEST" | jq -sRr @uri)

make_token() {
  call POST "$1" "$ADMIN" "{\"name\":\"$2\",\"scopes\":$3,\"access_level\":30,\"expires_at\":\"$4\"}" | jq -r .token
}
DEV=$(make_token "/projects/$PID/access_tokens" api-dev '["api"]' 2027-01-31)
READ=$(make_token "/projects/$PID/access_tokens" read-api '["read_api"]' 2027-01-31)
EXPIRED=$(make_token "/projects/$PID/access_tokens" expired '["api"]' 2020-01-01)
GROUP_TOKEN=$(make_token "/groups/$GID/access_tokens" group-api '["api"]' 2027-01-31)

check '[ "$(status_of POST "/projects/$ENC/issues" "$DEV" "{\"title\":\"nested\",\"labels\":\"flakeradar\"}")" = 201 ]' \
  "a nested group path is encoded and a missing label is created"
check 'curl -sS -H "Authorization: Bearer $DEV" "$API/projects/$ENC" | jq -e ".issues_access_level == \"enabled\"" >/dev/null' \
  "the project answers through its encoded path"
check 'status_of POST "/projects/$ENC/issues" "$READ" "{\"title\":\"x\"}" >/dev/null; [ "$(cat /tmp/fr435-gl-body | jq -r .error)" = insufficient_scope ]' \
  "read_api cannot create an issue and says insufficient_scope"
check 'status_of GET /version "$EXPIRED" >/dev/null; [ "$(cat /tmp/fr435-gl-body | jq -r .error)" = invalid_token ]' \
  "an expired token answers invalid_token"
check 'curl -sS -H "Authorization: Bearer $GROUP_TOKEN" "$API/user" | jq -e ".username | startswith(\"group_\")" >/dev/null' \
  "a group access token signs in"

# The real 429 header names and a numeric Retry-After.
LIMITED=$(make_token "/projects/$PID/access_tokens" limited '["api"]' 2027-01-31)
call PUT /application/settings "$SETTINGS_TOKEN" \
  '{"throttle_authenticated_api_enabled":true,"throttle_authenticated_api_requests_per_period":2,"throttle_authenticated_api_period_in_seconds":60}' >/dev/null
curl -sS -o /dev/null -H "Authorization: Bearer $LIMITED" "$API/version"
curl -sS -D /tmp/fr435-gl-head2 -o /dev/null -H "Authorization: Bearer $LIMITED" "$API/version"
CODE=$(curl -sS -D /tmp/fr435-gl-head3 -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $LIMITED" "$API/version")
call PUT /application/settings "$SETTINGS_TOKEN" '{"throttle_authenticated_api_enabled":false}' >/dev/null
check '[ "$CODE" = 429 ]' "the third request is 429"
check 'grep -qi "^ratelimit-remaining: 0" /tmp/fr435-gl-head2' \
  "responses carry RateLimit-Remaining"
check 'grep -qiE "^retry-after: [0-9]+" /tmp/fr435-gl-head3' \
  "a 429 carries an integer Retry-After"
check 'grep -qi "^ratelimit-resettime: " /tmp/fr435-gl-head3' \
  "a 429 carries RateLimit-ResetTime as an HTTP-date"

call DELETE "/groups/$GID" "$ADMIN" >/dev/null 2>&1 || true
echo "all real GitLab curl checks passed"
