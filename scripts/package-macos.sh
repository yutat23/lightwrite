#!/bin/bash
# Build the ZIP layout expected by the updater. Packaging does not publish a release.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
"$ROOT/scripts/bundle.sh" release
cd "$ROOT/build"
version="$(plutil -extract CFBundleShortVersionString raw LightWrite.app/Contents/Info.plist)"
archive="LightWrite-$version-macos-arm64.zip"
lipo LightWrite.app/Contents/MacOS/LightWrite -verify_arch arm64
codesign --verify --strict LightWrite.app
ditto -ck --norsrc --keepParent LightWrite.app "$archive"
echo "Built $ROOT/build/$archive"
