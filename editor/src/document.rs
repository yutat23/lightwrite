//! Document metadata, dirty/warning/large-file state, and status-bar formatting
//! (Swift `Document.swift`, `EditorWindowController.swift`, and `StatusBar.swift`).

use lightwrite_core::layout::LayoutParams;
use lightwrite_core::save::{unencodable_count as core_unencodable_count, SaveOptions};
use lightwrite_core::syntax::LanguageRegistry;
use lightwrite_core::{LineEnding, LoadedText, PieceTable, Selection, TextEncoding, TextModel};
use unicode_segmentation::UnicodeSegmentation;

use crate::rect::{line_and_cell_at_offset, RectSelection};
use crate::settings::AppSettings;

/// Selection size threshold (4 MiB) above which the status bar reports selected lines instead of
/// counting grapheme clusters (matching `StatusBar.swift`).
pub const STATUS_BAR_CHAR_COUNT_LIMIT: usize = 4 << 20;

/// All supported text encodings in UI display order (matching Swift `TextEncoding.allCases`).
pub const ALL_ENCODINGS: [TextEncoding; 7] = [
    TextEncoding::Utf8,
    TextEncoding::Utf16Le,
    TextEncoding::Utf16Be,
    TextEncoding::ShiftJis,
    TextEncoding::EucJp,
    TextEncoding::Iso2022Jp,
    TextEncoding::Windows1252,
];

/// All supported line endings in UI display order (matching Swift `LineEnding.allCases`).
pub const ALL_LINE_ENDINGS: [LineEnding; 3] = [LineEnding::Lf, LineEnding::Crlf, LineEnding::Cr];

/// Non-fatal warning shown in the status bar after opening a document, ordered by priority
/// (matching `EditorWindowController.documentDidLoad`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadWarning {
    InvalidSequences {
        encoding: TextEncoding,
        count: usize,
    },
    MixedLineEndings {
        line_ending: LineEnding,
    },
    LargeFile,
}

impl LoadWarning {
    /// Localized Japanese status-bar flash message matching the Mac app.
    pub fn message(&self) -> String {
        match *self {
            LoadWarning::InvalidSequences { encoding, count } => format!(
                "⚠︎ {} として解釈できないバイトが {} 箇所あります",
                encoding.display_name(),
                count
            ),
            LoadWarning::MixedLineEndings { line_ending } => format!(
                "改行コードが混在しています。保存時に {} に統一されます",
                line_ending.display_name()
            ),
            LoadWarning::LargeFile => {
                "大きなファイルのため、シンタックスハイライトと折り返しを無効にしました"
                    .to_string()
            }
        }
    }
}

/// OS-independent document state paired with a [`TextModel`] (Swift `Document`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentState {
    pub encoding: TextEncoding,
    pub has_bom: bool,
    pub line_ending: LineEnding,
    pub mixed_line_endings: bool,
    pub invalid_sequences: usize,
    pub file_size: usize,
    pub language_name: Option<String>,
    saved_state_id: u64,
    metadata_dirty: bool,
    disk_encoding: Option<TextEncoding>,
    disk_has_bom: bool,
}

impl Default for DocumentState {
    fn default() -> Self {
        Self::new(&AppSettings::default())
    }
}

impl DocumentState {
    /// Creates clean state for a new untitled document using `settings` defaults.
    pub fn new(settings: &AppSettings) -> Self {
        Self {
            encoding: settings.default_encoding,
            has_bom: false,
            line_ending: settings.default_line_ending,
            mixed_line_endings: false,
            invalid_sequences: 0,
            file_size: 0,
            language_name: None,
            saved_state_id: 0,
            metadata_dirty: false,
            disk_encoding: None,
            disk_has_bom: false,
        }
    }

    /// The `TextModel::state_id` as of the last load or save.
    #[inline]
    pub fn saved_state_id(&self) -> u64 {
        self.saved_state_id
    }

