#!/bin/bash
# Builds LightWrite.app with SwiftPM and cargo (no Xcode required).
# Usage: scripts/bundle.sh [release|debug]
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CONFIG="${1:-release}"

# The Rust core first: the app links its static library, and SwiftPM does not build it.
"$ROOT/scripts/build-core.sh"
swift build --package-path "$ROOT" -c "$CONFIG" --product LightWrite \
    -Xswiftc -DLIGHTWRITE_BUNDLE
BIN_DIR="$(swift build --package-path "$ROOT" -c "$CONFIG" --show-bin-path)"

APP="$ROOT/build/LightWrite.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN_DIR/LightWrite" "$APP/Contents/MacOS/LightWrite"
if [[ "$CONFIG" == release ]]; then
    strip -S "$APP/Contents/MacOS/LightWrite"
fi
cp "$ROOT/Resources/Info.plist" "$APP/Contents/Info.plist"
cp "$ROOT/Resources/AppIcon.icns" "$APP/Contents/Resources/AppIcon.icns"
cp "$ROOT/editor/data/themes.json" "$APP/Contents/Resources/themes.json"
cp "$ROOT/LICENSE" "$APP/Contents/Resources/LICENSE.txt"
cp "$ROOT/THIRD-PARTY-NOTICES.txt" "$APP/Contents/Resources/"
printf 'APPL????' > "$APP/Contents/PkgInfo"

codesign --force --sign - "$APP"

# Only system libraries may be linked (PCRE2 is compiled in statically).
if otool -L "$APP/Contents/MacOS/LightWrite" | tail -n +2 | grep -vE '^\s*(/usr/lib/|/System/Library/)'; then
    echo "error: unexpected non-system dynamic library dependency" >&2
    exit 1
fi

echo "Built $APP"
