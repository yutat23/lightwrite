//! Explorer integration: "Open with", and the context menu items 「LightWriteで開く」 (files) and
//! 「LightWriteでGrep」 (folders and folder backgrounds). Everything goes under
//! `HKCU\Software\Classes`, so no administrator rights are needed. `--register` / `--unregister`.

use std::path::{Path, PathBuf};

use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Where the per-user file classes live.
pub const CLASSES: &str = r"Software\Classes";

const OPEN_VERB: &str = r"*\shell\LightWrite.Open";
const GREP_VERB: &str = r"Directory\shell\LightWrite.Grep";
const GREP_BACKGROUND_VERB: &str = r"Directory\Background\shell\LightWrite.Grep";

/// A command line `--register`, `--unregister` (optionally with `--quiet`), or `--grep <folder>`.
pub enum Cli {
    Register { quiet: bool },
    Unregister { quiet: bool },
    Grep(PathBuf),
}

pub fn parse_cli(args: &[std::ffi::OsString]) -> Option<Cli> {
    let first = args.first()?.to_str()?;
    let quiet = args.iter().skip(1).any(|a| a == "--quiet");
    match first {
        "--register" => Some(Cli::Register { quiet }),
        "--unregister" => Some(Cli::Unregister { quiet }),
        "--grep" => args.get(1).map(|p| Cli::Grep(PathBuf::from(p))),
        _ => None,
    }
}

/// Runs `--register` / `--unregister`: reports the result in a message box unless `quiet`, and
/// returns the process exit code.
pub fn run_registration(register: bool, quiet: bool) -> i32 {
    let result = std::env::current_exe().map_err(Error::from).and_then(|exe| {
        if register {
            self::register(CLASSES, &exe)
        } else {
            unregister(CLASSES, &exe)
        }
    });
    if !quiet {
        let text = match (&result, register) {
            (Ok(()), true) => "エクスプローラーに登録しました。\n\n「プログラムから開く」と右クリックメニュー(Windows 11 では「その他のオプションを確認」)の\n「LightWriteで開く」「LightWriteでGrep」が使えます。\n実行ファイルを移動したら、もう一度登録してください。".to_string(),
            (Ok(()), false) => "エクスプローラーへの登録を解除しました。".to_string(),
            (Err(e), true) => format!("エクスプローラーに登録できませんでした。\n\n{}", e.message()),
            (Err(e), false) => format!("エクスプローラーへの登録を解除できませんでした。\n\n{}", e.message()),
        };
        let icon = if result.is_ok() { MB_ICONINFORMATION } else { MB_ICONERROR };
        let text = HSTRING::from(text);
        unsafe {
            MessageBoxW(None, &text, w!("LightWrite"), MB_OK | icon);
        }
    }
    if result.is_ok() { 0 } else { 1 }
}

/// The path written into commands: without the `\\?\` prefix, which Explorer does not expect.
fn plain_path(path: &Path) -> String {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s.into_owned()
    }
}

fn exe_name(exe: &Path) -> String {
    exe.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "lightwrite.exe".into())
}

/// Writes the keys under `root` (a key of HKCU, normally [`CLASSES`]) for the executable `exe`.
pub fn register(root: &str, exe: &Path) -> Result<()> {
    let exe_path = plain_path(exe);
    let name = exe_name(exe);
    let open = format!("\"{exe_path}\" \"%1\"");
    let icon = format!("\"{exe_path}\",0");

    // "Open with": the application entry, offered for every file type.
    let app = format!(r"{root}\Applications\{name}");
    set(&app, Some("FriendlyAppName"), "LightWrite")?;
    set(&format!(r"{app}\shell\open\command"), None, &open)?;
    create(&format!(r"{root}\*\OpenWithList\{name}"))?;

    let open_verb = format!(r"{root}\{OPEN_VERB}");
    set(&open_verb, None, "LightWriteで開く")?;
    set(&open_verb, Some("MUIVerb"), "LightWriteで開く")?;
    set(&open_verb, Some("Icon"), &icon)?;
    // One process per selected file is fine (they hand over to the running one); lift the
    // 15-file limit of the default model.
    set(&open_verb, Some("MultiSelectModel"), "Player")?;
    set(&format!(r"{open_verb}\command"), None, &open)?;

    for (verb, arg) in [(GREP_VERB, "%1"), (GREP_BACKGROUND_VERB, "%V")] {
        let key = format!(r"{root}\{verb}");
        set(&key, None, "LightWriteでGrep")?;
        set(&key, Some("MUIVerb"), "LightWriteでGrep")?;
        set(&key, Some("Icon"), &icon)?;
        set(&format!(r"{key}\command"), None, &format!("\"{exe_path}\" --grep \"{arg}\""))?;
    }
    notify();
    Ok(())
}

