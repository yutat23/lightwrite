"""Verify a distribution archive without extracting or running the application."""
import argparse
import hashlib
from pathlib import Path
import plistlib
import re
import struct
import zipfile

ROOT = Path(__file__).resolve().parents[1]
MAC = "macos-arm64"
WIN = {"windows-arm64": 0xAA64, "windows-x64": 0x8664}
PRIVATE = re.compile(rb"(?i)(?:/Users/|/private/(?:tmp/|var/folders/)|/home/runner/|[a-z]:[/\\](?:Users|mywork|a|actions-runner)[/\\])")


def check(condition, message):
    if not condition:
        raise SystemExit(message)


def verify(platform):
    info = plistlib.loads((ROOT / "Resources/Info.plist").read_bytes())
    version = info["CFBundleShortVersionString"]
    for manifest, pattern in [
        ("Cargo.toml", f'version = "{version}"'),
        ("win/res/lightwrite.manifest", f'name="LightWrite" version="{version}.0"'),
    ]:
        check(pattern in (ROOT / manifest).read_text(encoding="utf-8"), f"Version mismatch in {manifest}")
    path = ROOT / f"build/LightWrite-{version}-{platform}.zip"
    prefix = "LightWrite.app/Contents/" if platform == MAC else ""
    resources = prefix + "Resources/" if prefix else ""
    binary = prefix + "MacOS/LightWrite" if prefix else "lightwrite.exe"
    expected = {binary, resources + "LICENSE.txt", resources + "THIRD-PARTY-NOTICES.txt"}
    if prefix:
        expected.update(prefix + p for p in ("Info.plist", "PkgInfo", "Resources/AppIcon.icns",
                                               "Resources/themes.json", "_CodeSignature/CodeResources"))
    else:
        expected.add("README.txt")
    with zipfile.ZipFile(path) as z:
        names = [i.filename for i in z.infolist() if not i.is_dir()]
        check(set(names) == expected and len(names) == len(expected), "Unexpected package layout")
        for name in names:
            data = z.read(name)
            check(not PRIVATE.search(data.replace(b"\0", b"")), f"Local path in {name}")
        for name in ("LICENSE", "THIRD-PARTY-NOTICES.txt"):
            entry = resources + ("LICENSE.txt" if name == "LICENSE" else name)
            check(z.read(entry) == (ROOT / name).read_bytes(), f"Incorrect {entry}")
        exe = z.read(binary)
        if prefix:
            check(plistlib.loads(z.read(prefix + "Info.plist")) == info, "Incorrect Info.plist")
            check(exe[:8] == bytes.fromhex("cffaedfe0c000001"), "Expected arm64 Mach-O")
        else:
            offset = struct.unpack_from("<I", exe, 60)[0]
            check(exe[offset:offset+6] == b"PE\0\0" + struct.pack("<H", WIN[platform]), "Wrong PE architecture")
            check(f'name="LightWrite" version="{version}.0"'.encode() in exe, "Incorrect Windows manifest")
    print(hashlib.sha256(path.read_bytes()).hexdigest(), path.name)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("platforms", nargs="+", choices=[MAC, *WIN])
    for selected in parser.parse_args().platforms:
        verify(selected)
