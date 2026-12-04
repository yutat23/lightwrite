//! The command table: menus, accelerators and the keys that trigger them all come from here.

use windows::core::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::util::wide;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum Command {
    NewWindow = 100,
    Close,
    Exit,
    Undo = 200,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
    Delete = 220,
    SelectLine,
    SelectWord,
    AddNextMatch,
    Indent,
    Outdent,
    ToggleComment,
    DuplicateLine,
    DeleteLine,
    MoveLineUp,
    MoveLineDown,
    SortLines,
    RemoveDuplicateLines,
    TrimTrailingWhitespace,
    Uppercase,
    Lowercase,
    Capitalize,
    ToHalfWidth,
    ToFullWidth,
    ToggleWrap = 300,
    FontBigger,
    FontSmaller,
    FontReset,
}

impl Command {
    pub fn from_id(id: u16) -> Option<Command> {
        TABLE.iter().find(|e| e.cmd as u16 == id).map(|e| e.cmd)
    }
}

const C: u8 = FCONTROL.0;
const S: u8 = FSHIFT.0;
const A: u8 = FALT.0;

pub struct Key {
    pub mods: u8,
    pub vk: u16,
    pub label: &'static str,
}

pub struct Entry {
    pub menu: usize,
    pub cmd: Command,
    pub title: &'static str,
    pub keys: &'static [Key],
}

pub const MENUS: [&str; 3] = ["ファイル(&F)", "編集(&E)", "表示(&V)"];

/// Commands shown in a submenu of their menu (the submenu goes where its first command is).
pub const SUBMENUS: &[(&str, &[Command])] = &[
    ("選択(&S)", &[Command::SelectLine, Command::SelectWord, Command::AddNextMatch]),
    (
        "行(&I)",
        &[
            Command::Indent,
            Command::Outdent,
            Command::ToggleComment,
            Command::DuplicateLine,
            Command::DeleteLine,
            Command::MoveLineUp,
            Command::MoveLineDown,
            Command::SortLines,
            Command::RemoveDuplicateLines,
            Command::TrimTrailingWhitespace,
        ],
    ),
    (
        "変換(&V)",
        &[Command::Uppercase, Command::Lowercase, Command::Capitalize, Command::ToHalfWidth, Command::ToFullWidth],
    ),
];

/// Commands with a separator before them (in their menu or submenu).
pub const SEPARATED: &[Command] = &[
    Command::Cut,
    Command::SelectLine,
    Command::DuplicateLine,
    Command::SortLines,
    Command::ToHalfWidth,
    Command::FontBigger,
];

