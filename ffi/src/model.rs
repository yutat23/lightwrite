//! The editable document model: text, selections and undo history (`TextModel`).
//!
//! A model handle is used from one thread at a time (the app's main thread). Mutations report the
//! changed lines through `out_change`; the caller notifies its observers after the call returns.

use lightwrite_core::{EditKind, Selection, TextChange, TextEdit, TextModel};

use crate::*;

/// Document text plus selections and undo history (opaque). Free with `lw_model_free`.
pub struct LWModel {
    model: TextModel,
}

/// A selection: byte offsets of the fixed end and the moving end.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct LWSelection {
    pub anchor: usize,
    pub head: usize,
}

/// One edit of a batch: replace bytes `start..end` with `text_len` bytes at `text_offset` of the batch's text buffer.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct LWEdit {
    pub start: usize,
    pub end: usize,
    pub text_offset: usize,
    pub text_len: usize,
}

/// Lines `first_line..=old_last_line` of the previous text became `first_line..=new_last_line`.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct LWChange {
    pub first_line: usize,
    pub old_last_line: usize,
    pub new_last_line: usize,
}

/// Counters and history flags of a model.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct LWModelState {
    /// Increments on every text change.
    pub generation: u64,
    /// Identifies the text state (restored by undo), for dirty tracking.
    pub state_id: u64,
    pub can_undo: bool,
    pub can_redo: bool,
}

pub const LW_EDIT_TYPING: u8 = 0;
pub const LW_EDIT_DELETE_BACKWARD: u8 = 1;
pub const LW_EDIT_DELETE_FORWARD: u8 = 2;
pub const LW_EDIT_OTHER: u8 = 3;

fn change(c: TextChange) -> LWChange {
    LWChange { first_line: c.first_line, old_last_line: c.old_last_line, new_last_line: c.new_last_line }
}

pub(crate) fn selections_from(s: &[LWSelection]) -> Vec<Selection> {
    s.iter().map(|s| Selection::new(s.anchor, s.head)).collect()
}

/// # Safety
/// `m` must be NULL or a live model not used elsewhere during the call.
unsafe fn model_mut<'a>(m: *mut LWModel) -> Option<&'a mut TextModel> {
    // SAFETY: the caller's contract.
    unsafe { m.as_mut() }.map(|m| &mut m.model)
}

/// # Safety
/// `m` must be NULL or a live model.
unsafe fn model_ref<'a>(m: *const LWModel) -> Option<&'a TextModel> {
    // SAFETY: the caller's contract.
    unsafe { m.as_ref() }.map(|m| &m.model)
}

/// A model over a copy of `table` (shares its pieces), with one caret at 0 and no history.
///
/// # Safety
/// `table` must be a live table.
#[no_mangle]
pub unsafe extern "C" fn lw_model_new(table: *const LWTable) -> *mut LWModel {
    guard_value(std::ptr::null_mut(), || match unsafe { table_ref(table) } {
        Some(t) => into_handle(LWModel { model: TextModel::new(t.clone()) }),
        None => std::ptr::null_mut(),
    })
}

/// Frees a model (NULL is allowed). Tables taken from it stay valid.
///
/// # Safety
/// `m` must come from `lw_model_new` and not be used afterwards.
#[no_mangle]
pub unsafe extern "C" fn lw_model_free(m: *mut LWModel) {
    unsafe { free_handle(m) }
}

/// The current text as a new table handle (cheap; later edits do not affect it).
///
/// # Safety
/// `m` must be a live model.
#[no_mangle]
pub unsafe extern "C" fn lw_model_table(m: *const LWModel) -> *mut LWTable {
    guard_value(std::ptr::null_mut(), || match unsafe { model_ref(m) } {
        Some(m) => new_table(m.table().clone()),
        None => std::ptr::null_mut(),
    })
}

/// # Safety
/// `m` must be a live model.
#[no_mangle]
pub unsafe extern "C" fn lw_model_state(m: *const LWModel) -> LWModelState {
    guard_value(LWModelState::default(), || match unsafe { model_ref(m) } {
        Some(m) => LWModelState { generation: m.generation(), state_id: m.state_id(), can_undo: m.can_undo(), can_redo: m.can_redo() },
        None => LWModelState::default(),
    })
}

