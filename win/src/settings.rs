//! Settings and theme foundation: reads `%APPDATA%\LightWrite\settings.json`, resolves system
//! dark mode from the Windows registry, converts theme hex strings to Direct2D colors, and sets
//! the DWM dark title bar attribute.

use std::cell::RefCell;
use std::ffi::c_void;
use std::fs;
use std::path::PathBuf;

use lightwrite_core::syntax::TokenType;
use lightwrite_editor::settings::{AppSettings, AppearanceMode, Platform};
use lightwrite_editor::theme::{load_themes_from_dir, Rgba, Theme};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::System::Registry::*;

use crate::util::color;

/// Resolved Direct2D colors for the editor view and status bar.
#[derive(Clone, Copy, Debug)]
pub struct ThemeColors {
    pub is_dark: bool,
    pub bg: D2D1_COLOR_F,
    pub fg: D2D1_COLOR_F,
    pub current_line: D2D1_COLOR_F,
    pub selection: D2D1_COLOR_F,
    pub caret: D2D1_COLOR_F,
    pub gutter_bg: D2D1_COLOR_F,
    pub gutter_fg: D2D1_COLOR_F,
    pub gutter_current: D2D1_COLOR_F,
    pub gutter_border: D2D1_COLOR_F,
    pub status_warn: D2D1_COLOR_F,
    pub inactive_selection: D2D1_COLOR_F,
    pub invisible: D2D1_COLOR_F,
    pub page_guide: D2D1_COLOR_F,
    /// Text color of each token type (in `TokenType::ALL` order; the foreground when the theme has none).
    pub tokens: [D2D1_COLOR_F; TokenType::ALL.len()],
}

impl ThemeColors {
    pub fn from_theme(theme: &Theme) -> Self {
        let parse = |hex: &str, fallback: u32| -> D2D1_COLOR_F {
            match Rgba::parse_hex(hex) {
                Some(c) => {
                    let [r, g, b, a] = c.to_f32_rgba();
                    D2D1_COLOR_F { r, g, b, a }
                }
                None => color(fallback),
            }
        };
        let status_warn = if theme.is_dark { color(0xF59E0B) } else { color(0xC2410C) };
        let fg = parse(&theme.foreground, 0x24292F);
        let tokens = TokenType::ALL.map(|t| theme.token_hex(t).map_or(fg, |h| parse(h, 0x24292F)));
        Self {
            is_dark: theme.is_dark,
            bg: parse(&theme.background, 0xFCFCFB),
            fg: parse(&theme.foreground, 0x24292F),
            current_line: parse(&theme.current_line, 0xF2F4F7),
            selection: parse(&theme.selection, 0xB4D7FF),
            caret: parse(&theme.caret, 0x1F6FEB),
            gutter_bg: parse(&theme.gutter_background, 0xF7F7F5),
            gutter_fg: parse(&theme.gutter_foreground, 0xA0A6AD),
            gutter_current: parse(&theme.gutter_current, 0x3B4148),
            gutter_border: parse(&theme.gutter_border, 0xECECEA),
            status_warn,
            inactive_selection: parse(&theme.inactive_selection, 0xDCE3EA),
            invisible: parse(&theme.invisible, 0xC9CDD2),
            page_guide: parse(&theme.page_guide, 0xE6E8EB),
            tokens,
        }
    }
}

/// Outcome of reloading `settings.json` from disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReloadResult {
    Changed,
    Unchanged,
    InvalidOrUnreadable,
}

thread_local! {
    static CURRENT: RefCell<AppSettings> = RefCell::new(AppSettings::default_for(Platform::Windows));
    static PREVIOUS: RefCell<AppSettings> = RefCell::new(AppSettings::default_for(Platform::Windows));
    static THEMES: RefCell<Vec<Theme>> = RefCell::new(Theme::builtins().to_vec());
    static LAST_WRITTEN: RefCell<Option<Vec<u8>>> = const { RefCell::new(None) };
    static SYSTEM_DARK: RefCell<bool> = const { RefCell::new(false) };
    static THEMES_STAMP: RefCell<DirStamp> = const { RefCell::new(Vec::new()) };
    static SYNTAXES_STAMP: RefCell<DirStamp> = const { RefCell::new(Vec::new()) };
}

/// `%APPDATA%\LightWrite` directory (or `None` if `APPDATA` is unset).
pub fn app_data_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").filter(|v| !v.is_empty()).map(|v| PathBuf::from(v).join("LightWrite"))
}

