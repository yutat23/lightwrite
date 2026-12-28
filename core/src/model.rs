//! Document editing model: selections, atomic multi-cursor edits, undo/redo history,
//! typing coalescing, and generation / state identity tracking.

use std::collections::VecDeque;
use std::ops::Range;

use crate::piece::{AddStore, PieceTable};
use crate::snapshot::TextSnapshot;

/// A caret (`anchor == head`) or selection range in byte offsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Selection {
    pub anchor: usize,
    pub head: usize,
}

impl Selection {
    #[inline]
    pub fn caret(offset: usize) -> Self {
        Self {
            anchor: offset,
            head: offset,
        }
    }

    #[inline]
    pub fn new(anchor: usize, head: usize) -> Self {
        Self { anchor, head }
    }

    #[inline]
    pub fn from_range(range: Range<usize>) -> Self {
        Self {
            anchor: range.start,
            head: range.end,
        }
    }

    #[inline]
    pub fn range(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }
}

impl From<usize> for Selection {
    fn from(offset: usize) -> Self {
        Self::caret(offset)
    }
}

impl From<Range<usize>> for Selection {
    fn from(range: Range<usize>) -> Self {
        Self::from_range(range)
    }
}

/// Describes which lines were affected by a document mutation.
///
/// Lines `first_line..=old_last_line` of the previous text became `first_line..=new_last_line`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextChange {
    pub first_line: usize,
    pub old_last_line: usize,
    pub new_last_line: usize,
}

impl TextChange {
    #[inline]
    pub fn line_delta(&self) -> isize {
        self.new_last_line as isize - self.old_last_line as isize
    }
}

/// Maps offsets of the text before a batch of non-overlapping edits to the text after it
/// (Swift `OffsetMap`).
pub struct OffsetMap {
    /// Sorted by position: range, new length, and the length change of all edits before this one.
    edits: Vec<(Range<usize>, usize, isize)>,
}

impl OffsetMap {
    pub fn new(batch: &[TextEdit]) -> Self {
        let mut edits: Vec<_> = batch.iter().map(|e| (e.range.clone(), e.text.len(), 0)).collect();
        edits.sort_by_key(|(r, _, _)| (r.start, r.end));
        let mut delta = 0;
        for (r, n, before) in &mut edits {
            *before = delta;
            delta += *n as isize - r.len() as isize;
        }
        Self { edits }
    }

    /// Where `off` ends up. An offset where text is inserted stays before it; one inside a
    /// replaced range stays within the new text.
    pub fn map(&self, off: usize) -> usize {
        self.map_with(off, false)
    }

    /// Like [`Self::map`], but an offset where text is inserted goes after it.
    pub fn map_after(&self, off: usize) -> usize {
        self.map_with(off, true)
    }

    fn map_with(&self, off: usize, after_insertions: bool) -> usize {
        let i = self.edits.partition_point(|(r, _, _)| r.start < off);
        let mut shift = 0;
        if let Some((r, n, before)) = i.checked_sub(1).map(|i| &self.edits[i]) {
            if off < r.end {
                return (r.start as isize + before) as usize + (off - r.start).min(*n);
            }
            shift = before + *n as isize - r.len() as isize;
        }
        match self.edits.get(i) {
            Some((r, n, _)) if after_insertions && *r == (off..off) => shift += *n as isize,
            _ => {}
        }
        (off as isize + shift) as usize
    }
}

/// Edits and the selections after them (one per selection before, in the same order).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedEdits {
    pub edits: Vec<TextEdit>,
    pub selections: Vec<Selection>,
}

/// A single replacement of byte `range` with UTF-8 `text`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEdit {
    pub range: Range<usize>,
    pub text: String,
}

impl TextEdit {
    pub fn new(range: Range<usize>, text: impl Into<String>) -> Self {
        Self {
            range,
            text: text.into(),
        }
    }
}

/// Classification of an edit used to decide undo coalescing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EditKind {
    Typing,
    DeleteBackward,
    DeleteForward,
    Other,
}

/// Result returned by [`TextModel::apply`] and [`TextModel::apply_with_selections`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyResult {
    /// Each edit's inserted byte range in post-edit coordinates (same order as input `edits`).
    pub inserted: Vec<Range<usize>>,
    /// Line change summary, or `None` if `edits` was empty or a no-op.
    pub change: Option<TextChange>,
}