/// Number of selections (at least 1).
///
/// # Safety
/// `m` must be a live model.
#[no_mangle]
pub unsafe extern "C" fn lw_model_selection_count(m: *const LWModel) -> usize {
    guard_value(0, || unsafe { model_ref(m) }.map_or(0, |m| m.selections().len()))
}

/// Copies up to `capacity` selections into `out`; returns how many were written.
///
/// # Safety
/// `m` must be a live model; `out` must be writable for `capacity` elements (NULL when 0).
#[no_mangle]
pub unsafe extern "C" fn lw_model_copy_selections(m: *const LWModel, out: *mut LWSelection, capacity: usize) -> usize {
    guard_value(0, || {
        let (Some(m), Some(out)) = (unsafe { model_ref(m) }, unsafe { out_slice(out, capacity) }) else { return 0 };
        let n = m.selections().len().min(out.len());
        for (o, s) in out.iter_mut().zip(m.selections()) {
            o.write(LWSelection { anchor: s.anchor, head: s.head });
        }
        n
    })
}

/// Replaces the selections (an empty list becomes one caret at 0). Offsets are not checked.
///
/// # Safety
/// `m` must be a live model; `selections` must point to `count` elements (NULL when 0).
#[no_mangle]
pub unsafe extern "C" fn lw_model_set_selections(m: *mut LWModel, selections: *const LWSelection, count: usize) -> LWStatus {
    guard(|| {
        let Some(m) = (unsafe { model_mut(m) }) else { return invalid("null argument") };
        let Some(s) = (unsafe { slice(selections, count) }) else { return invalid("invalid selections") };
        m.set_selections(selections_from(s));
        LW_STATUS_OK
    })
}

/// # Safety
/// `m` must be a live model.
#[no_mangle]
pub unsafe extern "C" fn lw_model_max_undo_levels(m: *const LWModel) -> usize {
    guard_value(0, || unsafe { model_ref(m) }.map_or(0, |m| m.max_undo_levels()))
}

/// Limits the undo history, dropping the oldest steps beyond `levels`.
///
/// # Safety
/// `m` must be a live model.
#[no_mangle]
pub unsafe extern "C" fn lw_model_set_max_undo_levels(m: *mut LWModel, levels: usize) {
    guard_value((), || {
        if let Some(m) = unsafe { model_mut(m) } {
            m.set_max_undo_levels(levels)
        }
    })
}

/// Ends typing coalescing so the next edit starts a new undo step.
///
/// # Safety
/// `m` must be a live model.
#[no_mangle]
pub unsafe extern "C" fn lw_model_break_undo_coalescing(m: *mut LWModel) {
    guard_value((), || {
        if let Some(m) = unsafe { model_mut(m) } {
            m.break_undo_coalescing()
        }
    })
}

