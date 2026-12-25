#!/usr/bin/env bash
# Run the formal proofs the way .github/workflows/proofs.yml runs them.
#
# Usage: scripts/proofs.sh [kani|verus|tla|all] [argument...]
#   kani [--crate CRATE] [--jobs N] [--list-crates]
#                              every crate with a #[cfg(kani)] harness; --jobs N
#                              runs N harnesses at a time (the server crate needs 1)
#   verus                                proofs/verus/check.sh
#   tla [name-filter]                    proofs/tla/check.sh
#   all                                  the three in turn
#
# A tool comes from its variable, or from the PATH when the variable is unset:
#   VERUS            the verus binary (the release proofs/verus/check.sh pins)
#   TLA2TOOLS_JAR    tla2tools.jar, the TLA+ tools (the tlaplus v1.7.4 release)
#   JAVA             the Java 21 binary that runs TLC
#   KANI_VERSION     the Kani release the harnesses were written for (0.69.0)
#   LANES, TLC_WORKERS, TLC_HEAP  what proofs/tla/check.sh reads
# A missing tool is named with how to install it, and the exit code is 2. A
# proof that fails gives 1.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

KANI_VERSION="${KANI_VERSION:-0.69.0}"
VERUS="${VERUS:-verus}"
missing=0
jobs=()

usage() {
  sed -n '/^# Usage:/,/^# A tool/p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//' >&2
}

# Every crate directory below crates/ whose sources hold a Kani harness.
kani_crates() {
  local dir
  for dir in crates/*/src; do
    if grep -rqs --include='*.rs' 'kani::proof' "$dir"; then
      basename "${dir%/src}"
    fi
  done
}

run_kani() {
  if ! cargo kani --version >/dev/null 2>&1; then
    printf 'Kani is missing. Install it with:\n' >&2
    printf '  cargo install --locked --version %s kani-verifier\n' "$KANI_VERSION" >&2
    printf '  cargo kani setup\n' >&2
    return 2
  fi
  local found
  found=$(cargo kani --version 2>&1 | sed -nE 's/^[^0-9]*([0-9]+\.[0-9]+\.[0-9]+).*/\1/p' | head -1)
  if [ "$found" != "$KANI_VERSION" ]; then
    printf 'warning: Kani %s is installed, the harnesses were written for %s\n' \
      "${found:-unknown}" "$KANI_VERSION" >&2
  fi
  if [ "$#" -eq 0 ]; then
    printf 'No crate below crates/ has a Kani harness.\n'
    return 0
  fi
  local crate
  for crate in "$@"; do
    printf '== Kani: %s\n' "$crate"
    if [ "$crate" = flakeradar ] && [ "${#jobs[@]}" -eq 0 ]; then
      # Two string harnesses of the server crate exceed 4 GB side by side.
      jobs=(-j 1)
    fi
    cargo kani -p "$crate" -Z stubbing "${jobs[@]}"
  done
}

run_verus() {
  if ! command -v "$VERUS" >/dev/null 2>&1; then
    printf 'Verus is missing. Install the pinned release outside the repository:\n' >&2
    printf '  curl -fsSLO https://github.com/verus-lang/verus/releases/download/release%%2F0.2026.12.20.7c69201/verus-0.2026.12.20.7c69201-x86-linux.zip\n' >&2
    printf '  mkdir -p ~/.local/opt/verus && unzip verus-0.2026.12.20.7c69201-x86-linux.zip -d ~/.local/opt/verus\n' >&2
    printf '  VERUS=~/.local/opt/verus/verus-x86-linux/verus scripts/proofs.sh verus\n' >&2
    printf 'It needs the toolchain rust-toolchain.toml names: rustup toolchain install 1.100.1\n' >&2
    return 2
  fi
  VERUS="$VERUS" proofs/verus/check.sh
}

run_tla() {
  if [ -z "${TLA2TOOLS_JAR:-}" ] || [ ! -f "$TLA2TOOLS_JAR" ]; then
    printf 'TLA+ tools are missing. Set TLA2TOOLS_JAR to tla2tools.jar (the tlaplus v1.7.4 release):\n' >&2
    printf '  curl -fsSLO https://github.com/tlaplus/tlaplus/releases/download/v1.7.4/tla2tools.jar\n' >&2
    printf '  TLA2TOOLS_JAR=~/tla2tools.jar scripts/proofs.sh tla\n' >&2
    return 2
  fi
  if ! command -v "${JAVA:-java}" >/dev/null 2>&1; then
    printf 'Java is missing. Install a Java 21 runtime and set JAVA to its java binary:\n' >&2
    printf '  JAVA=/path/to/jdk-21/bin/java scripts/proofs.sh tla\n' >&2
    return 2
  fi
  proofs/tla/check.sh "$@"
}

# Runs each tool that is installed, then fails with 1 when a proof failed and
# with 2 when a tool was missing.
run_all() {
  local failed=0 code all=()
  while IFS= read -r line; do all+=("$line"); done < <(kani_crates)
  run_kani "${all[@]}" || {
    code=$?
    if [ "$code" -eq 2 ]; then missing=1; else failed=1; fi
  }
  run_verus || {
    code=$?
    if [ "$code" -eq 2 ]; then missing=1; else failed=1; fi
  }
  run_tla "$@" || {
    code=$?
    if [ "$code" -eq 2 ]; then missing=1; else failed=1; fi
  }
  [ "$failed" -eq 0 ] || return 1
  [ "$missing" -eq 0 ] || return 2
}

tool="${1:-}"
[ $# -eq 0 ] || shift
crates=()
while [ "$tool" = kani ] && [ $# -gt 0 ]; do
  case "$1" in
    --crate) crates+=("$2"); shift 2 ;;
    --jobs) jobs=(-j "$2"); shift 2 ;;
    --list-crates) kani_crates; exit 0 ;;
    *) printf 'unknown argument for kani: %s\n\n' "$1" >&2; usage; exit 2 ;;
  esac
done

case "$tool" in
  kani)
    if [ "${#crates[@]}" -eq 0 ]; then
      while IFS= read -r line; do crates+=("$line"); done < <(kani_crates)
    fi
    run_kani "${crates[@]}"
    ;;
  verus) run_verus ;;
  tla) run_tla "$@" ;;
  all) run_all "$@" ;;
  *) usage; exit 2 ;;
esac