/// Removes what [`register`] wrote. Keys that are already gone are not an error.
pub fn unregister(root: &str, exe: &Path) -> Result<()> {
    let name = exe_name(exe);
    let keys = [
        format!(r"{root}\Applications\{name}"),
        format!(r"{root}\*\OpenWithList\{name}"),
        format!(r"{root}\{OPEN_VERB}"),
        format!(r"{root}\{GREP_VERB}"),
        format!(r"{root}\{GREP_BACKGROUND_VERB}"),
    ];
    for key in &keys {
        delete_tree(key)?;
    }
    notify();
    Ok(())
}

/// Tells Explorer that associations changed, so "Open with" picks up the change.
fn notify() {
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}

fn check(e: WIN32_ERROR) -> Result<()> {
    if e == ERROR_SUCCESS { Ok(()) } else { Err(Error::from(e.to_hresult())) }
}

fn open_created(path: &str) -> Result<HKEY> {
    let mut key = HKEY::default();
    let path = HSTRING::from(path);
    unsafe {
        check(RegCreateKeyExW(HKEY_CURRENT_USER, &path, None, None, REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, None, &mut key, None))?;
    }
    Ok(key)
}

fn create(path: &str) -> Result<()> {
    let key = open_created(path)?;
    unsafe {
        let _ = RegCloseKey(key);
    }
    Ok(())
}

/// Sets a `REG_SZ` value (`None` is the key's default value), creating the key as needed.
fn set(path: &str, name: Option<&str>, value: &str) -> Result<()> {
    let key = open_created(path)?;
    let data: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = unsafe { std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2) };
    let name = name.map(HSTRING::from);
    let result = unsafe {
        let name = name.as_ref().map(|n| PCWSTR(n.as_ptr())).unwrap_or(PCWSTR::null());
        check(RegSetValueExW(key, name, None, REG_SZ, Some(bytes)))
    };
    unsafe {
        let _ = RegCloseKey(key);
    }
    result
}

fn delete_tree(path: &str) -> Result<()> {
    let path = HSTRING::from(path);
    let e = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &path) };
    if e == ERROR_FILE_NOT_FOUND { Ok(()) } else { check(e) }
}

/// Reads a `REG_SZ` value under HKCU (`None` is the default value). For the self-test.
pub fn read(path: &str, name: Option<&str>) -> Option<String> {
    let path = HSTRING::from(path);
    let name = name.map(HSTRING::from);
    unsafe {
        let name = name.as_ref().map(|n| PCWSTR(n.as_ptr())).unwrap_or(PCWSTR::null());
        let mut size = 0u32;
        check(RegGetValueW(HKEY_CURRENT_USER, &path, name, RRF_RT_REG_SZ, None, None, Some(&mut size))).ok()?;
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        check(RegGetValueW(HKEY_CURRENT_USER, &path, name, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size)))
            .ok()?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

/// Whether a key exists under HKCU. For the self-test.
pub fn exists(path: &str) -> bool {
    let path = HSTRING::from(path);
    let mut key = HKEY::default();
    unsafe {
        if RegOpenKeyExW(HKEY_CURRENT_USER, &path, None, KEY_READ, &mut key) == ERROR_SUCCESS {
            let _ = RegCloseKey(key);
            true
        } else {
            false
        }
    }
}

/// Deletes a whole key under HKCU (the self-test's scratch root).
pub fn remove(path: &str) {
    let _ = delete_tree(path);
}
