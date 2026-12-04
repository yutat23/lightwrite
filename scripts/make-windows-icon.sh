#!/bin/bash
# Builds win/res/lightwrite.ico (PNG images, 16-256 px) from Resources/AppIcon.icns. macOS only.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

iconutil -c iconset "$ROOT/Resources/AppIcon.icns" -o "$WORK/AppIcon.iconset"
SIZES="16 20 24 32 40 48 64 256"
for s in $SIZES; do
    sips -z "$s" "$s" "$WORK/AppIcon.iconset/icon_512x512.png" --out "$WORK/$s.png" > /dev/null
done

python3 - "$WORK" "$ROOT/win/res/lightwrite.ico" $SIZES <<'PY'
import struct, sys
work, out, sizes = sys.argv[1], sys.argv[2], [int(s) for s in sys.argv[3:]]
images = [open(f"{work}/{s}.png", "rb").read() for s in sizes]
header = struct.pack("<HHH", 0, 1, len(images))
offset = 6 + 16 * len(images)
entries = b""
for s, data in zip(sizes, images):
    entries += struct.pack("<BBBBHHII", s % 256, s % 256, 0, 0, 1, 32, len(data), offset)
    offset += len(data)
open(out, "wb").write(header + entries + b"".join(images))
PY
echo "Built $ROOT/win/res/lightwrite.ico"