pub fn settings_path() -> Option<PathBuf> {
    app_data_dir().map(|d| d.join("settings.json"))
}

pub fn themes_dir() -> Option<PathBuf> {
    app_data_dir().map(|d| d.join("themes"))
}

pub fn syntaxes_dir() -> Option<PathBuf> {
    app_data_dir().map(|d| d.join("syntaxes"))
}

pub fn recent_path() -> Option<PathBuf> {
    app_data_dir().map(|d| d.join("recent.json"))
}

fn is_bench_run() -> bool {
    !crate::util::env_flag("LIGHTWRITE_SELFTEST") && std::env::var_os("LIGHTWRITE_BENCH_FILE").is_some()
}

/// Loads `settings.json` (falling back to Windows defaults), user themes, user syntaxes, and
/// queries system dark mode.
pub fn init() {
    if !is_bench_run() {
        if let Some(dir) = themes_dir() {
            let _ = fs::create_dir_all(dir);
        }
        if let Some(dir) = syntaxes_dir() {
            let _ = fs::create_dir_all(dir);
        }
    }
    let defaults = AppSettings::default_for(Platform::Windows);
    let mut loaded_bytes = None;
    let mut missing = true;
    let loaded = if let Some(path) = settings_path() {
        match fs::read(&path) {
            Ok(bytes) => {
                missing = false;
                if let Some(s) = AppSettings::decode_merging_with_defaults(&bytes, &defaults) {
                    loaded_bytes = Some(bytes);
                    s
                } else {
                    defaults
                }
            }
            Err(_) => defaults,
        }
    } else {
        defaults
    };
    CURRENT.with(|c| *c.borrow_mut() = loaded.clone());
    PREVIOUS.with(|p| *p.borrow_mut() = loaded);
    LAST_WRITTEN.with(|w| *w.borrow_mut() = loaded_bytes);
    if missing && !is_bench_run() {
        let _ = save();
    }
    load_user_themes();
    load_user_syntaxes();
    THEMES_STAMP.with(|st| *st.borrow_mut() = themes_dir().map(|d| dir_stamp(&d)).unwrap_or_default());
    SYNTAXES_STAMP.with(|st| *st.borrow_mut() = syntaxes_dir().map(|d| dir_stamp(&d)).unwrap_or_default());
    refresh_system_dark();
}

/// Name, size and modification time of each file in `dir`, sorted: changes when a file is
/// added, removed or rewritten.
type DirStamp = Vec<(std::ffi::OsString, u64, Option<std::time::SystemTime>)>;

