#!/bin/bash
# Builds the Rust core's static library (target/swift/release/liblightwrite_ffi.a) that Swift
# targets link (Package.swift looks there), and regenerates the C header. It has its own target
# directory: a workspace-wide `cargo build` unifies features and would put a second copy of PCRE2
# (the core's bundled one) into the archive.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
LIB="$ROOT/target/swift/release/liblightwrite_ffi.a"
before="$(stat -f %m:%z "$LIB" 2>/dev/null || true)"
cargo build --manifest-path "$ROOT/Cargo.toml" -p lightwrite-ffi --release --target-dir "$ROOT/target/swift"
"$ROOT/scripts/gen-header.sh"
# SwiftPM does not notice a changed archive, so touch a source of the C target to force a relink.
if [ "$(stat -f %m:%z "$LIB")" != "$before" ]; then
    touch "$ROOT/Sources/CLightWriteFFI/shim.c"
fi
