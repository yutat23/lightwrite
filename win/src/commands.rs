//! The command table: menus, accelerators and the keys that trigger them all come from here.

use lightwrite_core::load::TextEncoding;
use lightwrite_editor::document::ALL_ENCODINGS;
use lightwrite_editor::recent::MAX_RECENT_FILES;
use windows::core::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::util::wide;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum Command {
    NewWindow = 100,
    Open,
    Save,
    SaveAs,
    Revert,
    Duplicate,
    RevealInExplorer,
    Settings,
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
    AllMatches,
    GoToBracket,
    SelectInBrackets,
    JoinLines,
    SortLinesDescending,
    ReverseLines,
    TabsToSpaces,
    SpacesToTabs,
    ToggleWrap = 300,
    FontBigger,
    FontSmaller,
    FontReset,
    ToggleLineNumbers,
    ToggleInvisibles,
    ToggleStatusBar,
    ToggleRuler,
    ToggleMinimap,
    Find = 400,
    Replace,
    FindNext,
    FindPrevious,
    UseSelectionForFind,
    ReplaceAll,
    Grep,
    GoToLine,
    ReopenClosed = 500,
    CopyPath,
    ReadOnly,
    Follow,
    PauseFollow,
    Split,
    SaveSession,
    RestoreSession,
    ToggleBookmark,
    NextBookmark,
    PreviousBookmark,
    ClearBookmarks,
    MarkRed,
    MarkBlue,
    MarkGreen,
    MarkYellow,
    MarkPurple,
    ClearMarkers,
    Filter,
    FilterNumbered,
    Exclude,
    Extract,
    Count,
    CsvToTsv,
    TsvToCsv,
    CsvColumn,
    PrettyJson,
    MinifyJson,
    DiffSaved,
    DiffFile,
    CheckUpdate,
    AutoUpdate,
    MdEdit = 600,
    MdSplit,
    MdPreview,
    MdSource,
    MdRefresh,
    MdFollow,
    MdDefault,
    MdContents,
    MdPrior,
    MdNext,
    MdHeading1,
    MdHeading2,
    MdHeading3,
    MdHeading4,
    MdHeading5,
    MdHeading6,
    MdBold,
    MdItalic,
    MdStrike,
    MdLink,
    MdCode,
    MdFence,
    MdQuote,
    MdBullet,
    MdNumber,
    MdTask,
    MdTable,
    MdAlign,
}

impl Command {
    pub fn from_id(id: u16) -> Option<Command> {
        TABLE.iter().find(|e| e.cmd as u16 == id).map(|e| e.cmd)
    }
}

/// Dynamic command IDs for recent files and "Reopen with Encoding" submenus.
pub const ID_RECENT_BASE: u16 = 1000;
pub const ID_RECENT_CLEAR: u16 = 1019;
pub const ID_REOPEN_BASE: u16 = 1100;
/// "Syntax" submenu: plain text, then the languages by name.
pub const ID_LANG_BASE: u16 = 1200;
const MAX_LANGS: u16 = 99;
/// "Theme" submenu: the light themes, then the dark ones.
pub const ID_THEME_BASE: u16 = 1300;
const MAX_THEMES: u16 = 99;

/// Languages in the order of the Syntax submenu (by name, case ignored).
pub fn language_names() -> Vec<String> {
    let mut names: Vec<String> = crate::file::language_registry()
        .all_definitions()
        .into_iter()
        .map(|d| d.name)
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    names.dedup();
    names.truncate(MAX_LANGS as usize);
    names
}

/// The language chosen by a Syntax submenu ID: `Some(None)` is plain text.
pub fn language_at(id: u16) -> Option<Option<String>> {
    if id == ID_LANG_BASE {
        return Some(None);
    }
    let i = id.checked_sub(ID_LANG_BASE + 1)? as usize;
    if i >= MAX_LANGS as usize {
        return None;
    }
    language_names().get(i).cloned().map(Some)
}

/// Themes in the order of the Theme submenu (light ones first).
pub fn theme_list() -> Vec<(String, bool)> {
    let themes = crate::settings::themes();
    let mut v: Vec<(String, bool)> = themes
        .iter()
        .filter(|t| !t.is_dark)
        .map(|t| (t.name.clone(), false))
        .collect();
    v.extend(
        themes
            .iter()
            .filter(|t| t.is_dark)
            .map(|t| (t.name.clone(), true)),
    );
    v.truncate(MAX_THEMES as usize);
    v
}

/// The theme chosen by a Theme submenu ID: its name and whether it is dark.
pub fn theme_at(id: u16) -> Option<(String, bool)> {
    let i = id.checked_sub(ID_THEME_BASE)? as usize;
    if i >= MAX_THEMES as usize {
        return None;
    }
    theme_list().get(i).cloned()
}

pub fn recent_index(id: u16) -> Option<usize> {
    if id >= ID_RECENT_BASE && (id - ID_RECENT_BASE) < MAX_RECENT_FILES as u16 {
        Some((id - ID_RECENT_BASE) as usize)
    } else {
        None
    }
}

