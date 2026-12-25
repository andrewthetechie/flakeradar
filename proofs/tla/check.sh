#!/usr/bin/env bash
# Runs every TLC configuration in this folder and compares the outcome with the
# "\* EXPECT" line of the configuration. Downloads nothing. Takes tla2tools v1.7.4 and v1.8.0.
#   TLA2TOOLS_JAR=/path/tla2tools.jar [JAVA=/path/bin/java] ./check.sh [filter]
# LANES configurations run side by side (default 4), each with TLC_WORKERS
# workers (2) and at most TLC_HEAP of Java heap (768m).
set -euo pipefail

# One configuration: writes its result line to $work/<name>.result.
run_one() {
  local name module expect property start code=0 seconds states ok=no
  name=$(basename "$1" .cfg)
  module=${name%%.*}
  read -r _ _ expect property <"$1"
  start=$(date +%s.%N)
  # TLC writes its error traces into the directory it runs from, so that is
  # the temporary one, never this folder. TLC also unpacks its standard modules
  # into java.io.tmpdir, so each run has its own: in a shared one a run can read
  # a module that another run is still writing.
  mkdir "$work/$name.tmp"
  (cd "$work" && "$JAVA" -XX:+UseParallelGC "-Xmx${TLC_HEAP:-768m}" "-Djava.io.tmpdir=$work/$name.tmp" -cp "$TLA2TOOLS_JAR" \
    tlc2.TLC -workers "${TLC_WORKERS:-2}" -metadir "$work/$name" \
    -config "$dir/$1" "$dir/$module.tla") >"$work/$name.log" 2>&1 || code=$?
  seconds=$(awk -v a="$start" -v b="$(date +%s.%N)" 'BEGIN { print b - a }')
  states=$(sed -nE 's/.* ([0-9]+) distinct states found.*/\1/p' "$work/$name.log" | tail -1)
  case $expect in
    pass) if [[ $code == 0 ]]; then ok=yes; fi ;;
    violation)
      if grep -qE "Invariant $property is violated|Temporal propert(y $property was|ies were) violated|Action property $property is violated" "$work/$name.log"; then ok=yes; fi ;;
  esac
  printf '%-44s %-4s expect=%-9s %-24s states=%-9s %.1fs\n' \
    "$name" "$([[ $ok == yes ]] && echo ok || echo FAIL)" "$expect" "$property" "$states" "$seconds" \
    >"$work/$name.result"
}

: "${TLA2TOOLS_JAR:?set TLA2TOOLS_JAR to the path of tla2tools.jar}"
TLA2TOOLS_JAR=$(realpath "$TLA2TOOLS_JAR")
JAVA=${JAVA:-java}
cd "$(dirname "$0")"
dir=$PWD
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export TLA2TOOLS_JAR JAVA work dir
export -f run_one

configs=(cfg/*"${1:-}"*.cfg)
# The longest ones start first, so no lane is left alone with one at the end.
ordered=()
for cfg in "${configs[@]}"; do
  case $cfg in
    */LastAdmin.* | */OAuth.safety* | */SignIn.broken-no-user-lock*) ordered=("$cfg" "${ordered[@]}") ;;
    *) ordered+=("$cfg") ;;
  esac
done
# A lane that dies leaves no result, which the loop below counts as a failure.
printf '%s\0' "${ordered[@]}" | xargs -0 -n 1 -P "${LANES:-4}" bash -c 'run_one "$1"' _ || true

failed=0
for cfg in "${configs[@]}"; do
  name=$(basename "$cfg" .cfg)
  if [[ -f $work/$name.result ]]; then
    cat "$work/$name.result"
  else
    printf '%-44s FAIL no result\n' "$name"
  fi
  if ! grep -q " ok " "$work/$name.result" 2>/dev/null; then
    failed=1
    tail -40 "$work/$name.log" 2>/dev/null || true
  fi
  if [[ -n ${TLC_LOGS:-} ]]; then cp "$work/$name.log" "$TLC_LOGS/" 2>/dev/null || true; fi
done
exit "$failed"
