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
# Cargo's encoded flags preserve spaces in checkout and user directory names.
flags=("--remap-path-prefix=$HOME=/home" "--remap-path-prefix=$(rustc --print sysroot)=/toolchain"
       "--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo" "--remap-path-prefix=$ROOT=/lightwrite")
export CARGO_ENCODED_RUSTFLAGS="$(IFS=$'\x1f'; echo "${flags[*]}")"
# Restrict remapping to target code. Build scripts and proc macros run on the host.
triple="$(rustc -vV | awk '$1 == "host:" {print $2}')"
cargo build --locked --manifest-path "$ROOT/Cargo.toml" -p lightwrite-ffi --release --target "$triple" --target-dir "$ROOT/target/swift"
mkdir -p "$(dirname "$LIB")"
artifact="$ROOT/target/swift/$triple/release/liblightwrite_ffi.a"
if ! cmp -s "$artifact" "$LIB"; then
    cp "$artifact" "$LIB"
fi
"$ROOT/scripts/gen-header.sh" --if-available
# SwiftPM does not notice a changed archive, so touch a source of the C target to force a relink.
if [ "$(stat -f %m:%z "$LIB")" != "$before" ]; then
    touch "$ROOT/Sources/CLightWriteFFI/shim.c"
fi
