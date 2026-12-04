//! Editor color themes (Swift `Theme.swift` and `PopularThemes.swift`).
//!
//! Built-in themes are embedded from `editor/data/themes.json` (shared with the Mac app) and user
//! themes are loaded from JSON files with the same schema.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use lightwrite_core::syntax::TokenType;
use serde::{Deserialize, Serialize};

/// Parsed sRGB color with 8-bit channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Parses `#RRGGBB` or `#RRGGBBAA` (leading `#` optional, surrounding whitespace trimmed),
    /// matching Swift `NSColor(hex:)`.
    pub fn parse_hex(hex: &str) -> Option<Self> {
        let s = hex.trim();
        let s = s.strip_prefix('#').unwrap_or(s);
        if (s.len() != 6 && s.len() != 8) || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let v = u32::from_str_radix(s, 16).ok()?;
        if s.len() == 6 {
            Some(Self {
                r: ((v >> 16) & 0xFF) as u8,
                g: ((v >> 8) & 0xFF) as u8,
                b: (v & 0xFF) as u8,
                a: 0xFF,
            })
        } else {
            Some(Self {
                r: ((v >> 24) & 0xFF) as u8,
                g: ((v >> 16) & 0xFF) as u8,
                b: ((v >> 8) & 0xFF) as u8,
                a: (v & 0xFF) as u8,
            })
        }
    }

    /// Returns normalized `[r, g, b, a]` in `0.0..=1.0` (e.g. for Direct2D).
    #[inline]
    pub fn to_f32_rgba(self) -> [f32; 4] {
        [
            self.r as f32 / 255.0,
            self.g as f32 / 255.0,
            self.b as f32 / 255.0,
            self.a as f32 / 255.0,
        ]
    }
}

/// Editor color theme. Colors are `#RRGGBB` or `#RRGGBBAA`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Theme {
    pub name: String,
    pub is_dark: bool,
    pub background: String,
    pub foreground: String,
    pub selection: String,
    pub inactive_selection: String,
    pub current_line: String,
    pub caret: String,
    pub gutter_background: String,
    pub gutter_foreground: String,
    pub gutter_current: String,
    pub gutter_border: String,
    pub invisible: String,
    pub find_match: String,
    pub find_current: String,
    pub page_guide: String,
    pub tokens: BTreeMap<String, String>,
}

impl Theme {
    /// Built-in themes loaded from `editor/data/themes.json`.
    /// The first two entries (`Paper` and `Midnight`) are the light / dark fallbacks.
    pub fn builtins() -> &'static [Theme] {
        static BUILTINS: OnceLock<Vec<Theme>> = OnceLock::new();
        BUILTINS.get_or_init(|| {
            serde_json::from_str(include_str!("../data/themes.json"))
                .expect("built-in themes.json must be valid")
        })
    }

    /// Default light fallback theme (`Paper`).
    pub fn default_light() -> &'static Theme {
        &Self::builtins()[0]
    }

    /// Default dark fallback theme (`Midnight`).
    pub fn default_dark() -> &'static Theme {
        &Self::builtins()[1]
    }

    /// Sample theme written by "Create Sample Theme" (`Midnight` renamed to `"My Theme"`).
    pub fn sample() -> Theme {
        let mut t = Self::default_dark().clone();
        t.name = "My Theme".to_string();
        t
    }

    /// Parses one theme from a JSON string.
    pub fn from_json(json: &str) -> serde_json::Result<Self> {
        serde_json::from_str(json)
    }

    /// Parses one theme from UTF-8 JSON bytes.
    pub fn from_json_bytes(bytes: &[u8]) -> serde_json::Result<Self> {
        serde_json::from_slice(bytes)
    }

    /// Serializes this theme to pretty-printed JSON with sorted keys.
    pub fn to_json_pretty(&self) -> serde_json::Result<String> {
        let value = serde_json::to_value(self)?;
        serde_json::to_string_pretty(&value)
    }

    /// Looks up the hex string for `token`, if defined by this theme.
    pub fn token_hex(&self, token: TokenType) -> Option<&str> {
        self.tokens.get(token_type_key(token)).map(String::as_str)
    }

    /// Looks up and parses the color for `token`, if defined and valid.
    pub fn token_color(&self, token: TokenType) -> Option<Rgba> {
        self.token_hex(token).and_then(Rgba::parse_hex)
    }

    /// Parses a color hex string using the same rule as Swift `Theme.color(_:)`.
    pub fn parse_color(hex: &str) -> Option<Rgba> {
        Rgba::parse_hex(hex)
    }
}

/// JSON key name for a [`TokenType`] (matches Swift `TokenType.rawValue`).
pub fn token_type_key(token: TokenType) -> &'static str {
    match token {
        TokenType::Plain => "plain",
        TokenType::Keyword => "keyword",
        TokenType::Type => "type",
        TokenType::Constant => "constant",
        TokenType::String => "string",
        TokenType::Comment => "comment",
        TokenType::Number => "number",
        TokenType::Function => "function",
        TokenType::Attribute => "attribute",
        TokenType::Tag => "tag",
        TokenType::Heading => "heading",
        TokenType::Emphasis => "emphasis",
        TokenType::Link => "link",
        TokenType::Operator => "operator",
        TokenType::Variable => "variable",
        TokenType::Preprocessor => "preprocessor",
        TokenType::Regexp => "regexp",
    }
}

/// Combines built-in themes with `user_themes`. A user theme with the same name replaces the
/// earlier entry and is appended at the end (matching Swift `SettingsStore.loadUserThemes`).
pub fn merge_user_themes(user_themes: impl IntoIterator<Item = Theme>) -> Vec<Theme> {
    let mut all = Theme::builtins().to_vec();
    for theme in user_themes {
        all.retain(|t| t.name != theme.name);
        all.push(theme);
    }
    all
}

/// Loads all valid `*.json` user theme files from `dir` (sorted by file name) and merges them over
/// [`Theme::builtins`]. Missing directories and invalid files are ignored, matching Swift.
pub fn load_themes_from_dir(dir: &Path) -> Vec<Theme> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Theme::builtins().to_vec();
    };
    let mut paths: Vec<_> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.extension()
                .and_then(|s| s.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("json"))
        })
        .collect();
    paths.sort();

    let mut user_themes = Vec::new();
    for path in paths {
        if let Ok(bytes) = fs::read(&path) {
            if let Ok(theme) = Theme::from_json_bytes(&bytes) {
                user_themes.push(theme);
            }
        }
    }
    merge_user_themes(user_themes)
}

/// Picks the theme configured for light/dark appearance, falling back to `Paper` / `Midnight`.
pub fn select_theme<'a>(
    themes: &'a [Theme],
    light_name: &str,
    dark_name: &str,
    dark: bool,
) -> &'a Theme {
    let target = if dark { dark_name } else { light_name };
    themes
        .iter()
        .find(|t| t.name == target)
        .unwrap_or_else(|| {
            if dark {
                Theme::default_dark()
            } else {
                Theme::default_light()
            }
        })
}
