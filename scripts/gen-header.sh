#!/bin/bash
# Regenerates Sources/CLightWriteFFI/include/lightwrite_ffi.h from ffi/src with cbindgen.
# --check: fail if the committed header differs from a fresh generation (changes nothing).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
HEADER="$ROOT/Sources/CLightWriteFFI/include/lightwrite_ffi.h"
WANT="0.29.4"
if ! command -v cbindgen >/dev/null; then
    echo "cbindgen not found: cargo install cbindgen --version $WANT --locked" >&2
    exit 1
fi
HAVE="$(cbindgen --version | awk '{print $2}')"
if [ "$HAVE" != "$WANT" ]; then
    echo "cbindgen $HAVE found, $WANT expected: cargo install cbindgen --version $WANT --locked --force" >&2
    exit 1
fi
TMP="$(mktemp)"
trap 'rm -f "$TMP"' EXIT
cbindgen --quiet --config "$ROOT/ffi/cbindgen.toml" --crate lightwrite-ffi --output "$TMP" "$ROOT/ffi"
if [ "${1:-}" = "--check" ]; then
    if ! cmp -s "$TMP" "$HEADER"; then
        diff -u "$HEADER" "$TMP" >&2 || true
        echo "lightwrite_ffi.h is out of date: run scripts/gen-header.sh" >&2
        exit 1
    fi
elif ! cmp -s "$TMP" "$HEADER"; then
    cp "$TMP" "$HEADER"
    echo "updated ${HEADER#"$ROOT"/}"
fi