/// Applies non-overlapping edits atomically as one undo step (or merged into the previous one for
/// consecutive typing / deletion of the same `kind`).
///
/// `text` holds the UTF-8 of all inserted strings; each edit names its slice. `selections` (with
/// `has_selections`) are the selections afterwards; without them, carets go to the end of each
/// inserted text. `*changed` is false when nothing changed (all edits empty), and then `*out` is not written.
/// Invalid edits (out of bounds, overlapping, splitting a UTF-8 sequence, text not UTF-8) return
/// `LW_STATUS_INVALID_ARGUMENT` and leave the model unchanged.
///
/// # Safety
/// `m` must be a live model; the pointers must be valid for their counts (NULL when 0); `out` and `changed` writable.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn lw_model_apply(
    m: *mut LWModel,
    edits: *const LWEdit,
    edit_count: usize,
    text: *const u8,
    text_len: usize,
    kind: u8,
    selections: *const LWSelection,
    selection_count: usize,
    has_selections: bool,
    out: *mut LWChange,
    changed: *mut bool,
) -> LWStatus {
    guard(|| {
        unsafe { put(changed, false) };
        let Some(m) = (unsafe { model_mut(m) }) else { return invalid("null argument") };
        let (Some(edits), Some(text), Some(sels)) =
            (unsafe { slice(edits, edit_count) }, unsafe { slice(text, text_len) }, unsafe { slice(selections, selection_count) })
        else {
            return invalid("invalid buffer");
        };
        let kind = match kind {
            LW_EDIT_TYPING => EditKind::Typing,
            LW_EDIT_DELETE_BACKWARD => EditKind::DeleteBackward,
            LW_EDIT_DELETE_FORWARD => EditKind::DeleteForward,
            LW_EDIT_OTHER => EditKind::Other,
            _ => return invalid(format!("unknown edit kind {kind}")),
        };
        let mut batch = Vec::with_capacity(edits.len());
        for e in edits {
            let Some(bytes) = e.text_offset.checked_add(e.text_len).and_then(|end| text.get(e.text_offset..end)) else {
                return invalid("edit text outside the text buffer");
            };
            let Ok(s) = std::str::from_utf8(bytes) else { return invalid("edit text is not UTF-8") };
            batch.push(TextEdit::new(e.start..e.end, s));
        }
        let after = has_selections.then(|| selections_from(sels));
        match m.try_apply(&batch, kind, after) {
            Ok(result) => {
                if let Some(c) = result.change {
                    unsafe {
                        put(out, change(c));
                        put(changed, true);
                    }
                }
                LW_STATUS_OK
            }
            Err(e) => invalid(e.to_string()),
        }
    })
}

/// Replaces the whole text (e.g. revert) and clears the history; one caret at 0.
///
/// # Safety
/// `m` must be a live model and `table` a live table; `out` writable.
#[no_mangle]
pub unsafe extern "C" fn lw_model_reset(m: *mut LWModel, table: *const LWTable, out: *mut LWChange) -> LWStatus {
    guard(|| {
        let (Some(m), Some(t)) = (unsafe { model_mut(m) }, unsafe { table_ref(table) }) else { return invalid("null argument") };
        let c = m.reset(t.clone());
        unsafe { put(out, change(c)) };
        LW_STATUS_OK
    })
}

/// Replaces the whole text with `table` as one undoable step (replace-all), with the given selections.
///
/// # Safety
/// `m` must be a live model and `table` a live table; `selections` valid for `count` (NULL when 0); `out` writable.
#[no_mangle]
pub unsafe extern "C" fn lw_model_replace_all(
    m: *mut LWModel,
    table: *const LWTable,
    selections: *const LWSelection,
    count: usize,
    out: *mut LWChange,
) -> LWStatus {
    guard(|| {
        let (Some(m), Some(t)) = (unsafe { model_mut(m) }, unsafe { table_ref(table) }) else { return invalid("null argument") };
        let Some(s) = (unsafe { slice(selections, count) }) else { return invalid("invalid selections") };
        let c = m.replace_all(t.clone(), selections_from(s));
        unsafe { put(out, change(c)) };
        LW_STATUS_OK
    })
}

/// Undoes the last step. `*changed` is false when there was nothing to undo.
///
/// # Safety
/// `m` must be a live model; `out` and `changed` writable.
#[no_mangle]
pub unsafe extern "C" fn lw_model_undo(m: *mut LWModel, out: *mut LWChange, changed: *mut bool) -> LWStatus {
    unsafe { history(m, out, changed, TextModel::undo) }
}

/// Redoes the last undone step. `*changed` is false when there was nothing to redo.
///
/// # Safety
/// `m` must be a live model; `out` and `changed` writable.
#[no_mangle]
pub unsafe extern "C" fn lw_model_redo(m: *mut LWModel, out: *mut LWChange, changed: *mut bool) -> LWStatus {
    unsafe { history(m, out, changed, TextModel::redo) }
}