    /// Last encoding confirmed on disk (from load or save), independent of unsaved format choices.
    #[inline]
    pub fn disk_encoding(&self) -> Option<TextEncoding> {
        self.disk_encoding
    }

    /// Whether the last on-disk version had a BOM.
    #[inline]
    pub fn disk_has_bom(&self) -> bool {
        self.disk_has_bom
    }

    /// True if the document has unsaved text edits or unsaved encoding/EOL/BOM changes.
    #[inline]
    pub fn is_dirty(&self, model: &TextModel) -> bool {
        model.state_id() != self.saved_state_id || self.metadata_dirty
    }

    /// True if the file exceeds `threshold_mb` MiB, disabling heavy features (syntax highlighting
    /// and line wrapping) on open.
    #[inline]
    pub fn is_large(&self, threshold_mb: usize) -> bool {
        self.file_size > threshold_mb.saturating_mul(1 << 20)
    }

    /// True if syntax highlighting should be enabled for this document.
    #[inline]
    pub fn should_enable_highlighting(&self, threshold_mb: usize) -> bool {
        !self.is_large(threshold_mb) && self.language_name.is_some()
    }

    /// Initial wrap state after opening a document: always `false` for large files, otherwise the
    /// setting (or per-language override) in `settings`.
    #[inline]
    pub fn initial_wrap_enabled(&self, settings: &AppSettings) -> bool {
        if self.is_large(settings.large_file_threshold_mb) {
            false
        } else {
            settings.wrap_lines_for(self.language_name.as_deref())
        }
    }

    /// Highest-priority warning to display after loading this document, if any.
    pub fn load_warning(&self, threshold_mb: usize) -> Option<LoadWarning> {
        if self.invalid_sequences > 0 {
            Some(LoadWarning::InvalidSequences {
                encoding: self.encoding,
                count: self.invalid_sequences,
            })
        } else if self.mixed_line_endings {
            Some(LoadWarning::MixedLineEndings {
                line_ending: self.line_ending,
            })
        } else if self.is_large(threshold_mb) {
            Some(LoadWarning::LargeFile)
        } else {
            None
        }
    }

    /// Formatted warning message to flash in the status bar after loading, if any.
    pub fn load_warning_message(&self, threshold_mb: usize) -> Option<String> {
        self.load_warning(threshold_mb).map(|w| w.message())
    }

    /// Updates metadata from a newly loaded file and marks the document clean at `state_id`.
    pub fn apply_loaded(
        &mut self,
        loaded: &LoadedText,
        file_size: usize,
        language_name: Option<String>,
        state_id: u64,
    ) {
        self.apply_loaded_metadata(
            loaded.encoding,
            loaded.has_bom,
            loaded.line_ending,
            loaded.mixed_line_endings,
            loaded.invalid_sequences,
            file_size,
            language_name,
            state_id,
        );
    }

