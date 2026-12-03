#!/bin/bash
# Builds the Rust core's static library (target/swift/release/liblightwrite_ffi.a) that Swift
# targets link (Package.swift looks there). It has its own target directory: a workspace-wide
# `cargo build` unifies features and would put a second copy of PCRE2 (the core's bundled one)
# into the archive.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cargo build --manifest-path "$ROOT/Cargo.toml" -p lightwrite-ffi --release --target-dir "$ROOT/target/swift"
