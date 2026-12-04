//! Settings and theme foundation: reads `%APPDATA%\LightWrite\settings.json`, resolves system
//! dark mode from the Windows registry, converts theme hex strings to Direct2D colors, and sets
//! the DWM dark title bar attribute.

use std::cell::RefCell;
use std::ffi::c_void;
use std::fs;
use std::path::PathBuf;

use lightwrite_core::syntax::TokenType;
use lightwrite_editor::settings::{AppSettings, AppearanceMode, Platform};
use lightwrite_editor::theme::{Rgba, Theme};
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

thread_local! {
    static CURRENT: RefCell<AppSettings> = RefCell::new(AppSettings::default_for(Platform::Windows));
    static SYSTEM_DARK: RefCell<bool> = const { RefCell::new(false) };
}

/// `%APPDATA%\LightWrite` directory (or `None` if `APPDATA` is unset).
pub fn app_data_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").filter(|v| !v.is_empty()).map(|v| PathBuf::from(v).join("LightWrite"))
}

pub fn settings_path() -> Option<PathBuf> {
    app_data_dir().map(|d| d.join("settings.json"))
}

pub fn recent_path() -> Option<PathBuf> {
    app_data_dir().map(|d| d.join("recent.json"))
}

/// Loads `settings.json` (falling back to Windows defaults) and queries system dark mode.
pub fn init() {
    let defaults = AppSettings::default_for(Platform::Windows);
    let loaded = settings_path()
        .and_then(|p| fs::read(p).ok())
        .and_then(|bytes| AppSettings::decode_merging_with_defaults(&bytes, &defaults))
        .unwrap_or(defaults);
    CURRENT.with(|c| *c.borrow_mut() = loaded);
    refresh_system_dark();
}

pub fn current() -> AppSettings {
    CURRENT.with(|c| c.borrow().clone())
}

/// Changes the settings, writes `settings.json` and applies them to every window (as the Mac
/// app's `SettingsStore.update`). False if nothing changed.
pub fn update(change: impl FnOnce(&mut AppSettings)) -> bool {
    let changed = CURRENT.with(|c| {
        let mut s = c.borrow().clone();
        change(&mut s);
        let changed = s != *c.borrow();
        if changed {
            *c.borrow_mut() = s;
        }
        changed
    });
    if !changed {
        return false;
    }
    if let Err(e) = save() {
        crate::util::log(&format!("settings: cannot save: {e}"));
    }
    crate::app::settings_changed();
    true
}

/// Writes the settings through a temporary file, so a failed write leaves the old file.
fn save() -> std::io::Result<()> {
    let (Some(dir), Some(path)) = (app_data_dir(), settings_path()) else {
        return Ok(());
    };
    let json = current().to_json_pretty().map_err(std::io::Error::other)?;
    fs::create_dir_all(&dir)?;
    // A name of its own (another instance may be saving too), created new, then moved over the file.
    static SAVES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = SAVES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!("settings.json.{}-{n}.tmp", std::process::id()));
    let written = (|| {
        use std::io::Write;
        let mut f = fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.write_all(json.as_bytes())?;
        f.sync_all()
    })();
    let r = written.and_then(|()| fs::rename(&tmp, &path));
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r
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

pub fn active_theme() -> &'static Theme {
    let dark = is_dark();
    CURRENT.with(|c| {
        let s = c.borrow();
        s.theme(Theme::builtins(), dark)
    })
}

pub fn active_colors() -> ThemeColors {
    ThemeColors::from_theme(active_theme())
}

/// Effective editor font family (empty setting falls back to Consolas).
pub fn font_family(settings: &AppSettings) -> &str {
    let trimmed = settings.font_name.trim();
    if trimmed.is_empty() { "Consolas" } else { trimmed }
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

/// Sets the Win32 title bar dark mode attribute (`DWMWA_USE_IMMERSIVE_DARK_MODE`).
pub fn apply_titlebar_dark_mode(hwnd: HWND, dark: bool) {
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