unsafe fn history(m: *mut LWModel, out: *mut LWChange, changed: *mut bool, step: fn(&mut TextModel) -> Option<TextChange>) -> LWStatus {
    guard(|| {
        unsafe { put(changed, false) };
        let Some(m) = (unsafe { model_mut(m) }) else { return invalid("null argument") };
        if let Some(c) = step(m) {
            unsafe {
                put(out, change(c));
                put(changed, true);
            }
        }
        LW_STATUS_OK
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;

    fn table(s: &str) -> *mut LWTable {
        let mut t = ptr::null_mut();
        assert_eq!(unsafe { lw_table_from_bytes(s.as_ptr(), s.len(), &mut t) }, LW_STATUS_OK);
        t
    }

    fn text(m: *const LWModel) -> String {
        let t = unsafe { lw_model_table(m) };
        let info = unsafe { lw_table_info(t) };
        let mut buf = vec![0u8; info.length];
        assert_eq!(unsafe { lw_table_copy(t, 0, usize::MAX, buf.as_mut_ptr(), buf.len()) }, info.length);
        unsafe { lw_table_free(t) };
        String::from_utf8(buf).unwrap()
    }

    fn apply(m: *mut LWModel, edits: &[(usize, usize, &str)], sels: Option<&[LWSelection]>) -> (LWStatus, bool) {
        let mut buf = Vec::new();
        let batch: Vec<LWEdit> = edits
            .iter()
            .map(|&(start, end, s)| {
                let e = LWEdit { start, end, text_offset: buf.len(), text_len: s.len() };
                buf.extend_from_slice(s.as_bytes());
                e
            })
            .collect();
        let (sp, sn) = sels.map_or((ptr::null(), 0), |s| (s.as_ptr(), s.len()));
        let mut c = LWChange::default();
        let mut changed = false;
        let st = unsafe {
            lw_model_apply(m, batch.as_ptr(), batch.len(), buf.as_ptr(), buf.len(), LW_EDIT_OTHER, sp, sn, sels.is_some(), &mut c, &mut changed)
        };
        (st, changed)
    }

    #[test]
    fn apply_rejects_bad_edits_and_keeps_the_model() {
        let t = table("aé\nb");
        let m = unsafe { lw_model_new(t) };
        unsafe { lw_table_free(t) };
        assert_eq!(apply(m, &[(0, 9, "x")], None).0, LW_STATUS_INVALID_ARGUMENT);
        assert_eq!(apply(m, &[(0, 2, "x"), (1, 3, "y")], None).0, LW_STATUS_INVALID_ARGUMENT);
        assert_eq!(apply(m, &[(2, 2, "x")], None).0, LW_STATUS_INVALID_ARGUMENT, "inside é");
        assert_eq!(unsafe { lw_model_state(m) }.generation, 0);
        assert_eq!(text(m), "aé\nb");

        // An empty batch and a no-op edit change nothing; (NULL, 0) buffers are fine.
        let mut changed = true;
        let st = unsafe {
            lw_model_apply(m, ptr::null(), 0, ptr::null(), 0, LW_EDIT_TYPING, ptr::null(), 0, false, ptr::null_mut(), &mut changed)
        };
        assert_eq!((st, changed), (LW_STATUS_OK, false));
        assert_eq!(apply(m, &[(1, 1, "")], None), (LW_STATUS_OK, false));

        // Explicit empty selections become one caret at 0.
        assert_eq!(apply(m, &[(0, 1, "xy")], Some(&[])), (LW_STATUS_OK, true));
        assert_eq!(text(m), "xyé\nb");
        let mut s = [LWSelection { anchor: 9, head: 9 }; 2];
        assert_eq!(unsafe { lw_model_copy_selections(m, s.as_mut_ptr(), 2) }, 1);
        assert_eq!((s[0].anchor, s[0].head), (0, 0));

        let mut c = LWChange::default();
        let mut changed = false;
        assert_eq!(unsafe { lw_model_undo(m, &mut c, &mut changed) }, LW_STATUS_OK);
        assert!(changed);
        assert_eq!(text(m), "aé\nb");
        assert_eq!(unsafe { lw_model_undo(m, &mut c, &mut changed) }, LW_STATUS_OK);
        assert!(!changed);
        unsafe { lw_model_free(m) };
    }
}
