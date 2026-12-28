//! Application settings persisted as JSON (Swift `Settings.swift`).
//!
//! Uses the exact same JSON schema as the Mac app (`settings.json`), including `decode_merging`
//! where missing keys fall back to defaults and `languageOverrides` replaces the default map as a
//! whole while nested option objects like `invisibles` merge key-by-key.

use std::collections::BTreeMap;

use lightwrite_core::{LineEnding, TextEncoding};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::theme::{select_theme, Theme};

/// Target platform used to select OS-specific setting defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Platform {
    MacOs,
    Windows,
}

impl Platform {
    /// Returns the platform this binary was compiled for.
    pub const fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else {
            Self::MacOs
        }
    }
}

/// Visibility of invisible characters (Swift `InvisibleSettings`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InvisibleSettings {
    pub tabs: bool,
    pub spaces: bool,
    pub fullwidth_spaces: bool,
    pub newlines: bool,
    pub end_of_file: bool,
}

impl Default for InvisibleSettings {
    fn default() -> Self {
        Self {
            tabs: true,
            spaces: false,
            fullwidth_spaces: true,
            newlines: true,
            end_of_file: false,
        }
    }
}

impl InvisibleSettings {
    pub const fn all_on() -> Self {
        Self {
            tabs: true,
            spaces: true,
            fullwidth_spaces: true,
            newlines: true,
            end_of_file: true,
        }
    }

    pub const fn all_off() -> Self {
        Self {
            tabs: false,
            spaces: false,
            fullwidth_spaces: false,
            newlines: false,
            end_of_file: false,
        }
    }

    /// True if any of the primary markers (tabs, spaces, newlines) are enabled — used by
    /// "Toggle Invisibles" (`EditorWindowController.toggleInvisibles`).
    pub const fn any_primary_enabled(self) -> bool {
        self.tabs || self.spaces || self.newlines
    }
}

/// Per-language editing overrides (Swift `LanguageOverride`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanguageOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_width: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soft_tabs: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrap_lines: Option<bool>,
}

/// Light/dark appearance preference (Swift `AppearanceMode`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AppearanceMode {
    #[default]
    System,
    Light,
    Dark,
}

/// Converts a [`TextEncoding`] to its JSON raw value (matching Swift `TextEncoding.rawValue`).
pub fn encoding_to_json_str(enc: TextEncoding) -> &'static str {
    match enc {
        TextEncoding::Utf8 => "utf8",
        TextEncoding::Utf16Le => "utf16LE",
        TextEncoding::Utf16Be => "utf16BE",
        TextEncoding::ShiftJis => "shiftJIS",
        TextEncoding::EucJp => "eucJP",
        TextEncoding::Iso2022Jp => "iso2022JP",
        TextEncoding::Windows1252 => "windows1252",
    }
}

/// Parses a JSON raw value into a [`TextEncoding`].
pub fn encoding_from_json_str(s: &str) -> Option<TextEncoding> {
    match s {
        "utf8" => Some(TextEncoding::Utf8),
        "utf16LE" => Some(TextEncoding::Utf16Le),
        "utf16BE" => Some(TextEncoding::Utf16Be),
        "shiftJIS" => Some(TextEncoding::ShiftJis),
        "eucJP" => Some(TextEncoding::EucJp),
        "iso2022JP" => Some(TextEncoding::Iso2022Jp),
        "windows1252" => Some(TextEncoding::Windows1252),
        _ => None,
    }
}

/// Converts a [`LineEnding`] to its JSON raw value (matching Swift `LineEnding.rawValue`).
pub fn line_ending_to_json_str(le: LineEnding) -> &'static str {
    match le {
        LineEnding::Lf => "lf",
        LineEnding::Crlf => "crlf",
        LineEnding::Cr => "cr",
    }
}

/// Parses a JSON raw value into a [`LineEnding`].
pub fn line_ending_from_json_str(s: &str) -> Option<LineEnding> {
    match s {
        "lf" => Some(LineEnding::Lf),
        "crlf" => Some(LineEnding::Crlf),
        "cr" => Some(LineEnding::Cr),
        _ => None,
    }
}

mod encoding_serde {
    use super::*;

    pub fn serialize<S: Serializer>(enc: &TextEncoding, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(encoding_to_json_str(*enc))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<TextEncoding, D::Error> {
        let raw = String::deserialize(d)?;
        encoding_from_json_str(&raw)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown TextEncoding: {raw}")))
    }
}

mod line_ending_serde {
    use super::*;