pub fn reopen_encoding(id: u16) -> Option<TextEncoding> {
    if id >= ID_REOPEN_BASE {
        ALL_ENCODINGS.get((id - ID_REOPEN_BASE) as usize).copied()
    } else {
        None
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

pub const MENUS: [&str; 5] = ["ファイル(&F)", "編集(&E)", "検索(&S)", "表示(&V)", "ヘルプ(&H)"];
/// Index of the Search and View menus in `MENUS`.
const SEARCH_MENU: usize = 2;
const VIEW_MENU: usize = 3;

/// Commands shown in a submenu of their menu (the submenu goes where its first command is).
pub const SUBMENUS: &[(&str, &[Command])] = &[
    (
        "Markdown",
        &[
            Command::MdEdit,
            Command::MdSplit,
            Command::MdPreview,
            Command::MdSource,
            Command::MdRefresh,
            Command::MdFollow,
            Command::MdDefault,
            Command::MdContents,
            Command::MdPrior,
            Command::MdNext,
            Command::MdHeading1,
            Command::MdHeading2,
            Command::MdHeading3,
            Command::MdHeading4,
            Command::MdHeading5,
            Command::MdHeading6,
            Command::MdBold,
            Command::MdItalic,
            Command::MdStrike,
            Command::MdLink,
            Command::MdCode,
            Command::MdFence,
            Command::MdQuote,
            Command::MdBullet,
            Command::MdNumber,
            Command::MdTask,
            Command::MdTable,
            Command::MdAlign,
        ],
    ),
    ("ブックマーク", &[Command::ToggleBookmark, Command::NextBookmark, Command::PreviousBookmark, Command::ClearBookmarks]),
    ("選択文字列にマーカー", &[Command::MarkRed, Command::MarkBlue, Command::MarkGreen, Command::MarkYellow, Command::MarkPurple, Command::ClearMarkers]),
    ("行フィルター・抽出", &[Command::Filter, Command::FilterNumbered, Command::Exclude, Command::Extract, Command::Count]),
    ("データ加工", &[Command::CsvToTsv, Command::TsvToCsv, Command::CsvColumn, Command::PrettyJson, Command::MinifyJson]),
    ("選択(&S)", &[Command::SelectLine, Command::SelectWord, Command::AddNextMatch, Command::AllMatches, Command::SelectInBrackets]),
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
            Command::JoinLines,
            Command::SortLines,
            Command::SortLinesDescending,
            Command::ReverseLines,
            Command::RemoveDuplicateLines,
            Command::TrimTrailingWhitespace,
        ],
    ),
    (
        "変換(&V)",
        &[Command::Uppercase, Command::Lowercase, Command::Capitalize, Command::ToHalfWidth, Command::ToFullWidth, Command::TabsToSpaces, Command::SpacesToTabs],
    ),
];

/// Commands with a separator before them (in their menu or submenu).
pub const SEPARATED: &[Command] = &[
    Command::MdSource,
    Command::MdHeading1,
    Command::MdBold,
    Command::MdQuote,
    Command::MdTable,
    Command::Cut,
    Command::SelectLine,
    Command::DuplicateLine,
    Command::SortLines,
    Command::ToHalfWidth,
    Command::TabsToSpaces,
    Command::Grep,
    Command::GoToLine,
    Command::FontBigger,
];

