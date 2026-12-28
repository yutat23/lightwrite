//! LightWrite for Windows (docs/WINDOWS-PORT.md, stage 4).
//!
//! One top-level window per document (`frame`), with the editor in a child window (`view`).
//! Each window keeps its own state behind `GWLP_USERDATA`; calls that send messages synchronously
//! (IME, focus, window positions, dialogs) are made with that state not borrowed.
//!
//! Environment variables for automated checks:
//! - `LIGHTWRITE_LOG`       append log lines to this file
//! - `LIGHTWRITE_SELFTEST=1` run the in-app checks (`selftest`), log them and exit with the failure count
//! - `LIGHTWRITE_BENCH_FILE` open this file and log timings (`LIGHTWRITE_BENCH_WRAP` also turns wrapping on)
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod access;
#[cfg(windows)]
mod app;
#[cfg(windows)]
mod backdrop;
#[cfg(windows)]
mod chrome;
#[cfg(windows)]
mod clipboard;
#[cfg(windows)]
mod commands;
#[cfg(windows)]
mod darkmode;
#[cfg(windows)]
mod decor;
#[cfg(windows)]
mod dialog;
#[cfg(windows)]
mod dnd;
#[cfg(windows)]
mod edit;
#[cfg(windows)]
mod file;
#[cfg(windows)]
mod findbar;
#[cfg(windows)]
mod frame;
#[cfg(windows)]
mod grep;
#[cfg(windows)]
mod ime;
#[cfg(windows)]
mod markdown;
#[cfg(windows)]
mod mouse;
#[cfg(windows)]
mod overview;
#[cfg(windows)]
mod prefs;
#[cfg(windows)]
mod render;
#[cfg(windows)]
mod scrollbar;
#[cfg(windows)]
mod selftest;
#[cfg(windows)]
mod settings;
#[cfg(windows)]
mod shell;
#[cfg(windows)]
mod statusbar;
#[cfg(windows)]
mod text;
#[cfg(windows)]
mod titlebar;
#[cfg(windows)]
mod util;
#[cfg(windows)]
mod update;
#[cfg(windows)]
mod workspace;
#[cfg(windows)]
mod view;

#[cfg(windows)]
fn main() {
    let code = app::run();
    if code == 0 {
        update::finish();
    }
    std::process::exit(code);
}

#[cfg(not(windows))]
fn main() {
    eprintln!("LightWrite for Windows runs only on Windows.");
    std::process::exit(1);
}
