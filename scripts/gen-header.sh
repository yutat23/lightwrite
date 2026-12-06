#!/bin/bash
# Regenerates Sources/CLightWriteFFI/include/lightwrite_ffi.h from ffi/src with cbindgen.
# --check: fail if the committed header differs from a fresh generation (changes nothing).
# --if-available: without cbindgen $WANT, keep the committed header with a warning (app builds).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
HEADER="$ROOT/Sources/CLightWriteFFI/include/lightwrite_ffi.h"
WANT="0.29.4"
unavailable() {
    if [ "${1:-}" = "--if-available" ]; then
        echo "warning: $2; using the committed header" >&2
        exit 0
    fi
    echo "$2" >&2
    exit 1
}
if ! command -v cbindgen >/dev/null; then
    unavailable "${1:-}" "cbindgen not found: cargo install cbindgen --version $WANT --locked"
fi
# A cbindgen that does not run counts as a different version.
HAVE="$(cbindgen --version 2>/dev/null | awk '{print $2}')" || HAVE=""
if [ -z "$HAVE" ]; then
    unavailable "${1:-}" "cbindgen does not run: cargo install cbindgen --version $WANT --locked --force"
elif [ "$HAVE" != "$WANT" ]; then
    unavailable "${1:-}" "cbindgen $HAVE found, $WANT expected: cargo install cbindgen --version $WANT --locked --force"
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
