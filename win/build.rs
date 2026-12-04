// Links the application manifest (common controls 6, per-monitor DPI, long paths) and the icon
// into the Windows program. Needs the MSVC linker; the icon becomes a .res file written here, so
// no resource compiler is needed.

use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=res/lightwrite.manifest");
    println!("cargo:rerun-if-changed=res/lightwrite.ico");
    let windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    if !(windows && msvc) {
        return;
    }
    let res = Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("res");
    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}", res.join("lightwrite.manifest").display());

    let ico = std::fs::read(res.join("lightwrite.ico")).expect("win/res/lightwrite.ico");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("lightwrite.res");
    std::fs::write(&out, icon_res(&ico)).expect("write lightwrite.res");
    println!("cargo:rustc-link-arg-bins={}", out.display());
}

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;

/// A .res file with the .ico's images as RT_ICON 1..n and their directory as RT_GROUP_ICON 1.
fn icon_res(ico: &[u8]) -> Vec<u8> {
    let u16_at = |i: usize| u16::from_le_bytes([ico[i], ico[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes([ico[i], ico[i + 1], ico[i + 2], ico[i + 3]]);
    let count = u16_at(4) as usize;
    let mut res = Vec::new();
    resource(&mut res, 0, 0, &[]); // a .res file starts with an empty entry
    let mut group = Vec::new();
    group.extend_from_slice(&[0, 0, 1, 0]);
    group.extend_from_slice(&(count as u16).to_le_bytes());
    for n in 0..count {
        let e = 6 + 16 * n;
        let (size, offset) = (u32_at(e + 8) as usize, u32_at(e + 12) as usize);
        resource(&mut res, RT_ICON, n as u16 + 1, &ico[offset..offset + size]);
        // GRPICONDIRENTRY: the ICONDIRENTRY's first 12 bytes, then the resource id.
        group.extend_from_slice(&ico[e..e + 12]);
        group.extend_from_slice(&(n as u16 + 1).to_le_bytes());
    }
    resource(&mut res, RT_GROUP_ICON, 1, &group);
    res
}

fn resource(res: &mut Vec<u8>, kind: u16, name: u16, data: &[u8]) {
    res.extend_from_slice(&(data.len() as u32).to_le_bytes()); // DataSize
    res.extend_from_slice(&32u32.to_le_bytes()); // HeaderSize
    res.extend_from_slice(&[0xFF, 0xFF]);
    res.extend_from_slice(&kind.to_le_bytes());
    res.extend_from_slice(&[0xFF, 0xFF]);
    res.extend_from_slice(&name.to_le_bytes());
    res.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    let flags: u16 = if kind == 0 { 0 } else { 0x1030 }; // MOVEABLE | PURE | DISCARDABLE
    res.extend_from_slice(&flags.to_le_bytes());
    let lang: u16 = if kind == 0 { 0 } else { 0x0409 };
    res.extend_from_slice(&lang.to_le_bytes());
    res.extend_from_slice(&0u32.to_le_bytes()); // Version
    res.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    res.extend_from_slice(data);
    while !res.len().is_multiple_of(4) {
        res.push(0);
    }
}
