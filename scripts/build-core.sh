#!/bin/bash
# Builds the Rust core's static library (target/<config>/liblightwrite_ffi.a) that Swift targets link.
# Usage: scripts/build-core.sh [release|debug]
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CONFIG="${1:-release}"
if [ "$CONFIG" = release ]; then
    cargo build --manifest-path "$ROOT/Cargo.toml" -p lightwrite-ffi --release
else
    cargo build --manifest-path "$ROOT/Cargo.toml" -p lightwrite-ffi
fi
