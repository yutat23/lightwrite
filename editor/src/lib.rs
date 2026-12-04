//! OS-independent editor logic on top of `lightwrite-core`, ported from the Mac app's Swift side
//! (`Sources/LightWrite/`) without changing behaviour. The Windows app (`win`) uses it directly.
//! Fonts, IME, clipboard, file watching, dialogs and drawing stay in the app.

pub mod commands;
pub mod document;
pub mod goto;
pub mod layout;
pub mod rect;
pub mod settings;
pub mod theme;
pub mod transform;

pub use commands::{ClipboardKind, ClipboardPayload, EditPlan};
pub use document::{DocumentState, LoadWarning, StatusBarInfo};
pub use goto::{parse_line_column, resolve_go_to, GoToTarget};
pub use rect::{RectEditResult, RectExtendResult, RectSelection};
pub use settings::{AppSettings, AppearanceMode, InvisibleSettings, LanguageOverride, Platform};
pub use theme::{Rgba, Theme};
