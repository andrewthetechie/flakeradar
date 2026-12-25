#!/usr/bin/env bash
# Verify the Verus proofs and check that each copied function still matches
# the flakeradar-core source it comes from.
#
# Usage: VERUS=/path/to/verus proofs/verus/check.sh
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
VERUS=${VERUS:-verus}
PINNED_VERSION=0.2026.12.20.7c69201

if ! command -v "$VERUS" >/dev/null 2>&1 && [ ! -x "$VERUS" ]; then
    echo "verus not found: set VERUS to the Verus binary" >&2
    exit 1
fi

version=$("$VERUS" --version 2>&1 || true)
if ! printf '%s\n' "$version" | grep -q "Version: $PINNED_VERSION"; then
    echo "wrong Verus version: expected $PINNED_VERSION" >&2
    printf '%s\n' "$version" | sed 's/^/  /' >&2
    exit 1
fi

cd "$ROOT"
python3 proofs/verus/check_copies.py

for proof in \
    proofs/verus/scoring.rs \
    proofs/verus/text.rs \
    proofs/verus/auth.rs \
    proofs/verus/group_mapping.rs \
    proofs/verus/app.rs \
    proofs/verus/multipart.rs \
    proofs/verus/caller.rs
do
    echo "verifying $proof"
    timeout 5m "$VERUS" --crate-type=lib --triggers-mode silent "$proof"
done

echo "all Verus proofs verified"
