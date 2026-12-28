//! Plain-text clipboard (CF_UNICODETEXT). Text goes out with CRLF and comes in with LF, as the
//! document keeps LF internally. Whole-line and rectangular copies are marked with the formats
//! Visual Studio uses (`MSDEVLineSelect`, `MSDEVColumnSelect`), so they paste the same way there.

use lightwrite_editor::commands::{ClipboardKind, ClipboardPayload};
use windows::core::w;

use windows::Win32::Foundation::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::CF_UNICODETEXT;

// Keep isolated UI tests from replacing the user's clipboard, including via VM sharing.
thread_local! {
    static TEST_CLIPBOARD: std::cell::RefCell<Option<(String, ClipboardKind)>> = const { std::cell::RefCell::new(None) };
}

pub fn isolate_for_test() {
    TEST_CLIPBOARD.with(|clip| *clip.borrow_mut() = Some((String::new(), ClipboardKind::Normal)));
}

/// Opens the clipboard, waiting a little while another program has it open: clipboard managers
/// and the clipboard sharing of virtual machines read it right after each copy.
fn open(hwnd: HWND) -> bool {
    for attempt in 0..10 {
        if unsafe { OpenClipboard(Some(hwnd)) }.is_ok() {
            return true;
        }
        if attempt < 9 {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    false
}

fn marker(kind: ClipboardKind) -> Option<u32> {
    let name = match kind {
        ClipboardKind::Normal => return None,
        ClipboardKind::FullLine => w!("MSDEVLineSelect"),
        ClipboardKind::Rectangular => w!("MSDEVColumnSelect"),
    };
    match unsafe { RegisterClipboardFormatW(name) } {
        0 => None,
        f => Some(f),
    }
}

/// Puts `payload` on the clipboard with its marker.
pub fn set_payload(hwnd: HWND, payload: &ClipboardPayload) -> bool {
    if TEST_CLIPBOARD.with(|clip| {
        if let Some(item) = clip.borrow_mut().as_mut() {
            *item = (payload.text.clone(), payload.kind);
            return true;
        }
        false
    }) { return true; }
    set_text_marked(hwnd, &payload.text, marker(payload.kind))
}

/// The clipboard's text and kind, read in one session (so they belong to the same copy).
pub fn get_payload(hwnd: HWND) -> Option<(String, ClipboardKind)> {
    read(hwnd)
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn set_text(hwnd: HWND, text: &str) -> bool {
    set_payload(hwnd, &ClipboardPayload { text: text.to_string(), kind: ClipboardKind::Normal })
}

fn set_text_marked(hwnd: HWND, text: &str, marker: Option<u32>) -> bool {
    let units: Vec<u16> = text.replace('\n', "\r\n").encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        // The text is ready before the clipboard is emptied: a failure keeps what was there.
        let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2) else { return false };
        let p = GlobalLock(mem) as *mut u16;
        if p.is_null() {
            let _ = GlobalFree(Some(mem));
            return false;
        }
        std::ptr::copy_nonoverlapping(units.as_ptr(), p, units.len());
        let _ = GlobalUnlock(mem);
        if !open(hwnd) {
            let _ = GlobalFree(Some(mem));
            return false;
        }
        let ok = (|| {
            if EmptyClipboard().is_err() {
                let _ = GlobalFree(Some(mem));
                return None;
            }
            // The clipboard owns the memory once this succeeds.
            if SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(mem.0))).is_err() {
                let _ = GlobalFree(Some(mem));
                return None;
            }
            if let Some(f) = marker {
                // The marker's content does not matter (Visual Studio puts an empty block).
                if let Ok(m) = GlobalAlloc(GMEM_MOVEABLE, 1) {
                    if SetClipboardData(f, Some(HANDLE(m.0))).is_err() {
                        let _ = GlobalFree(Some(m));
                    }
                }
            }
            Some(())
        })()
        .is_some();
        let _ = CloseClipboard();
        ok
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn get_text(hwnd: HWND) -> Option<String> {
    read(hwnd).map(|(t, _)| t)
}

fn read(hwnd: HWND) -> Option<(String, ClipboardKind)> {
    if let Some(text) = TEST_CLIPBOARD.with(|clip| clip.borrow().clone()) { return Some(text); }
    unsafe {
        if !open(hwnd) {
            return None;
        }
        let text = (|| {
            let h = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
            let mem = HGLOBAL(h.0);
            let p = GlobalLock(mem) as *const u16;
            if p.is_null() {
                return None;
            }
            let max = GlobalSize(mem) / 2;
            let s = std::slice::from_raw_parts(p, max);
            let n = s.iter().position(|&u| u == 0).unwrap_or(max);
            let text = String::from_utf16_lossy(&s[..n]);
            let _ = GlobalUnlock(mem);
            Some(text)
        })();
        let has = |k| marker(k).is_some_and(|f| IsClipboardFormatAvailable(f).is_ok());
        let kind = if has(ClipboardKind::Rectangular) {
            ClipboardKind::Rectangular
        } else if has(ClipboardKind::FullLine) {
            ClipboardKind::FullLine
        } else {
            ClipboardKind::Normal
        };
        let _ = CloseClipboard();
        text.map(|t| (t.replace("\r\n", "\n").replace('\r', "\n"), kind))
    }
}