fn dir_stamp(dir: &std::path::Path) -> DirStamp {
    let mut v: DirStamp = fs::read_dir(dir)
        .map(|it| {
            it.flatten()
                .map(|e| {
                    let m = e.metadata().ok();
                    (e.file_name(), m.as_ref().map_or(0, |m| m.len()), m.and_then(|m| m.modified().ok()))
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// Reloads the user themes and syntax definitions whose folder changed (the watcher's call).
pub fn reload_user_dirs_if_changed() {
    let themes = themes_dir().map(|d| dir_stamp(&d)).unwrap_or_default();
    let syntaxes = syntaxes_dir().map(|d| dir_stamp(&d)).unwrap_or_default();
    if THEMES_STAMP.with(|st| *st.borrow() != themes) {
        reload_user_themes();
    }
    if SYNTAXES_STAMP.with(|st| *st.borrow() != syntaxes) {
        reload_user_syntaxes();
    }
}

pub fn current() -> AppSettings {
    CURRENT.with(|c| c.borrow().clone())
}

/// Settings value immediately prior to the latest `update` or `reload_from_disk`.
pub fn previous() -> AppSettings {
    PREVIOUS.with(|p| p.borrow().clone())
}

/// Changes the settings, writes `settings.json` and applies them to every window (as the Mac
/// app's `SettingsStore.update`). False if nothing changed.
pub fn update(change: impl FnOnce(&mut AppSettings)) -> bool {
    let before = current();
    // A change saved by another editor that the watcher has not delivered yet: take it first,
    // so that writing the whole file does not undo it.
    absorb_external();
    let changed = CURRENT.with(|c| {
        let base = c.borrow().clone();
        let mut s = base.clone();
        change(&mut s);
        let changed = s != base;
        if changed {
            *c.borrow_mut() = s;
        }
        changed
    });
    if changed {
        if let Err(e) = save() {
            crate::util::log(&format!("settings: cannot save: {e}"));
        }
    }
    if current() == before {
        return false;
    }
    PREVIOUS.with(|p| *p.borrow_mut() = before);
    crate::app::settings_changed();
    changed
}

/// Takes `settings.json` as it is on disk if it differs from what was last read or written and
/// is valid (without applying it to the windows).
fn absorb_external() {
    let Some(bytes) = settings_path().and_then(|p| fs::read(p).ok()) else { return };
    if LAST_WRITTEN.with(|w| w.borrow().as_deref() == Some(bytes.as_slice())) {
        return;
    }
    let defaults = AppSettings::default_for(Platform::Windows);
    if let Some(loaded) = AppSettings::decode_merging_with_defaults(&bytes, &defaults) {
        CURRENT.with(|c| *c.borrow_mut() = loaded);
        LAST_WRITTEN.with(|w| *w.borrow_mut() = Some(bytes));
    }
}

/// Ensures `settings.json` exists on disk (writing current settings if missing) and returns its path.
pub fn ensure_settings_file() -> std::io::Result<PathBuf> {
    let path = settings_path()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "APPDATA is unset"))?;
    if !path.exists() {
        save()?;
    }
    Ok(path)
}

/// Re-reads `settings.json` from disk and applies it to all windows if it changed externally.
/// Own writes (matching `LAST_WRITTEN`) are skipped; invalid JSON leaves current settings intact.
pub fn reload_from_disk() -> ReloadResult {
    let Some(path) = settings_path() else {
        return ReloadResult::InvalidOrUnreadable;
    };
    let Ok(bytes) = fs::read(&path) else {
        return ReloadResult::InvalidOrUnreadable;
    };
    let same_as_written = LAST_WRITTEN.with(|w| w.borrow().as_deref() == Some(bytes.as_slice()));
    if same_as_written {
        return ReloadResult::Unchanged;
    }
    let defaults = AppSettings::default_for(Platform::Windows);
    let Some(loaded) = AppSettings::decode_merging_with_defaults(&bytes, &defaults) else {
        return ReloadResult::InvalidOrUnreadable;
    };
    let changed = CURRENT.with(|c| {
        let old = c.borrow().clone();
        if loaded == old {
            false
        } else {
            PREVIOUS.with(|p| *p.borrow_mut() = old);
            *c.borrow_mut() = loaded;
            true
        }
    });
    LAST_WRITTEN.with(|w| *w.borrow_mut() = Some(bytes));
    if !changed {
        return ReloadResult::Unchanged;
    }
    crate::app::settings_changed();
    ReloadResult::Changed
}

/// Writes the settings through a temporary file, so a failed write leaves the old file.
fn save() -> std::io::Result<()> {
    let (Some(dir), Some(path)) = (app_data_dir(), settings_path()) else {
        return Ok(());
    };
    let json = current().to_json_pretty().map_err(std::io::Error::other)?;
    let bytes = json.as_bytes().to_vec();
    fs::create_dir_all(&dir)?;
    // Record before replacing so the directory watcher recognizes our own write immediately.
    let prev_written = LAST_WRITTEN.with(|w| w.borrow_mut().replace(bytes.clone()));
    // A name of its own (another instance may be saving too), created new, then moved over the file.
    static SAVES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = SAVES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!("settings.json.{}-{n}.tmp", std::process::id()));
    let written = (|| {
        use std::io::Write;
        let mut f = fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()
    })();
    let r = written.and_then(|()| fs::rename(&tmp, &path));
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
        LAST_WRITTEN.with(|w| *w.borrow_mut() = prev_written);
    }
    r
}

/// Loads built-in themes plus user themes from `%APPDATA%\LightWrite\themes\*.json`.
pub fn load_user_themes() {
    let loaded = match themes_dir() {
        Some(dir) => load_themes_from_dir(&dir),
        None => Theme::builtins().to_vec(),
    };
    THEMES.with(|t| *t.borrow_mut() = loaded);
}

/// Reloads user themes from disk and applies them to all windows.
pub fn reload_user_themes() {
    load_user_themes();
    THEMES_STAMP.with(|st| *st.borrow_mut() = themes_dir().map(|d| dir_stamp(&d)).unwrap_or_default());
    let cur = current();
    PREVIOUS.with(|p| *p.borrow_mut() = cur);
    crate::app::settings_changed();
}

/// Writes `MyTheme.json` in `%APPDATA%\LightWrite\themes\` if it does not exist yet (matching Mac).
pub fn write_sample_theme() -> std::io::Result<PathBuf> {
    let dir = themes_dir()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "APPDATA is unset"))?;
    fs::create_dir_all(&dir)?;
    let path = dir.join("MyTheme.json");
    if !path.exists() {
        let json = Theme::sample().to_json_pretty().map_err(std::io::Error::other)?;
        fs::write(&path, json.as_bytes())?;
    }
    Ok(path)
}