/// Menu bar order.
pub const TABLE: &[Entry] = &[
    Entry {
        menu: 0,
        cmd: Command::NewWindow,
        title: "新規(&N)",
        keys: &[Key { mods: C, vk: b'N' as u16, label: "Ctrl+N" }],
    },
    Entry {
        menu: 0,
        cmd: Command::Open,
        title: "開く(&O)...",
        keys: &[Key { mods: C, vk: b'O' as u16, label: "Ctrl+O" }],
    },
    Entry {
        menu: 0,
        cmd: Command::Save,
        title: "保存(&S)",
        keys: &[Key { mods: C, vk: b'S' as u16, label: "Ctrl+S" }],
    },
    Entry {
        menu: 0,
        cmd: Command::SaveAs,
        title: "名前を付けて保存(&A)...",
        keys: &[Key { mods: C | S, vk: b'S' as u16, label: "Ctrl+Shift+S" }],
    },
    Entry { menu: 0, cmd: Command::Revert, title: "最後に保存した状態に戻す(&V)", keys: &[Key { mods: C, vk: b'R' as u16, label: "Ctrl+R" }] },
    Entry { menu: 0, cmd: Command::Duplicate, title: "複製(&D)", keys: &[] },
    Entry { menu: 0, cmd: Command::RevealInExplorer, title: "エクスプローラーで表示(&L)", keys: &[] },
    Entry {
        menu: 0,
        cmd: Command::Settings,
        title: "設定(&P)...",
        keys: &[Key { mods: C, vk: VK_OEM_COMMA.0, label: "Ctrl+," }],
    },
    Entry {
        menu: 0,
        cmd: Command::Close,
        title: "閉じる(&C)",
        keys: &[Key { mods: C, vk: b'W' as u16, label: "Ctrl+W" }],
    },
    Entry { menu: 0, cmd: Command::Exit, title: "終了(&X)", keys: &[] },
    Entry {
        menu: 1,
        cmd: Command::Undo,
        title: "元に戻す(&U)",
        keys: &[Key { mods: C, vk: b'Z' as u16, label: "Ctrl+Z" }],
    },
    Entry {
        menu: 1,
        cmd: Command::Redo,
        title: "やり直し(&R)",
        keys: &[
            Key { mods: C, vk: b'Y' as u16, label: "Ctrl+Y" },
            Key { mods: C | S, vk: b'Z' as u16, label: "Ctrl+Shift+Z" },
        ],
    },
    Entry {
        menu: 1,
        cmd: Command::Cut,
        title: "切り取り(&T)",
        keys: &[Key { mods: C, vk: b'X' as u16, label: "Ctrl+X" }],
    },
    Entry {
        menu: 1,
        cmd: Command::Copy,
        title: "コピー(&C)",
        keys: &[Key { mods: C, vk: b'C' as u16, label: "Ctrl+C" }],
    },
    Entry {
        menu: 1,
        cmd: Command::Paste,
        title: "貼り付け(&P)",
        keys: &[Key { mods: C, vk: b'V' as u16, label: "Ctrl+V" }],
    },
    Entry {
        menu: 1,
        cmd: Command::SelectAll,
        title: "すべて選択(&A)",
        keys: &[Key { mods: C, vk: b'A' as u16, label: "Ctrl+A" }],
    },
    Entry {
        menu: SEARCH_MENU,
        cmd: Command::Find,
        title: "検索(&F)...",
        keys: &[Key { mods: C, vk: b'F' as u16, label: "Ctrl+F" }],
    },
    Entry {
        menu: SEARCH_MENU,
        cmd: Command::Replace,
        title: "置換(&R)...",
        keys: &[Key { mods: C, vk: b'H' as u16, label: "Ctrl+H" }],
    },
    Entry {
        menu: SEARCH_MENU,
        cmd: Command::FindNext,
        title: "次を検索(&N)",
        keys: &[Key { mods: 0, vk: VK_F3.0, label: "F3" }],
    },
    Entry {
        menu: SEARCH_MENU,
        cmd: Command::FindPrevious,
        title: "前を検索(&P)",
        keys: &[Key { mods: S, vk: VK_F3.0, label: "Shift+F3" }],
    },
    Entry {
        menu: SEARCH_MENU,
        cmd: Command::UseSelectionForFind,
        title: "選択文字列を検索に使う(&E)",
        keys: &[Key { mods: C, vk: b'E' as u16, label: "Ctrl+E" }],
    },
    Entry {
        menu: SEARCH_MENU,
        cmd: Command::ReplaceAll,
        title: "すべて置換(&A)",
        keys: &[],
    },
    Entry {
        menu: SEARCH_MENU,
        cmd: Command::Grep,
        title: "Grep(&G)...",
        keys: &[Key { mods: C | S, vk: b'F' as u16, label: "Ctrl+Shift+F" }],
    },
    Entry {
        menu: SEARCH_MENU,
        cmd: Command::GoToLine,
        title: "指定行へ移動(&L)...",
        keys: &[Key { mods: C, vk: b'G' as u16, label: "Ctrl+G" }],
    },
    Entry { menu: SEARCH_MENU, cmd: Command::GoToBracket, title: "対応する括弧へ移動", keys: &[Key { mods: C, vk: b'M' as u16, label: "Ctrl+M" }] },
    Entry {
        menu: 3,
        cmd: Command::ToggleWrap,
        title: "折り返し(&W)",
        keys: &[Key { mods: A, vk: b'Z' as u16, label: "Alt+Z" }],
    },
    Entry { menu: VIEW_MENU, cmd: Command::ToggleLineNumbers, title: "行番号(&L)", keys: &[] },
    Entry { menu: VIEW_MENU, cmd: Command::ToggleRuler, title: "ルーラー(&R)", keys: &[] },
    Entry { menu: VIEW_MENU, cmd: Command::ToggleInvisibles, title: "不可視文字(&I)", keys: &[] },
    Entry { menu: VIEW_MENU, cmd: Command::ToggleStatusBar, title: "ステータスバー(&S)", keys: &[] },
    Entry { menu: VIEW_MENU, cmd: Command::ToggleMinimap, title: "ミニマップ(&M)", keys: &[] },
    Entry { menu: 1, cmd: Command::Delete, title: "削除(&L)", keys: &[] },
    Entry { menu: 1, cmd: Command::SelectLine, title: "行を選択", keys: &[Key { mods: C, vk: b'L' as u16, label: "Ctrl+L" }] },
    Entry { menu: 1, cmd: Command::SelectWord, title: "単語を選択", keys: &[] },
    Entry { menu: 1, cmd: Command::AddNextMatch, title: "次の一致を選択に追加", keys: &[Key { mods: C, vk: b'D' as u16, label: "Ctrl+D" }] },
    Entry { menu: 1, cmd: Command::AllMatches, title: "すべての一致を選択", keys: &[Key { mods: C | S, vk: b'L' as u16, label: "Ctrl+Shift+L" }] },
    Entry { menu: 1, cmd: Command::SelectInBrackets, title: "括弧の中を選択", keys: &[Key { mods: C | S, vk: b'M' as u16, label: "Ctrl+Shift+M" }] },
    Entry { menu: 1, cmd: Command::Indent, title: "インデント", keys: &[Key { mods: C, vk: VK_OEM_6.0, label: "Ctrl+]" }] },
    Entry { menu: 1, cmd: Command::Outdent, title: "インデント解除", keys: &[Key { mods: C, vk: VK_OEM_4.0, label: "Ctrl+[" }] },
    Entry { menu: 1, cmd: Command::ToggleComment, title: "コメントの切り替え", keys: &[Key { mods: C, vk: VK_OEM_2.0, label: "Ctrl+/" }] },
    Entry { menu: 1, cmd: Command::DuplicateLine, title: "行を複製", keys: &[Key { mods: C | S, vk: b'D' as u16, label: "Ctrl+Shift+D" }] },
    Entry { menu: 1, cmd: Command::DeleteLine, title: "行を削除", keys: &[Key { mods: C | S, vk: b'K' as u16, label: "Ctrl+Shift+K" }] },
    Entry { menu: 1, cmd: Command::MoveLineUp, title: "行を上へ移動", keys: &[Key { mods: A, vk: VK_UP.0, label: "Alt+↑" }] },
    Entry { menu: 1, cmd: Command::MoveLineDown, title: "行を下へ移動", keys: &[Key { mods: A, vk: VK_DOWN.0, label: "Alt+↓" }] },
    Entry { menu: 1, cmd: Command::JoinLines, title: "行を結合", keys: &[Key { mods: C | S, vk: b'J' as u16, label: "Ctrl+Shift+J" }] },
    Entry { menu: 1, cmd: Command::SortLines, title: "行をソート", keys: &[] },
    Entry { menu: 1, cmd: Command::SortLinesDescending, title: "行をソート（降順）", keys: &[] },
    Entry { menu: 1, cmd: Command::ReverseLines, title: "行の順序を反転", keys: &[] },
    Entry { menu: 1, cmd: Command::RemoveDuplicateLines, title: "重複行を削除", keys: &[] },
    Entry { menu: 1, cmd: Command::TrimTrailingWhitespace, title: "行末の空白を削除", keys: &[] },
    Entry { menu: 1, cmd: Command::Uppercase, title: "大文字に", keys: &[Key { mods: C | S, vk: b'U' as u16, label: "Ctrl+Shift+U" }] },
    Entry { menu: 1, cmd: Command::Lowercase, title: "小文字に", keys: &[Key { mods: C, vk: b'U' as u16, label: "Ctrl+U" }] },
    Entry { menu: 1, cmd: Command::Capitalize, title: "先頭を大文字に", keys: &[] },
    Entry { menu: 1, cmd: Command::ToHalfWidth, title: "全角 → 半角", keys: &[] },
    Entry { menu: 1, cmd: Command::ToFullWidth, title: "半角 → 全角", keys: &[] },
    Entry { menu: 1, cmd: Command::TabsToSpaces, title: "インデントのタブ → 空白", keys: &[] },
    Entry { menu: 1, cmd: Command::SpacesToTabs, title: "インデントの空白 → タブ", keys: &[] },
    Entry {
        menu: 3,
        cmd: Command::FontBigger,
        title: "文字を大きく",
        keys: &[
            Key { mods: C, vk: VK_OEM_PLUS.0, label: "Ctrl++" },
            Key { mods: C | S, vk: VK_OEM_PLUS.0, label: "" },
            Key { mods: C, vk: VK_ADD.0, label: "" },
        ],
    },
    Entry {
        menu: 3,
        cmd: Command::FontSmaller,
        title: "文字を小さく",
        keys: &[
            Key { mods: C, vk: VK_OEM_MINUS.0, label: "Ctrl+-" },
            Key { mods: C, vk: VK_SUBTRACT.0, label: "" },
        ],
    },
    Entry {
        menu: 3,
        cmd: Command::FontReset,
        title: "標準の文字サイズ",
        keys: &[Key { mods: C, vk: b'0' as u16, label: "Ctrl+0" }],
    },
    Entry { menu: 0, cmd: Command::ReopenClosed, title: "閉じたファイルを開き直す", keys: &[Key { mods: C | S, vk: b'T' as u16, label: "Ctrl+Shift+T" }] },
    Entry { menu: 0, cmd: Command::CopyPath, title: "ファイルのパスをコピー", keys: &[] },
    Entry { menu: 0, cmd: Command::SaveSession, title: "セッションを保存…", keys: &[] },
    Entry { menu: 0, cmd: Command::RestoreSession, title: "セッションを復元", keys: &[] },
    Entry { menu: 0, cmd: Command::DiffSaved, title: "保存済みの内容と比較", keys: &[] },
    Entry { menu: 0, cmd: Command::DiffFile, title: "別のファイルと比較…", keys: &[] },
    Entry { menu: 3, cmd: Command::ReadOnly, title: "読み取り専用", keys: &[] },
    Entry { menu: 3, cmd: Command::Follow, title: "ログの末尾に追従", keys: &[] },
    Entry { menu: 3, cmd: Command::PauseFollow, title: "追従を一時停止", keys: &[] },
    Entry { menu: 3, cmd: Command::Split, title: "左右に分割（右側は参照用）", keys: &[] },
    Entry { menu: 3, cmd: Command::MdEdit, title: "編集", keys: &[Key { mods: C | A, vk: b'1' as u16, label: "Ctrl+Alt+1" }] },
    Entry { menu: 3, cmd: Command::MdSplit, title: "分割", keys: &[Key { mods: C | A, vk: b'2' as u16, label: "Ctrl+Alt+2" }] },
    Entry { menu: 3, cmd: Command::MdPreview, title: "プレビュー", keys: &[Key { mods: C | A, vk: b'3' as u16, label: "Ctrl+Alt+3" }] },
    Entry { menu: 3, cmd: Command::MdSource, title: "原文へ", keys: &[] },
    Entry { menu: 3, cmd: Command::MdRefresh, title: "プレビューを更新", keys: &[] },
    Entry { menu: 3, cmd: Command::MdFollow, title: "編集位置に追従", keys: &[] },
    Entry { menu: 3, cmd: Command::MdDefault, title: "Markdown をプレビューで開く", keys: &[] },
    Entry { menu: 3, cmd: Command::MdContents, title: "目次", keys: &[] },
    Entry { menu: 3, cmd: Command::MdPrior, title: "前のページ", keys: &[] },
    Entry { menu: 3, cmd: Command::MdNext, title: "次のページ", keys: &[] },
    Entry { menu: 3, cmd: Command::MdHeading1, title: "見出し 1", keys: &[Key { mods: C, vk: b'1' as u16, label: "Ctrl+1" }] },
    Entry { menu: 3, cmd: Command::MdHeading2, title: "見出し 2", keys: &[Key { mods: C, vk: b'2' as u16, label: "Ctrl+2" }] },
    Entry { menu: 3, cmd: Command::MdHeading3, title: "見出し 3", keys: &[Key { mods: C, vk: b'3' as u16, label: "Ctrl+3" }] },
    Entry { menu: 3, cmd: Command::MdHeading4, title: "見出し 4", keys: &[Key { mods: C, vk: b'4' as u16, label: "Ctrl+4" }] },
    Entry { menu: 3, cmd: Command::MdHeading5, title: "見出し 5", keys: &[Key { mods: C, vk: b'5' as u16, label: "Ctrl+5" }] },
    Entry { menu: 3, cmd: Command::MdHeading6, title: "見出し 6", keys: &[Key { mods: C, vk: b'6' as u16, label: "Ctrl+6" }] },
    Entry { menu: 3, cmd: Command::MdBold, title: "太字", keys: &[Key { mods: C, vk: b'B' as u16, label: "Ctrl+B" }] },
    Entry { menu: 3, cmd: Command::MdItalic, title: "斜体", keys: &[Key { mods: C, vk: b'I' as u16, label: "Ctrl+I" }] },
    Entry { menu: 3, cmd: Command::MdStrike, title: "取り消し線", keys: &[] },
    Entry { menu: 3, cmd: Command::MdLink, title: "リンク", keys: &[Key { mods: C, vk: b'K' as u16, label: "Ctrl+K" }] },
    Entry { menu: 3, cmd: Command::MdCode, title: "インラインコード", keys: &[] },
    Entry { menu: 3, cmd: Command::MdFence, title: "コードブロック", keys: &[] },
    Entry { menu: 3, cmd: Command::MdQuote, title: "引用", keys: &[] },
    Entry { menu: 3, cmd: Command::MdBullet, title: "箇条書き", keys: &[] },
    Entry { menu: 3, cmd: Command::MdNumber, title: "番号付きリスト", keys: &[] },
    Entry { menu: 3, cmd: Command::MdTask, title: "タスクリスト", keys: &[] },
    Entry { menu: 3, cmd: Command::MdTable, title: "表を挿入", keys: &[] },
    Entry { menu: 3, cmd: Command::MdAlign, title: "表の列幅を整える", keys: &[] },
    Entry { menu: 2, cmd: Command::ToggleBookmark, title: "ブックマークを切り替え", keys: &[Key { mods: C, vk: VK_F2.0, label: "Ctrl+F2" }] },
    Entry { menu: 2, cmd: Command::NextBookmark, title: "次のブックマーク", keys: &[Key { mods: 0, vk: VK_F2.0, label: "F2" }] },
    Entry { menu: 2, cmd: Command::PreviousBookmark, title: "前のブックマーク", keys: &[Key { mods: S, vk: VK_F2.0, label: "Shift+F2" }] },
    Entry { menu: 2, cmd: Command::ClearBookmarks, title: "すべて解除", keys: &[] },
    Entry { menu: 2, cmd: Command::MarkRed, title: "赤", keys: &[] },
    Entry { menu: 2, cmd: Command::MarkBlue, title: "青", keys: &[] },
    Entry { menu: 2, cmd: Command::MarkGreen, title: "緑", keys: &[] },
    Entry { menu: 2, cmd: Command::MarkYellow, title: "黄", keys: &[] },
    Entry { menu: 2, cmd: Command::MarkPurple, title: "紫", keys: &[] },
    Entry { menu: 2, cmd: Command::ClearMarkers, title: "すべて解除", keys: &[] },
    Entry { menu: 2, cmd: Command::Filter, title: "検索に一致する行を表示", keys: &[] },
    Entry { menu: 2, cmd: Command::FilterNumbered, title: "一致行を元の行番号付きで表示", keys: &[] },
    Entry { menu: 2, cmd: Command::Exclude, title: "検索に一致しない行を表示", keys: &[] },
    Entry { menu: 2, cmd: Command::Extract, title: "一致文字列を抽出", keys: &[] },
    Entry { menu: 2, cmd: Command::Count, title: "一致文字列を集計", keys: &[] },
    Entry { menu: 1, cmd: Command::CsvToTsv, title: "CSV → TSV", keys: &[] },
    Entry { menu: 1, cmd: Command::TsvToCsv, title: "TSV → CSV", keys: &[] },
    Entry { menu: 1, cmd: Command::CsvColumn, title: "CSV の列を抽出…", keys: &[] },
    Entry { menu: 1, cmd: Command::PrettyJson, title: "JSON を整形", keys: &[] },
    Entry { menu: 1, cmd: Command::MinifyJson, title: "JSON を圧縮", keys: &[] },
    Entry { menu: 4, cmd: Command::CheckUpdate, title: "アップデートを確認…", keys: &[] },
    Entry { menu: 4, cmd: Command::AutoUpdate, title: "起動時にアップデートを自動確認", keys: &[] },
];

