#!/bin/bash
# Builds the Rust core's static library (target/swift/release/liblightwrite_ffi.a) that Swift
# targets link (Package.swift looks there), and regenerates the C header. The archive includes
# PCRE2, the app's only copy.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
LIB="$ROOT/target/swift/release/liblightwrite_ffi.a"
before="$(stat -f %m:%z "$LIB" 2>/dev/null || true)"
# The same minimum macOS as Package.swift, for the C code (PCRE2) too; cc defaults to this Mac's version.
export MACOSX_DEPLOYMENT_TARGET=14.0
cargo build --manifest-path "$ROOT/Cargo.toml" -p lightwrite-ffi --release --target-dir "$ROOT/target/swift"
"$ROOT/scripts/gen-header.sh" --if-available
# SwiftPM does not notice a changed archive, so touch a source of the C target to force a relink.
if [ "$(stat -f %m:%z "$LIB")" != "$before" ]; then
    touch "$ROOT/Sources/CLightWriteFFI/shim.c"
fi
