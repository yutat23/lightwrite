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

/// `None` entries in the table are separators.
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
    Entry { menu: 1, cmd: Command::SelectAll, title: "すべて選択(&A)", keys: &[Key { mods: C, vk: b'A' as u16, label: "Ctrl+A" }] },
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

pub fn build_menu() -> Result<HMENU> {
    unsafe {
        let bar = CreateMenu()?;
        for (i, name) in MENUS.iter().enumerate() {
            let sub = CreatePopupMenu()?;
            for e in TABLE.iter().filter(|e| e.menu == i) {
                let label = match e.keys.first() {
                    Some(k) if !k.label.is_empty() => format!("{}\t{}", e.title, k.label),
                    _ => e.title.to_string(),
                };
                let w = wide(&label);
                AppendMenuW(sub, MF_STRING, e.cmd as usize, PCWSTR(w.as_ptr()))?;
            }
            let w = wide(name);
            AppendMenuW(bar, MF_POPUP, sub.0 as usize, PCWSTR(w.as_ptr()))?;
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