/// Menu handles kept by a frame so dynamic submenus and enabled states can be refreshed on open.
#[derive(Clone, Copy)]
pub struct MenuHandles {
    pub bar: HMENU,
    pub file_menu: HMENU,
    pub recent_menu: HMENU,
    pub reopen_menu: HMENU,
    pub search_menu: HMENU,
    pub history_menu: HMENU,
    pub help_menu: HMENU,
    pub view_menu: HMENU,
    pub lang_menu: HMENU,
    pub theme_menu: HMENU,
}

fn entry_for(cmd: Command) -> &'static Entry {
    TABLE.iter().find(|e| e.cmd == cmd).expect("command in TABLE")
}

unsafe fn append_cmd(menu: HMENU, cmd: Command) -> Result<()> {
    append_item(menu, entry_for(cmd))
}

unsafe fn append_sep(menu: HMENU) -> Result<()> {
    unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()) }
}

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

pub fn build_menu() -> Result<MenuHandles> {
    unsafe {
        let bar = CreateMenu()?;

        // File menu with Recent Files and Reopen with Encoding submenus.
        let file_menu = CreatePopupMenu()?;
        let recent_menu = CreatePopupMenu()?;
        let reopen_menu = CreatePopupMenu()?;
        for (i, enc) in ALL_ENCODINGS.iter().enumerate() {
            let w = wide(enc.display_name());
            AppendMenuW(reopen_menu, MF_STRING, (ID_REOPEN_BASE as usize) + i, PCWSTR(w.as_ptr()))?;
        }

        append_cmd(file_menu, Command::NewWindow)?;
        append_cmd(file_menu, Command::Open)?;
        append_cmd(file_menu, Command::ReopenClosed)?;
        let recent_title = wide("最近使った項目(&R)");
        AppendMenuW(file_menu, MF_POPUP, recent_menu.0 as usize, PCWSTR(recent_title.as_ptr()))?;
        append_sep(file_menu)?;
        append_cmd(file_menu, Command::Save)?;
        append_cmd(file_menu, Command::SaveAs)?;
        append_cmd(file_menu, Command::Revert)?;
        append_cmd(file_menu, Command::Duplicate)?;
        let reopen_title = wide("文字コードを指定して開き直す(&E)");
        AppendMenuW(file_menu, MF_POPUP, reopen_menu.0 as usize, PCWSTR(reopen_title.as_ptr()))?;
        append_sep(file_menu)?;
        append_cmd(file_menu, Command::RevealInExplorer)?;
        append_cmd(file_menu, Command::CopyPath)?;
        append_sep(file_menu)?;
        append_cmd(file_menu, Command::DiffSaved)?;
        append_cmd(file_menu, Command::DiffFile)?;
        append_sep(file_menu)?;
        append_cmd(file_menu, Command::SaveSession)?;
        append_cmd(file_menu, Command::RestoreSession)?;
        append_sep(file_menu)?;
        append_cmd(file_menu, Command::Settings)?;
        append_sep(file_menu)?;
        append_cmd(file_menu, Command::Close)?;
        append_cmd(file_menu, Command::Exit)?;

        let file_label = wide(MENUS[0]);
        AppendMenuW(bar, MF_POPUP, file_menu.0 as usize, PCWSTR(file_label.as_ptr()))?;

        // Edit, Search and View menus from TABLE, with their submenus.
        let mut search_menu = HMENU::default();
        let history_menu = CreatePopupMenu()?;
        let mut view_menu = HMENU::default();
        let mut help_menu = HMENU::default();
        let lang_menu = CreatePopupMenu()?;
        let theme_menu = CreatePopupMenu()?;
        for (i, name) in MENUS.iter().enumerate().skip(1) {
            let popup = CreatePopupMenu()?;
            let mut done = vec![false; SUBMENUS.len()];
            for e in TABLE.iter().filter(|e| e.menu == i) {
                if e.cmd == Command::FindNext {
                    let label = wide("検索・置換履歴");
                    AppendMenuW(popup, MF_POPUP, history_menu.0 as usize, PCWSTR(label.as_ptr()))?;
                }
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
            if i == 4 {
                help_menu = popup;
            }
            if i == SEARCH_MENU {
                search_menu = popup;
            }
            if i == VIEW_MENU {
                // Syntax and Theme: filled when the menu opens (`update_view_menu`).
                view_menu = popup;
                AppendMenuW(popup, MF_SEPARATOR, 0, None)?;
                let w = wide("シンタックス(&Y)");
                AppendMenuW(popup, MF_POPUP, lang_menu.0 as usize, PCWSTR(w.as_ptr()))?;
                let w = wide("テーマ(&T)");
                AppendMenuW(popup, MF_POPUP, theme_menu.0 as usize, PCWSTR(w.as_ptr()))?;
            }
            let w = wide(name);
            AppendMenuW(bar, MF_POPUP, popup.0 as usize, PCWSTR(w.as_ptr()))?;
        }

        Ok(MenuHandles {
            bar,
            file_menu,
            recent_menu,
            reopen_menu,
            search_menu,
            history_menu,
            help_menu,
            view_menu,
            lang_menu,
            theme_menu,
        })
    }
}

/// Refreshes File menu item states and rebuilds the Recent Files submenu.
pub fn update_file_menu(handles: &MenuHandles, has_path: bool, loading: bool, recent: &[String]) {
    let flag = |enabled: bool| MF_BYCOMMAND | if enabled { MF_ENABLED } else { MF_GRAYED };
    unsafe {
        let _ = EnableMenuItem(handles.file_menu, Command::Save as u32, flag(!loading));
        let _ = EnableMenuItem(handles.file_menu, Command::SaveAs as u32, flag(!loading));
        let _ = EnableMenuItem(handles.file_menu, Command::Revert as u32, flag(has_path));
        let _ = EnableMenuItem(handles.file_menu, Command::RevealInExplorer as u32, flag(has_path));
        let _ = EnableMenuItem(handles.file_menu, Command::CopyPath as u32, flag(has_path));
        let _ = EnableMenuItem(handles.file_menu, Command::DiffSaved as u32, flag(has_path && !loading));
        let _ = EnableMenuItem(handles.file_menu, Command::ReopenClosed as u32, flag(crate::workspace::can_reopen()));
        // Enable or gray out every item in the Reopen with Encoding submenu.
        for i in 0..ALL_ENCODINGS.len() {
            let _ = EnableMenuItem(
                handles.reopen_menu,
                (ID_REOPEN_BASE as u32) + i as u32,
                flag(has_path),
            );
        }
        // Rebuild the Recent Files submenu.
        while GetMenuItemCount(Some(handles.recent_menu)) > 0 {
            let _ = DeleteMenu(handles.recent_menu, 0, MF_BYPOSITION);
        }
        if recent.is_empty() {
            let empty = wide("(なし)");
            let _ = AppendMenuW(
                handles.recent_menu,
                MF_STRING | MF_GRAYED,
                0,
                PCWSTR(empty.as_ptr()),
            );
        } else {
            for (i, path) in recent.iter().take(MAX_RECENT_FILES).enumerate() {
                // Escape '&' so Win32 does not turn path characters into mnemonics.
                let escaped = path.replace('&', "&&");
                let label = format!("&{}  {escaped}", (i + 1) % 10);
                let w = wide(&label);
                let _ = AppendMenuW(
                    handles.recent_menu,
                    MF_STRING,
                    (ID_RECENT_BASE as usize) + i,
                    PCWSTR(w.as_ptr()),
                );
            }
        }
        let _ = AppendMenuW(handles.recent_menu, MF_SEPARATOR, 0, PCWSTR::null());
        let clear = wide("メニューを消去(&C)");
        let clear_flags = MF_STRING | if recent.is_empty() { MF_GRAYED } else { MF_ENABLED };
        let _ = AppendMenuW(
            handles.recent_menu,
            clear_flags,
            ID_RECENT_CLEAR as usize,
            PCWSTR(clear.as_ptr()),
        );
    }
}

/// Enables or grays out Find Next / Find Previous / Replace All depending on whether a search query is set.
pub fn update_search_menu(handles: &MenuHandles, has_query: bool) {
    let flag = MF_BYCOMMAND | if has_query { MF_ENABLED } else { MF_GRAYED };
    unsafe {
        let _ = EnableMenuItem(handles.search_menu, Command::FindNext as u32, flag);
        let _ = EnableMenuItem(handles.search_menu, Command::FindPrevious as u32, flag);
        let _ = EnableMenuItem(handles.search_menu, Command::ReplaceAll as u32, flag);
    }
}

/// Check marks of the View menu, and the Syntax and Theme submenus rebuilt with the current choice.
pub fn update_view_menu(handles: &MenuHandles, wrap: bool, language: Option<&str>) {
    let s = crate::settings::current();
    let check = |on: bool| MF_BYCOMMAND | if on { MF_CHECKED } else { MF_UNCHECKED };
    unsafe {
        let checks = [
            (Command::ToggleWrap, wrap),
            (Command::ToggleLineNumbers, s.show_line_numbers),
            (Command::ToggleRuler, s.show_ruler),
            (Command::ToggleInvisibles, s.invisibles.any_primary_enabled()),
            (Command::ToggleStatusBar, s.show_status_bar),
            (Command::ToggleMinimap, s.show_minimap),
        ];
        for (cmd, on) in checks {
            let _ = CheckMenuItem(handles.view_menu, cmd as u32, check(on).0);
        }

        let lm = handles.lang_menu;
        while GetMenuItemCount(Some(lm)) > 0 {
            let _ = DeleteMenu(lm, 0, MF_BYPOSITION);
        }
        let flag = |on: bool| MF_STRING | if on { MF_CHECKED } else { MF_UNCHECKED };
        let w = wide("プレーンテキスト");
        let _ = AppendMenuW(
            lm,
            flag(language.is_none()),
            ID_LANG_BASE as usize,
            PCWSTR(w.as_ptr()),
        );
        let _ = AppendMenuW(lm, MF_SEPARATOR, 0, None);
        for (i, name) in language_names().iter().enumerate() {
            let w = wide(&name.replace('&', "&&"));
            let id = ID_LANG_BASE as usize + 1 + i;
            let _ = AppendMenuW(
                lm,
                flag(language == Some(name.as_str())),
                id,
                PCWSTR(w.as_ptr()),
            );
        }

        let tm = handles.theme_menu;
        while GetMenuItemCount(Some(tm)) > 0 {
            let _ = DeleteMenu(tm, 0, MF_BYPOSITION);
        }
        let mut last_dark = None;
        for (i, (name, is_dark)) in theme_list().into_iter().enumerate() {
            if last_dark != Some(is_dark) {
                if last_dark.is_some() {
                    let _ = AppendMenuW(tm, MF_SEPARATOR, 0, None);
                }
                let w = wide(if is_dark { "ダーク" } else { "ライト" });
                let _ = AppendMenuW(tm, MF_STRING | MF_GRAYED, 0, PCWSTR(w.as_ptr()));
                last_dark = Some(is_dark);
            }
            // The chosen light theme and the chosen dark theme are both checked (as on the Mac).
            let chosen = if is_dark {
                &s.dark_theme
            } else {
                &s.light_theme
            };
            let w = wide(&format!("    {}", name.replace('&', "&&")));
            let _ = AppendMenuW(
                tm,
                flag(chosen.as_str() == name.as_str()),
                ID_THEME_BASE as usize + i,
                PCWSTR(w.as_ptr()),
            );
        }
    }
}

pub fn build_accelerators() -> Result<HACCEL> {
    let accels: Vec<ACCEL> = TABLE
        .iter()
        .flat_map(|e| {
            e.keys.iter().map(move |k| ACCEL {
                fVirt: ACCEL_VIRT_FLAGS(FVIRTKEY.0 | k.mods),
                key: k.vk,
                cmd: e.cmd as u16,
            })
        })
        .collect();
    unsafe { CreateAcceleratorTableW(&accels) }
}