/// Why [`TextModel::try_apply`] rejected a batch of edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditError {
    OutOfBounds { range: Range<usize>, len: usize },
    Overlap { range: Range<usize>, previous_end: usize },
    NotCharBoundary { range: Range<usize> },
}

impl std::fmt::Display for EditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EditError::OutOfBounds { range, len } => write!(f, "edit range {range:?} out of bounds 0..{len}"),
            EditError::Overlap { range, previous_end } => {
                write!(f, "edit range {range:?} overlaps the previous one (ends at {previous_end})")
            }
            EditError::NotCharBoundary { range } => write!(f, "edit range {range:?} is not on UTF-8 character boundaries"),
        }
    }
}

impl std::error::Error for EditError {}

struct UndoRecord {
    table: PieceTable,
    selections: Vec<Selection>,
    state_id: u64,
}

/// Document text plus selections and undo/redo history.
///
/// Unlike the Swift `onChange` callback, mutating methods return [`TextChange`] directly
/// so the Rust core stays reentrancy-free and straightforward to expose over C FFI.
pub struct TextModel {
    table: PieceTable,
    store: AddStore,
    selections: Vec<Selection>,
    generation: u64,
    state_id: u64,
    next_state_id: u64,
    undo_stack: VecDeque<UndoRecord>,
    redo_stack: Vec<UndoRecord>,
    last_kind: Option<EditKind>,
    last_selections_after_edit: Vec<Selection>,
    max_undo_levels: usize,
}

impl Default for TextModel {
    fn default() -> Self {
        Self::new(PieceTable::new())
    }
}

impl TextModel {
    pub const DEFAULT_MAX_UNDO_LEVELS: usize = 10_000;
    /// Batches of at least this many edits go through [`PieceTable::replace_many`].
    const BULK_EDITS: usize = 32;

    /// Creates a new model backed by `table` with a single caret at byte offset 0.
    pub fn new(table: PieceTable) -> Self {
        Self {
            table,
            store: AddStore::new(),
            selections: vec![Selection::caret(0)],
            generation: 0,
            state_id: 0,
            next_state_id: 1,
            undo_stack: VecDeque::new(),
            redo_stack: Vec::new(),
            last_kind: None,
            last_selections_after_edit: Vec::new(),
            max_undo_levels: Self::DEFAULT_MAX_UNDO_LEVELS,
        }
    }

    /// Creates an empty document model.
    pub fn empty() -> Self {
        Self::new(PieceTable::new())
    }

    #[inline]
    pub fn table(&self) -> &PieceTable {
        &self.table
    }

    #[inline]
    pub fn store(&self) -> &AddStore {
        &self.store
    }

    #[inline]
    pub fn store_mut(&mut self) -> &mut AddStore {
        &mut self.store
    }

    #[inline]
    pub fn selections(&self) -> &[Selection] {
        &self.selections
    }

    /// Sets the active selections. An empty list is normalized to `[Selection::caret(0)]`.
    pub fn set_selections(&mut self, selections: Vec<Selection>) {
        if selections.is_empty() {
            self.selections = vec![Selection::caret(0)];
        } else {
            self.selections = selections;
        }
    }

    /// Monotonically increments on every text change (including undo/redo/reset).
    #[inline]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Identifies the current text state (restored by undo/redo), for dirty tracking.
    #[inline]
    pub fn state_id(&self) -> u64 {
        self.state_id
    }

    #[inline]
    pub fn max_undo_levels(&self) -> usize {
        self.max_undo_levels
    }

    /// Limits the undo history. As in the Swift model, older steps are dropped when the next
    /// (non-coalesced) edit is recorded, not immediately.
    pub fn set_max_undo_levels(&mut self, max: usize) {
        self.max_undo_levels = max;
    }

    #[inline]
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    #[inline]
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// Ends typing/deletion coalescing so the next edit starts a new undo step.
    pub fn break_undo_coalescing(&mut self) {
        self.last_kind = None;
    }

    /// Creates a contiguous snapshot of the current text (see [`TextSnapshot::new`]).
    pub fn snapshot(&self) -> std::io::Result<TextSnapshot> {
        TextSnapshot::new(&self.table)
    }