    pub fn serialize<S: Serializer>(le: &LineEnding, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(line_ending_to_json_str(*le))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<LineEnding, D::Error> {
        let raw = String::deserialize(d)?;
        line_ending_from_json_str(&raw)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown LineEnding: {raw}")))
    }
}

/// User settings persisted as JSON (Swift `AppSettings`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    /// Empty = system monospaced font.
    pub font_name: String,
    /// Filters the font pickers without changing the active fonts.
    pub show_monospaced_fonts_only: bool,
    /// Empty = default Japanese fallback font (Windows: BIZ UDGothic, MS Gothic).
    #[serde(default)]
    pub japanese_font_name: String,
    pub font_size: f64,
    pub line_spacing: f64,
    pub use_ligatures: bool,
    /// Snap full-width characters to exactly two half-width columns.
    pub full_width_grid: bool,
    pub tab_width: usize,
    pub soft_tabs: bool,
    pub wrap_lines: bool,
    pub auto_indent: bool,
    /// Typing an opening bracket or a quote also inserts its partner.
    #[serde(default)]
    pub auto_pairs: bool,
    /// Marks the bracket at the caret and its partner.
    #[serde(default = "on")]
    pub highlight_brackets: bool,
    /// Marks the other places of a selected word.
    #[serde(default = "on")]
    pub highlight_same_word: bool,
    #[serde(default)]
    pub trim_on_save: bool,
    #[serde(default)]
    pub final_newline_on_save: bool,
    #[serde(default)]
    pub markdown_open_in_preview: bool,
    pub show_line_numbers: bool,
    pub highlight_current_line: bool,
    pub invisibles: InvisibleSettings,
    pub show_page_guide: bool,
    pub page_guide_column: usize,
    pub caret_blink: bool,
    pub caret_width: f64,
    pub light_theme: String,
    pub dark_theme: String,
    pub appearance: AppearanceMode,
    pub show_status_bar: bool,
    pub open_in_tabs: bool,
    #[serde(with = "encoding_serde")]
    pub default_encoding: TextEncoding,
    #[serde(with = "line_ending_serde")]
    pub default_line_ending: LineEnding,
    /// Above this size (MB), syntax highlighting and wrapping start disabled.
    #[serde(rename = "largeFileThresholdMB")]
    pub large_file_threshold_mb: usize,
    pub scroll_past_end: bool,
    pub always_show_scroll_bars: bool,
    pub show_minimap: bool,
    pub show_ruler: bool,
    pub language_overrides: BTreeMap<String, LanguageOverride>,
    /// Keys this version does not know (from a newer version or the other platform's app),
    /// kept so that saving does not drop them.
    #[serde(flatten)]
    pub unknown: BTreeMap<String, serde_json::Value>,
}

fn on() -> bool {
    true
}

impl Default for AppSettings {
    fn default() -> Self {
        Self::default_for(Platform::current())
    }
}

impl AppSettings {
    /// Returns the default settings for `platform`.
    /// On Windows, `default_line_ending` is [`LineEnding::Crlf`]; on macOS it is [`LineEnding::Lf`].
    pub fn default_for(platform: Platform) -> Self {
        let mut language_overrides = BTreeMap::new();
        language_overrides.insert(
            "Makefile".to_string(),
            LanguageOverride {
                tab_width: Some(8),
                soft_tabs: Some(false),
                wrap_lines: None,
            },
        );
        language_overrides.insert(
            "YAML".to_string(),
            LanguageOverride {
                tab_width: Some(2),
                soft_tabs: Some(true),
                wrap_lines: None,
            },
        );
        language_overrides.insert(
            "Python".to_string(),
            LanguageOverride {
                tab_width: Some(4),
                soft_tabs: Some(true),
                wrap_lines: None,
            },
        );
        language_overrides.insert(
            "Markdown".to_string(),
            LanguageOverride {
                tab_width: None,
                soft_tabs: None,
                wrap_lines: Some(true),
            },
        );

        let default_line_ending = match platform {
            Platform::Windows => LineEnding::Crlf,
            Platform::MacOs => LineEnding::Lf,
        };

        Self {
            font_name: String::new(),
            show_monospaced_fonts_only: true,
            japanese_font_name: String::new(),
            font_size: 13.0,
            line_spacing: 1.3,
            use_ligatures: false,
            full_width_grid: false,
            tab_width: 4,
            soft_tabs: false,
            wrap_lines: false,
            auto_indent: true,
            auto_pairs: false,
            highlight_brackets: true,
            highlight_same_word: true,
            trim_on_save: false,
            final_newline_on_save: false,
            markdown_open_in_preview: false,
            show_line_numbers: true,
            highlight_current_line: true,
            invisibles: InvisibleSettings::default(),
            show_page_guide: false,
            page_guide_column: 80,
            caret_blink: true,
            caret_width: 2.0,
            light_theme: "Paper".to_string(),
            dark_theme: "Midnight".to_string(),
            appearance: AppearanceMode::System,
            show_status_bar: true,
            open_in_tabs: true,
            default_encoding: TextEncoding::Utf8,
            default_line_ending,
            large_file_threshold_mb: 64,
            scroll_past_end: true,
            always_show_scroll_bars: true,
            show_minimap: false,
            show_ruler: true,
            language_overrides,
            unknown: BTreeMap::new(),
        }
    }

