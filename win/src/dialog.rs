//! Questions and errors as task dialogs (docs/WINDOWS-PORT.md, stage 5d): the question in large
//! type, the details under it, and buttons that say what they do ("保存", "保存しない") rather
//! than はい / いいえ. If the task dialog cannot be shown, a message box asks instead.
//!
//! Task dialogs keep the system's light look in dark mode (Windows has no dark theme for them),
//! as message boxes and file dialogs do.

use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::util::wide;

/// The result when the dialog was cancelled (Esc, the close box or the Cancel button).
pub const CANCEL: i32 = IDCANCEL.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    None,
    Warning,
    Error,
}

/// Asks `instruction` with `content` under it. `buttons` are the choices (id and label, `&` before
/// the access key), shown before a Cancel button; `default` is the id Enter picks. Returns the id
/// chosen, or [`CANCEL`].
pub fn ask(owner: HWND, instruction: &str, content: &str, buttons: &[(i32, &str)], default: i32, icon: Icon) -> i32 {
    show(owner, instruction, content, buttons, default, icon, TDCBF_CANCEL_BUTTON)
}

/// Asks to do `verb` (the one button besides Cancel). Returns whether it was chosen. These
/// questions are about losing something (unsaved changes, characters), so Enter cancels.
pub fn confirm(owner: HWND, instruction: &str, content: &str, verb: &str) -> bool {
    const DO: i32 = 100;
    ask(owner, instruction, content, &[(DO, verb)], CANCEL, Icon::Warning) == DO
}

/// Shows an error with an OK button.
pub fn error(owner: HWND, instruction: &str, content: &str) {
    show(owner, instruction, content, &[], IDOK.0, Icon::Error, TDCBF_OK_BUTTON);
}

fn show(
    owner: HWND,
    instruction: &str,
    content: &str,
    buttons: &[(i32, &str)],
    default: i32,
    icon: Icon,
    common: TASKDIALOG_COMMON_BUTTON_FLAGS,
) -> i32 {
    let title = wide("LightWrite");
    let instruction_w = wide(instruction);
    let content_w = wide(content);
    let labels: Vec<Vec<u16>> = buttons.iter().map(|(_, t)| wide(t)).collect();
    let items: Vec<TASKDIALOG_BUTTON> = buttons
        .iter()
        .zip(&labels)
        .map(|((id, _), t)| TASKDIALOG_BUTTON { nButtonID: *id, pszButtonText: PCWSTR(t.as_ptr()) })
        .collect();
    let mut config = TASKDIALOGCONFIG {
        cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: owner,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION | TDF_POSITION_RELATIVE_TO_WINDOW,
        dwCommonButtons: common,
        pszWindowTitle: PCWSTR(title.as_ptr()),
        pszMainInstruction: PCWSTR(instruction_w.as_ptr()),
        pszContent: if content.is_empty() { PCWSTR::null() } else { PCWSTR(content_w.as_ptr()) },
        cButtons: items.len() as u32,
        pButtons: if items.is_empty() { std::ptr::null() } else { items.as_ptr() },
        nDefaultButton: default,
        ..Default::default()
    };
    config.Anonymous1.pszMainIcon = match icon {
        Icon::None => PCWSTR::null(),
        Icon::Warning => TD_WARNING_ICON,
        Icon::Error => TD_ERROR_ICON,
    };
    let mut pressed = 0i32;
    if unsafe { TaskDialogIndirect(&config, Some(&mut pressed), None, None) }.is_ok() {
        return pressed;
    }
    message_box(owner, instruction, content, buttons, default, icon, common)
}

/// The same question as a message box: one choice is OK / Cancel, two are Yes / No / Cancel.
fn message_box(
    owner: HWND,
    instruction: &str,
    content: &str,
    buttons: &[(i32, &str)],
    default: i32,
    icon: Icon,
    common: TASKDIALOG_COMMON_BUTTON_FLAGS,
) -> i32 {
    let text = if content.is_empty() { instruction.to_string() } else { format!("{instruction}\n\n{content}") };
    let text = wide(&text);
    let title = wide("LightWrite");
    let icon = match icon {
        Icon::None => MESSAGEBOX_STYLE(0),
        Icon::Warning => MB_ICONWARNING,
        Icon::Error => MB_ICONERROR,
    };
    let style = match buttons.len() {
        0 if common == TDCBF_OK_BUTTON => MB_OK,
        0 | 1 => MB_OKCANCEL,
        _ => MB_YESNOCANCEL,
    };
    // The same default button: Cancel is the last one, a choice is its place in `buttons`.
    let position = match buttons.iter().position(|(id, _)| *id == default) {
        Some(i) => i,
        None if default == CANCEL => buttons.len().max(1),
        None => 0,
    };
    let default_style = [MB_DEFBUTTON1, MB_DEFBUTTON2, MB_DEFBUTTON3].get(position).copied().unwrap_or(MB_DEFBUTTON1);
    let r = unsafe {
        MessageBoxW(Some(owner), PCWSTR(text.as_ptr()), PCWSTR(title.as_ptr()), style | icon | default_style)
    };
    match (r, buttons) {
        (IDOK, [(id, _), ..]) | (IDYES, [(id, _), ..]) => *id,
        (IDNO, [_, (id, _), ..]) => *id,
        (IDOK, []) => IDOK.0,
        _ => CANCEL,
    }
}