/// Menu bar order.
pub const TABLE: &[Entry] = &[
    Entry { menu: 0, cmd: Command::NewWindow, title: "新規(&N)", keys: &[Key { mods: C, vk: b'N' as u16, label: "Ctrl+N" }] },
    Entry { menu: 0, cmd: Command::Close, title: "閉じる(&C)", keys: &[Key { mods: C, vk: b'W' as u16, label: "Ctrl+W" }] },
    Entry { menu: 0, cmd: Command::Exit, title: "終了(&X)", keys: &[] },
    Entry { menu: 1, cmd: Command::Undo, title: "元に戻す(&U)", keys: &[Key { mods: C, vk: b'Z' as u16, label: "Ctrl+Z" }] },
    Entry {
        menu: 1,
        cmd: Command::Redo,
        title: "やり直し(&R)",
        keys: &[Key { mods: C, vk: b'Y' as u16, label: "Ctrl+Y" }, Key { mods: C | S, vk: b'Z' as u16, label: "Ctrl+Shift+Z" }],
    },
    Entry { menu: 1, cmd: Command::Cut, title: "切り取り(&T)", keys: &[Key { mods: C, vk: b'X' as u16, label: "Ctrl+X" }] },
    Entry { menu: 1, cmd: Command::Copy, title: "コピー(&C)", keys: &[Key { mods: C, vk: b'C' as u16, label: "Ctrl+C" }] },
    Entry { menu: 1, cmd: Command::Paste, title: "貼り付け(&P)", keys: &[Key { mods: C, vk: b'V' as u16, label: "Ctrl+V" }] },
    Entry { menu: 1, cmd: Command::Delete, title: "削除(&L)", keys: &[] },
    Entry { menu: 1, cmd: Command::SelectAll, title: "すべて選択(&A)", keys: &[Key { mods: C, vk: b'A' as u16, label: "Ctrl+A" }] },
    Entry { menu: 1, cmd: Command::SelectLine, title: "行を選択", keys: &[Key { mods: C, vk: b'L' as u16, label: "Ctrl+L" }] },
    Entry { menu: 1, cmd: Command::SelectWord, title: "単語を選択", keys: &[] },
    Entry { menu: 1, cmd: Command::AddNextMatch, title: "次の一致を選択に追加", keys: &[Key { mods: C, vk: b'D' as u16, label: "Ctrl+D" }] },
    Entry { menu: 1, cmd: Command::Indent, title: "インデント", keys: &[Key { mods: C, vk: VK_OEM_6.0, label: "Ctrl+]" }] },
    Entry { menu: 1, cmd: Command::Outdent, title: "インデント解除", keys: &[Key { mods: C, vk: VK_OEM_4.0, label: "Ctrl+[" }] },
    Entry { menu: 1, cmd: Command::ToggleComment, title: "コメントの切り替え", keys: &[Key { mods: C, vk: VK_OEM_2.0, label: "Ctrl+/" }] },
    Entry { menu: 1, cmd: Command::DuplicateLine, title: "行を複製", keys: &[Key { mods: C | S, vk: b'D' as u16, label: "Ctrl+Shift+D" }] },
    Entry { menu: 1, cmd: Command::DeleteLine, title: "行を削除", keys: &[Key { mods: C | S, vk: b'K' as u16, label: "Ctrl+Shift+K" }] },
    Entry { menu: 1, cmd: Command::MoveLineUp, title: "行を上へ移動", keys: &[Key { mods: A, vk: VK_UP.0, label: "Alt+↑" }] },
    Entry { menu: 1, cmd: Command::MoveLineDown, title: "行を下へ移動", keys: &[Key { mods: A, vk: VK_DOWN.0, label: "Alt+↓" }] },
    Entry { menu: 1, cmd: Command::SortLines, title: "行をソート", keys: &[] },
    Entry { menu: 1, cmd: Command::RemoveDuplicateLines, title: "重複行を削除", keys: &[] },
    Entry { menu: 1, cmd: Command::TrimTrailingWhitespace, title: "行末の空白を削除", keys: &[] },
    Entry { menu: 1, cmd: Command::Uppercase, title: "大文字に", keys: &[Key { mods: C | S, vk: b'U' as u16, label: "Ctrl+Shift+U" }] },
    Entry { menu: 1, cmd: Command::Lowercase, title: "小文字に", keys: &[Key { mods: C, vk: b'U' as u16, label: "Ctrl+U" }] },
    Entry { menu: 1, cmd: Command::Capitalize, title: "先頭を大文字に", keys: &[] },
    Entry { menu: 1, cmd: Command::ToHalfWidth, title: "全角 → 半角", keys: &[] },
    Entry { menu: 1, cmd: Command::ToFullWidth, title: "半角 → 全角", keys: &[] },
    Entry { menu: 2, cmd: Command::ToggleWrap, title: "折り返し(&W)", keys: &[Key { mods: A, vk: b'Z' as u16, label: "Alt+Z" }] },
    Entry {
        menu: 2,
        cmd: Command::FontBigger,
        title: "文字を大きく",
        keys: &[
            Key { mods: C, vk: VK_OEM_PLUS.0, label: "Ctrl++" },
            Key { mods: C | S, vk: VK_OEM_PLUS.0, label: "" },
            Key { mods: C, vk: VK_ADD.0, label: "" },
        ],
    },
    Entry {
        menu: 2,
        cmd: Command::FontSmaller,
        title: "文字を小さく",
        keys: &[Key { mods: C, vk: VK_OEM_MINUS.0, label: "Ctrl+-" }, Key { mods: C, vk: VK_SUBTRACT.0, label: "" }],
    },
    Entry { menu: 2, cmd: Command::FontReset, title: "標準の文字サイズ", keys: &[Key { mods: C, vk: b'0' as u16, label: "Ctrl+0" }] },
];

fn submenu_of(cmd: Command) -> Option<usize> {
    SUBMENUS.iter().position(|(_, cmds)| cmds.contains(&cmd))
}

fn append_item(menu: HMENU, e: &Entry) -> Result<()> {
    let label = match e.keys.first() {
        Some(k) if !k.label.is_empty() => format!("{}\t{}", e.title, k.label),
        _ => e.title.to_string(),
    };
    let w = wide(&label);
    unsafe {
        if SEPARATED.contains(&e.cmd) && GetMenuItemCount(Some(menu)) > 0 {
            AppendMenuW(menu, MF_SEPARATOR, 0, None)?;
        }
        AppendMenuW(menu, MF_STRING, e.cmd as usize, PCWSTR(w.as_ptr()))
    }
}

pub fn build_menu() -> Result<HMENU> {
    unsafe {
        let bar = CreateMenu()?;
        for (i, name) in MENUS.iter().enumerate() {
            let popup = CreatePopupMenu()?;
            let mut done = vec![false; SUBMENUS.len()];
            for e in TABLE.iter().filter(|e| e.menu == i) {
                match submenu_of(e.cmd) {
                    None => append_item(popup, e)?,
                    Some(k) if !done[k] => {
                        done[k] = true;
                        let sub = CreatePopupMenu()?;
                        for c in SUBMENUS[k].1 {
                            if let Some(e) = TABLE.iter().find(|e| e.cmd == *c) {
                                append_item(sub, e)?;
                            }
                        }
                        if GetMenuItemCount(Some(popup)) > 0 {
                            AppendMenuW(popup, MF_SEPARATOR, 0, None)?;
                        }
                        let w = wide(SUBMENUS[k].0);
                        AppendMenuW(popup, MF_POPUP, sub.0 as usize, PCWSTR(w.as_ptr()))?;
                    }
                    Some(_) => {}
                }
            }
            let w = wide(name);
            AppendMenuW(bar, MF_POPUP, popup.0 as usize, PCWSTR(w.as_ptr()))?;
        }
        Ok(bar)
    }
}

pub fn build_accelerators() -> Result<HACCEL> {
    let accels: Vec<ACCEL> = TABLE
        .iter()
        .flat_map(|e| e.keys.iter().map(move |k| ACCEL { fVirt: ACCEL_VIRT_FLAGS(FVIRTKEY.0 | k.mods), key: k.vk, cmd: e.cmd as u16 }))
        .collect();
    unsafe { CreateAcceleratorTableW(&accels) }
}