    /// Replaces the whole text (e.g. revert) and clears undo/redo history.
    pub fn reset(&mut self, table: PieceTable) -> TextChange {
        let old_last_line = self.table.line_feeds();
        let new_last_line = table.line_feeds();
        self.table = table;
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.last_kind = None;
        self.last_selections_after_edit.clear();
        self.selections = vec![Selection::caret(0)];
        self.generation += 1;
        self.state_id = self.next_state_id;
        self.next_state_id += 1;
        TextChange {
            first_line: 0,
            old_last_line,
            new_last_line,
        }
    }

    /// Applies non-overlapping edits atomically, placing carets at the end of each inserted range.
    ///
    /// # Panics
    /// If a range is out of bounds, overlaps another, or is not on UTF-8 character boundaries;
    /// the model is left unchanged. [`TextModel::try_apply`] reports these as errors instead.
    pub fn apply(&mut self, edits: &[TextEdit], kind: EditKind) -> ApplyResult {
        self.apply_inner(edits, kind, None::<fn(&[Range<usize>]) -> Vec<Selection>>)
            .unwrap_or_else(|e| panic!("{e}"))
    }

    /// Like [`TextModel::apply`], with the selections after the edit given directly (`None`: carets
    /// at the end of each inserted range), and invalid edits reported as errors with the model unchanged.
    pub fn try_apply(
        &mut self,
        edits: &[TextEdit],
        kind: EditKind,
        selections_after: Option<Vec<Selection>>,
    ) -> Result<ApplyResult, EditError> {
        match selections_after {
            Some(sels) => self.apply_inner(edits, kind, Some(move |_: &[Range<usize>]| sels)),
            None => self.apply_inner(edits, kind, None::<fn(&[Range<usize>]) -> Vec<Selection>>),
        }
    }

    /// Applies non-overlapping edits atomically, computing post-edit selections via `selections_after`.
    pub fn apply_with_selections<F>(
        &mut self,
        edits: &[TextEdit],
        kind: EditKind,
        selections_after: F,
    ) -> ApplyResult
    where
        F: FnOnce(&[Range<usize>]) -> Vec<Selection>,
    {
        self.apply_inner(edits, kind, Some(selections_after))
            .unwrap_or_else(|e| panic!("{e}"))
    }

    fn is_char_boundary(&self, offset: usize) -> bool {
        offset == 0 || offset == self.table.len() || self.table.byte_at(offset) & 0xC0 != 0x80
    }

    fn apply_inner<F>(
        &mut self,
        edits: &[TextEdit],
        kind: EditKind,
        selections_after: Option<F>,
    ) -> Result<ApplyResult, EditError>
    where
        F: FnOnce(&[Range<usize>]) -> Vec<Selection>,
    {
        if edits.is_empty() {
            return Ok(ApplyResult {
                inserted: Vec::new(),
                change: None,
            });
        }

        let mut order: Vec<usize> = (0..edits.len()).collect();
        order.sort_by_key(|&i| edits[i].range.start);

        // Check the whole batch before changing anything, so a bad batch leaves the model intact.
        let mut prev_end = 0;
        for &i in &order {
            let r = &edits[i].range;
            if r.start > r.end || r.end > self.table.len() {
                return Err(EditError::OutOfBounds { range: r.clone(), len: self.table.len() });
            }
            if r.start < prev_end {
                return Err(EditError::Overlap { range: r.clone(), previous_end: prev_end });
            }
            if !self.is_char_boundary(r.start) || !self.is_char_boundary(r.end) {
                return Err(EditError::NotCharBoundary { range: r.clone() });
            }
            prev_end = r.end;
        }

        // New-coordinate ranges, computed in ascending order.
        let mut inserted = vec![0..0; edits.len()];
        let mut delta: isize = 0;
        for &i in &order {
            let e = &edits[i];
            let start = (e.range.start as isize + delta) as usize;
            let n = e.text.len();
            inserted[i] = start..(start + n);
            delta += n as isize - e.range.len() as isize;
        }

        if edits.iter().all(|e| e.range.is_empty() && e.text.is_empty()) {
            return Ok(ApplyResult {
                inserted,
                change: None,
            });
        }

        let coalesce = kind != EditKind::Other
            && Some(kind) == self.last_kind
            && self.selections == self.last_selections_after_edit
            && !self.undo_stack.is_empty();
        if !coalesce {
            self.undo_stack.push_back(UndoRecord {
                table: self.table.clone(),
                selections: self.selections.clone(),
                state_id: self.state_id,
            });
            while self.undo_stack.len() > self.max_undo_levels {
                self.undo_stack.pop_front();
            }
        }
        self.redo_stack.clear();

        let first_offset = edits[order[0]].range.start;
        let last_offset = edits[*order.last().unwrap()].range.end;
        let first_line = self.table.line_at(first_offset);
        let old_last_line = self.table.line_at(last_offset);
        let old_line_feeds = self.table.line_feeds();

        if edits.len() < Self::BULK_EDITS {
            for &i in order.iter().rev() {
                let e = &edits[i];
                self.table.delete(e.range.clone());
                if !e.text.is_empty() {
                    self.table.insert(&e.text, e.range.start, &mut self.store);
                }
            }
        } else {
            let ascending: Vec<_> = order.iter().map(|&i| (edits[i].range.clone(), edits[i].text.as_str())).collect();
            self.table.replace_many(&ascending, &mut self.store);
        }

        self.generation += 1;
        self.state_id = self.next_state_id;
        self.next_state_id += 1;

        let new_selections = match selections_after {
            Some(f) => f(&inserted),
            None => inserted.iter().map(|r| Selection::caret(r.end)).collect(),
        };
        self.set_selections(new_selections);
        self.last_kind = Some(kind);
        self.last_selections_after_edit = self.selections.clone();

        let line_diff = self.table.line_feeds() as isize - old_line_feeds as isize;
        let new_last_line = (old_last_line as isize + line_diff) as usize;
        Ok(ApplyResult {
            inserted,
            change: Some(TextChange {
                first_line,
                old_last_line,
                new_last_line,
            }),
        })
    }