    /// Updates metadata from already-unpacked loaded file fields (e.g. from a background thread)
    /// and marks the document clean at `state_id`.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_loaded_metadata(
        &mut self,
        encoding: TextEncoding,
        has_bom: bool,
        line_ending: LineEnding,
        mixed_line_endings: bool,
        invalid_sequences: usize,
        file_size: usize,
        language_name: Option<String>,
        state_id: u64,
    ) {
        self.encoding = encoding;
        self.has_bom = has_bom;
        self.line_ending = line_ending;
        self.mixed_line_endings = mixed_line_endings;
        self.invalid_sequences = invalid_sequences;
        self.file_size = file_size;
        self.language_name = language_name;
        self.saved_state_id = state_id;
        self.metadata_dirty = false;
        self.disk_encoding = Some(encoding);
        self.disk_has_bom = has_bom && encoding.supports_bom();
    }

    /// Creates an untitled duplicate preserving encoding, BOM, line ending and language.
    /// When `has_content` is true, the duplicate stays dirty until its first successful save.
    pub fn duplicated(&self, state_id: u64, has_content: bool) -> Self {
        Self {
            encoding: self.encoding,
            has_bom: self.has_bom && self.encoding.supports_bom(),
            line_ending: self.line_ending,
            mixed_line_endings: false,
            invalid_sequences: 0,
            file_size: 0,
            language_name: self.language_name.clone(),
            saved_state_id: state_id,
            metadata_dirty: has_content,
            disk_encoding: None,
            disk_has_bom: false,
        }
    }

    /// Updates encoding/BOM/EOL after a successful Save / Save As and marks the document clean.
    pub fn apply_saved(
        &mut self,
        encoding: TextEncoding,
        has_bom: bool,
        line_ending: LineEnding,
        state_id: u64,
    ) {
        self.encoding = encoding;
        self.has_bom = has_bom && encoding.supports_bom();
        self.line_ending = line_ending;
        self.disk_encoding = Some(encoding);
        self.disk_has_bom = self.has_bom;
        self.mark_saved(state_id);
    }

    /// Detects the syntax language name from `filename` and up to the first 256 bytes of line 0
    /// (matching `Document.load`).
    pub fn detect_language(
        table: &PieceTable,
        filename: &str,
        registry: &LanguageRegistry,
    ) -> Option<String> {
        let first_end = table.len().min(table.line_end(0)).min(256);
        let first_line = table.string_in(0..first_end);
        registry
            .detect(filename, &first_line)
            .map(|lang| lang.name().to_string())
    }

    /// Records a successful save at `state_id`, clearing dirty state and mixed-EOL flag.
    pub fn mark_saved(&mut self, state_id: u64) {
        self.saved_state_id = state_id;
        self.mixed_line_endings = false;
        self.metadata_dirty = false;
    }

    /// Builds [`SaveOptions`] for writing the document with its current encoding/BOM/EOL.
    pub fn save_options(&self) -> SaveOptions {
        SaveOptions::new(
            self.encoding,
            self.has_bom && self.encoding.supports_bom(),
            self.line_ending,
        )
    }

    /// Counts characters in `table` that cannot be represented in `encoding`.
    pub fn unencodable_count(table: &PieceTable, encoding: TextEncoding) -> usize {
        core_unencodable_count(table, encoding)
    }

    /// Changes the save encoding (clearing BOM if unsupported). Returns `true` if changed.
    pub fn set_encoding(&mut self, encoding: TextEncoding) -> bool {
        if encoding == self.encoding {
            return false;
        }
        self.encoding = encoding;
        if !encoding.supports_bom() {
            self.has_bom = false;
        }
        self.metadata_dirty = true;
        true
    }

    /// Changes the save line ending (and clears `mixed_line_endings`). Returns `true` if changed.
    pub fn set_line_ending(&mut self, line_ending: LineEnding) -> bool {
        if line_ending == self.line_ending && !self.mixed_line_endings {
            return false;
        }
        self.line_ending = line_ending;
        self.mixed_line_endings = false;
        self.metadata_dirty = true;
        true
    }

    /// Enables or disables BOM (ignored if `self.encoding` does not support BOM).
    /// Returns `true` if changed.
    pub fn set_bom(&mut self, on: bool) -> bool {
        if on == self.has_bom || !self.encoding.supports_bom() {
            return false;
        }
        self.has_bom = on;
        self.metadata_dirty = true;
        true
    }
}

/// Formatted fields displayed in the status bar (Swift `StatusBar.update`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusBarInfo {
    pub position: String,
    pub selection: String,
    pub language: String,
    pub indent: String,
    pub encoding: String,
    pub line_ending: String,
}

