//! OS-independent editor logic on top of `lightwrite-core`, ported from the Mac app's Swift side
//! (`Sources/LightWrite/`) without changing behaviour. The Windows app (`win`) uses it directly.
//! Fonts, IME, clipboard, file watching, dialogs and drawing stay in the app.

pub mod layout;