/// Loads user syntax definitions from `%APPDATA%\LightWrite\syntaxes\*.json` into the shared registry.
pub fn load_user_syntaxes() {
    if let Some(dir) = syntaxes_dir() {
        crate::file::language_registry().reload_user_definitions_from_dir(&dir);
    }
}

/// Reloads user syntax definitions from disk and refreshes all windows.
pub fn reload_user_syntaxes() {
    load_user_syntaxes();
    SYNTAXES_STAMP.with(|st| *st.borrow_mut() = syntaxes_dir().map(|d| dir_stamp(&d)).unwrap_or_default());
    let cur = current();
    PREVIOUS.with(|p| *p.borrow_mut() = cur);
    crate::app::settings_changed();
}

pub fn themes() -> Vec<Theme> {
    THEMES.with(|t| t.borrow().clone())
}

/// Re-reads Windows' `AppsUseLightTheme` registry value. Returns `true` if the dark state changed.
pub fn refresh_system_dark() -> bool {
    let dark = query_system_dark_mode();
    SYSTEM_DARK.with(|d| {
        let mut cur = d.borrow_mut();
        let changed = *cur != dark;
        *cur = dark;
        changed
    })
}

pub fn is_dark() -> bool {
    let mode = CURRENT.with(|c| c.borrow().appearance);
    match mode {
        AppearanceMode::Light => false,
        AppearanceMode::Dark => true,
        AppearanceMode::System => SYSTEM_DARK.with(|d| *d.borrow()),
    }
}

pub fn active_theme() -> Theme {
    let dark = is_dark();
    CURRENT.with(|c| {
        let s = c.borrow();
        THEMES.with(|t| s.theme(&t.borrow(), dark).clone())
    })
}

pub fn active_colors() -> ThemeColors {
    ThemeColors::from_theme(&active_theme())
}

/// Effective editor font family (empty setting falls back to Consolas).
pub fn font_family(settings: &AppSettings) -> &str {
    let trimmed = settings.font_name.trim();
    if trimmed.is_empty() { "Consolas" } else { trimmed }
}

/// Comma-separated CJK fallback font list with the user's configured Japanese font prepended.
pub fn cjk_font_families(default_fallback: &str) -> String {
    CURRENT.with(|c| {
        let s = c.borrow();
        let jp = s.japanese_font_name.trim();
        if jp.is_empty() {
            default_fallback.to_string()
        } else {
            format!("{jp},{default_fallback}")
        }
    })
}

/// Reads `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\AppsUseLightTheme`.
/// Value `0` means dark mode; missing or non-zero means light mode.
fn query_system_dark_mode() -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        let subkey = w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey, Some(0), KEY_READ, &mut hkey).is_err() {
            return false;
        }
        let mut data: u32 = 1;
        let mut data_len = size_of::<u32>() as u32;
        let mut kind = REG_NONE;
        let res = RegQueryValueExW(
            hkey,
            w!("AppsUseLightTheme"),
            None,
            Some(&mut kind),
            Some(&mut data as *mut u32 as *mut u8),
            Some(&mut data_len),
        );
        let _ = RegCloseKey(hkey);
        res.is_ok() && kind == REG_DWORD && data == 0
    }
}

/// Sets the Win32 title bar dark mode attribute (`DWMWA_USE_IMMERSIVE_DARK_MODE`), and lets the
/// window's own scroll bars and menus follow the app's appearance (`darkmode`). In high contrast the
/// title bar stays as the system draws it.
pub fn apply_titlebar_dark_mode(hwnd: HWND, dark: bool) {
    crate::darkmode::apply_window(hwnd);
    let dark = dark && !crate::darkmode::high_contrast();
    let val: BOOL = BOOL::from(dark);
    unsafe {
        let res = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &val as *const BOOL as *const c_void,
            size_of::<BOOL>() as u32,
        );
        if res.is_err() {
            // Windows 10 1809/1903 used undocumented attribute 19 before 20 was standardized.
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWINDOWATTRIBUTE(19),
                &val as *const BOOL as *const c_void,
                size_of::<BOOL>() as u32,
            );
        }
    }
}