    /// Decodes JSON `data`, filling any missing keys from the current platform's defaults.
    ///
    /// Matches Swift `AppSettings.decodeMerging(_:)`:
    /// - Nested objects (such as `invisibles`) merge one level deep onto defaults.
    /// - `languageOverrides` replaces the default map as a whole when present.
    /// - Returns `None` if `data` is not a valid JSON object or fails type validation.
    pub fn decode_merging(data: &[u8]) -> Option<Self> {
        Self::decode_merging_with_defaults(data, &Self::default())
    }

    /// Like [`Self::decode_merging`], accepting a UTF-8 JSON string.
    pub fn decode_merging_str(json: &str) -> Option<Self> {
        Self::decode_merging(json.as_bytes())
    }

    /// Like [`Self::decode_merging`], merging onto an explicit `defaults` object (for example,
    /// [`Self::default_for`]).
    pub fn decode_merging_with_defaults(data: &[u8], defaults: &Self) -> Option<Self> {
        let mut base = match serde_json::to_value(defaults).ok()? {
            serde_json::Value::Object(map) => map,
            _ => return None,
        };
        let user = match serde_json::from_slice::<serde_json::Value>(data).ok()? {
            serde_json::Value::Object(map) => map,
            _ => return None,
        };
        for (k, v) in user {
            if k != "languageOverrides" {
                if let (serde_json::Value::Object(sub), Some(serde_json::Value::Object(b))) =
                    (&v, base.get_mut(&k))
                {
                    for (k2, v2) in sub {
                        b.insert(k2.clone(), v2.clone());
                    }
                    continue;
                }
            }
            base.insert(k, v);
        }
        serde_json::from_value(serde_json::Value::Object(base)).ok()
    }

    /// Serializes settings to pretty-printed JSON with sorted keys (matching Swift
    /// `JSONEncoder` with `[.prettyPrinted, .sortedKeys]`).
    pub fn to_json_pretty(&self) -> serde_json::Result<String> {
        let value = serde_json::to_value(self)?;
        serde_json::to_string_pretty(&value)
    }

    /// Effective tab width for `language` (falling back to `self.tab_width`), within the range
    /// the settings window offers (1–16): the file may hold anything.
    pub fn tab_width_for(&self, language: Option<&str>) -> usize {
        language
            .and_then(|l| self.language_overrides.get(l)?.tab_width)
            .unwrap_or(self.tab_width)
            .clamp(1, 16)
    }

    /// Effective soft-tabs setting for `language`.
    pub fn soft_tabs_for(&self, language: Option<&str>) -> bool {
        language
            .and_then(|l| self.language_overrides.get(l)?.soft_tabs)
            .unwrap_or(self.soft_tabs)
    }

    /// Effective wrap-lines setting for `language`.
    pub fn wrap_lines_for(&self, language: Option<&str>) -> bool {
        language
            .and_then(|l| self.language_overrides.get(l)?.wrap_lines)
            .unwrap_or(self.wrap_lines)
    }

    /// Large-file threshold in bytes (`large_file_threshold_mb << 20`).
    pub fn large_file_threshold_bytes(&self) -> usize {
        self.large_file_threshold_mb.saturating_mul(1 << 20)
    }

    /// Toggles all invisible-character flags off if any primary flag (tabs/spaces/newlines) is on,
    /// otherwise turns all flags on (matching `EditorWindowController.toggleInvisibles`).
    pub fn toggle_invisibles(&mut self) {
        self.invisibles = if self.invisibles.any_primary_enabled() {
            InvisibleSettings::all_off()
        } else {
            InvisibleSettings::all_on()
        };
    }

    /// Picks the active theme from `themes` for light/dark appearance.
    pub fn theme<'a>(&self, themes: &'a [Theme], dark: bool) -> &'a Theme {
        select_theme(themes, &self.light_theme, &self.dark_theme, dark)
    }
}