/// Formats status-bar strings, computing the primary caret's visual column via `params` and
/// `width`.
#[allow(clippy::too_many_arguments)]
pub fn format_status_bar<F>(
    table: &PieceTable,
    selections: &[Selection],
    rect: Option<RectSelection>,
    doc: &DocumentState,
    tab_width: usize,
    soft_tabs: bool,
    params: LayoutParams,
    width: F,
) -> StatusBarInfo
where
    F: Fn(u32) -> usize,
{
    let p = params.normalized();
    let (caret_line, caret_cell) = match selections.last() {
        Some(s) => line_and_cell_at_offset(table, s.head, p, width),
        None => (0, 0),
    };
    format_status_bar_with_caret(
        table,
        selections,
        caret_line,
        caret_cell,
        p,
        rect,
        doc,
        tab_width,
        soft_tabs,
    )
}

/// Formats status-bar strings when the UI has already resolved `(caret_line, caret_cell)`.
#[allow(clippy::too_many_arguments)]
pub fn format_status_bar_with_caret(
    table: &PieceTable,
    selections: &[Selection],
    caret_line: usize,
    caret_cell: usize,
    params: LayoutParams,
    rect: Option<RectSelection>,
    doc: &DocumentState,
    tab_width: usize,
    soft_tabs: bool,
) -> StatusBarInfo {
    let unit = params.ascii_width.max(1);
    // Match Go To Line when the font has no fixed column width.
    let column = if params.proportional {
        let head = selections.last().map_or(0, |s| s.head.min(table.len()));
        table.utf16_offset_at(head).saturating_sub(table.utf16_offset_at(table.line_start(caret_line)))
    } else {
        caret_cell / unit
    };
    let position = format!("行 {}, 桁 {}", caret_line + 1, column + 1);

    let selection = if let Some(r) = rect {
        format!("矩形 {} 行 × {} 桁", r.line_count(), r.column_width(unit))
    } else if selections.len() > 1 {
        format!("{} 個のカーソル", selections.len())
    } else if let Some(s) = selections.last().filter(|s| !s.is_empty()) {
        let r = s.range();
        let lines = table.line_at(r.end) - table.line_at(r.start) + 1;
        if r.len() > STATUS_BAR_CHAR_COUNT_LIMIT {
            format!("{lines} 行選択")
        } else {
            let chars = table.string_in(r).graphemes(true).count();
            if lines > 1 {
                format!("{chars} 文字選択（{lines} 行）")
            } else {
                format!("{chars} 文字選択")
            }
        }
    } else {
        format!("{} 行", table.line_count())
    };

    let language = doc
        .language_name
        .as_deref()
        .unwrap_or("プレーンテキスト")
        .to_string();

    let indent = if soft_tabs {
        format!("スペース: {tab_width}")
    } else {
        format!("タブ: {tab_width}")
    };

    let encoding = if doc.has_bom {
        format!("{} (BOM)", doc.encoding.display_name())
    } else {
        doc.encoding.display_name().to_string()
    };

    let line_ending = if doc.mixed_line_endings {
        format!("混在→{}", doc.line_ending.display_name())
    } else {
        doc.line_ending.display_name().to_string()
    };

    StatusBarInfo {
        position,
        selection,
        language,
        indent,
        encoding,
        line_ending,
    }
}

/// Label used in the status bar's line-ending popup menu (matching `StatusBar.lineEndingMenu`).
pub fn line_ending_menu_label(le: LineEnding) -> &'static str {
    match le {
        LineEnding::Lf => "LF (macOS / Unix)",
        LineEnding::Crlf => "CRLF (Windows)",
        LineEnding::Cr => "CR (Classic Mac)",
    }
}

/// Warning prompt text shown when switching to an encoding that cannot represent all characters.
pub fn unencodable_warning_message(encoding: TextEncoding, count: usize) -> String {
    format!(
        "{} で表せない文字が {} 個あります。",
        encoding.display_name(),
        count
    )
}

/// Confirmation prompt text shown when reopening a modified document with another encoding.
pub fn reopen_dirty_warning_message(encoding: TextEncoding) -> String {
    format!(
        "変更を破棄して {} で開き直しますか？",
        encoding.display_name()
    )
}
