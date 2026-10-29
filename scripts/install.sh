#!/bin/bash
# Builds LightWrite and installs it to /Applications, registering it with Launch Services
# so it appears in Finder's "Open With" menu and its Services ("LightWriteで開く" / "LightWriteでGrep").
# Usage: scripts/install.sh [destination-dir]   (default: /Applications)
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DEST="${1:-/Applications}"

"$ROOT/scripts/bundle.sh" release

osascript -e 'tell application "LightWrite" to quit' >/dev/null 2>&1 || true
rm -rf "$DEST/LightWrite.app"
cp -R "$ROOT/build/LightWrite.app" "$DEST/"

LSREGISTER=/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister
"$LSREGISTER" -f "$DEST/LightWrite.app"
# Refresh the Services menu cache.
/System/Library/CoreServices/pbs -update || true

echo "Installed $DEST/LightWrite.app"
