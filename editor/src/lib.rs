//! OS-independent editor logic on top of `lightwrite-core`, ported from the Mac app's Swift side
//! (`Sources/LightWrite/`) without changing behaviour. The Windows app (`win`) uses it directly.
//! Fonts, IME, clipboard, file watching, dialogs and drawing stay in the app.

pub mod commands;
pub mod document;
pub mod find;
pub mod follow;
pub mod goto;
pub mod grep;
pub mod layout;
pub mod recent;
pub mod rect;
pub mod session;
pub mod settings;
pub mod theme;
pub mod transform;

pub use commands::{ClipboardKind, ClipboardPayload, EditPlan};
pub use document::{DocumentState, LoadWarning, StatusBarInfo, ALL_ENCODINGS, ALL_LINE_ENDINGS};
pub use goto::{parse_line_column, resolve_go_to, GoToTarget};
pub use grep::{
    format_hit_display, format_status_finished, format_status_searching, relative_display_path,
    strip_verbatim_prefix, FileGroup, GrepPrefs, GrepResults, HitDisplay, ResultRow,
    MAX_DISPLAY_UTF16,
};
pub use recent::{RecentFiles, MAX_RECENT_FILES};
pub use rect::{RectEditResult, RectExtendResult, RectSelection};
pub use settings::{AppSettings, AppearanceMode, InvisibleSettings, LanguageOverride, Platform};
pub use theme::{Rgba, Theme};