    /// Replaces the whole text with a prebuilt table as one undoable step (used by replace-all).
    pub fn replace_all(
        &mut self,
        new_table: PieceTable,
        new_selections: Vec<Selection>,
    ) -> TextChange {
        // Like the Swift model, replace-all does not trim the history (the next edit does).
        self.undo_stack.push_back(UndoRecord {
            table: self.table.clone(),
            selections: self.selections.clone(),
            state_id: self.state_id,
        });
        self.redo_stack.clear();
        let next_id = self.next_state_id;
        self.next_state_id += 1;
        self.last_kind = None;
        self.swap_in(new_table, new_selections, next_id)
    }

    /// Undoes the last edit step, returning the affected line range or `None` if nothing to undo.
    pub fn undo(&mut self) -> Option<TextChange> {
        let rec = self.undo_stack.pop_back()?;
        self.redo_stack.push(UndoRecord {
            table: self.table.clone(),
            selections: self.selections.clone(),
            state_id: self.state_id,
        });
        self.last_kind = None;
        Some(self.swap_in(rec.table, rec.selections, rec.state_id))
    }

    /// Redoes the last undone step, returning the affected line range or `None` if nothing to redo.
    pub fn redo(&mut self) -> Option<TextChange> {
        let rec = self.redo_stack.pop()?;
        self.undo_stack.push_back(UndoRecord {
            table: self.table.clone(),
            selections: self.selections.clone(),
            state_id: self.state_id,
        });
        self.last_kind = None;
        Some(self.swap_in(rec.table, rec.selections, rec.state_id))
    }

    fn swap_in(
        &mut self,
        new_table: PieceTable,
        new_selections: Vec<Selection>,
        state_id: u64,
    ) -> TextChange {
        let old = std::mem::replace(&mut self.table, new_table);
        let (prefix, suffix) = old.common_edges(&self.table);
        self.generation += 1;
        self.state_id = state_id;
        let len = self.table.len();
        let clamped: Vec<Selection> = new_selections
            .into_iter()
            .map(|s| Selection::new(s.anchor.min(len), s.head.min(len)))
            .collect();
        self.set_selections(clamped);
        let first_line = old.line_at(prefix);
        let old_last = old.line_at(prefix.max(old.len() - suffix));
        let new_last = self.table.line_at(prefix.max(self.table.len() - suffix));
        TextChange {
            first_line,
            old_last_line: old_last,
            new_last_line: new_last,
        }
    }
}
