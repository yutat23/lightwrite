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
/// Remembers which executable name was registered (it may be renamed before `--unregister`).
const REGISTERED: &str = r"Software\LightWrite";
const REGISTERED_EXE: &str = "RegisteredExe";
const FRIENDLY_NAME: &str = "LightWrite";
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
        "--grep" => args.get(1).map(|p| Cli::Grep(grep_folder(p))),
        _ => None,
    }
}

/// The folder of `--grep`. Explorer quotes `%V`, so a drive root arrives as `"C:\"`, whose
/// backslash escapes the closing quote: the argument is then `C:"`, meaning `C:\`.
fn grep_folder(arg: &std::ffi::OsStr) -> PathBuf {
    match arg.to_str().and_then(|s| s.strip_suffix('"')) {
        Some(s) => PathBuf::from(format!("{s}\\")),
        None => PathBuf::from(arg),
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

    // "Open with": the application entry, offered for every file type. Another program's entry
    // of the same executable name is left alone.
    let app = format!(r"{root}\Applications\{name}");
    if exists(&app) && !is_ours(root, &name) {
        return Err(Error::new(E_ACCESSDENIED, format!("{name} はほかのアプリが登録しています。実行ファイルの名前を変えてください。")));
    }
    // A registration under an earlier name of the executable goes first.
    if let Some(old) = read(&registered_key(root), Some(REGISTERED_EXE)).filter(|old| !old.eq_ignore_ascii_case(&name)) {
        remove_app(root, &old)?;
    }
    set(&app, Some("FriendlyAppName"), FRIENDLY_NAME)?;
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
    set(&registered_key(root), Some(REGISTERED_EXE), &name)?;
    notify();
    Ok(())
}

/// Where the registered executable name is kept: beside the classes root (`Software\LightWrite`
/// for the real `Software\Classes`).
fn registered_key(root: &str) -> String {
    match root.strip_suffix(r"\Classes") {
        Some(base) if root == CLASSES => format!(r"{}\LightWrite", base),
        _ => format!(r"{root}\{REGISTERED}"),
    }
}

/// Whether `Applications\<name>` is LightWrite's.
fn is_ours(root: &str, name: &str) -> bool {
    read(&format!(r"{root}\Applications\{name}"), Some("FriendlyAppName")).as_deref() == Some(FRIENDLY_NAME)
}

/// Removes the "Open with" entries of executable `name`, if they are LightWrite's.
fn remove_app(root: &str, name: &str) -> Result<()> {
    if !is_ours(root, name) {
        return Ok(());
    }
    delete_tree(&format!(r"{root}\Applications\{name}"))?;
    delete_tree(&format!(r"{root}\*\OpenWithList\{name}"))
}

/// Removes what [`register`] wrote. Keys that are already gone are not an error.
pub fn unregister(root: &str, exe: &Path) -> Result<()> {
    // The name it was registered under (the executable may have been renamed since), and the
    // current name; either only if the entry is LightWrite's.
    let registered = read(&registered_key(root), Some(REGISTERED_EXE));
    for name in registered.into_iter().chain(std::iter::once(exe_name(exe))) {
        remove_app(root, &name)?;
    }
    for key in [OPEN_VERB, GREP_VERB, GREP_BACKGROUND_VERB] {
        delete_tree(&format!(r"{root}\{key}"))?;
    }
    forget_registered(&registered_key(root))?;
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

/// Removes the registered executable's name, and its key if nothing else is kept there (the key
/// may hold other values, such as later settings, which stay).
fn forget_registered(path: &str) -> Result<()> {
    let key_path = HSTRING::from(path);
    let name = HSTRING::from(REGISTERED_EXE);
    unsafe {
        let e = RegDeleteKeyValueW(HKEY_CURRENT_USER, &key_path, &name);
        if e != ERROR_FILE_NOT_FOUND {
            check(e)?;
        }
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, &key_path, None, KEY_READ, &mut key) != ERROR_SUCCESS {
            return Ok(());
        }
        let (mut subkeys, mut values) = (0u32, 0u32);
        let e = RegQueryInfoKeyW(key, None, None, None, Some(&mut subkeys), None, None, Some(&mut values), None, None, None, None);
        let _ = RegCloseKey(key);
        check(e)?;
        if subkeys == 0 && values == 0 {
            let e = RegDeleteKeyW(HKEY_CURRENT_USER, &key_path);
            if e != ERROR_FILE_NOT_FOUND {
                check(e)?;
            }
        }
    }
    Ok(())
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

/// Sets a value under HKCU. For the self-test.
pub fn set_for_test(path: &str, name: Option<&str>, value: &str) {
    let _ = set(path, name, value);
}
