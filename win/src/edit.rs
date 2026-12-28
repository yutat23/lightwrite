//! Editing commands of the editor window: the OS-independent plans come from `lightwrite_editor`
//! (the Mac app's behaviour); this applies them and keeps the layout, caret and rectangle in step.

use lightwrite_core::layout::LayoutParams;
use lightwrite_core::model::{ApplyResult, EditKind, Selection};
use lightwrite_editor::commands::{self as ec, ClipboardKind, ClipboardPayload, EditPlan};
use lightwrite_editor::rect::{self, RectSelection};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::UI::WindowsAndMessaging::MB_OK;

use crate::commands::Command;
use crate::view::View;

pub(crate) fn beep() {
    unsafe {
        let _ = MessageBeep(MB_OK);
    }
}

impl View {
    /// Layout parameters of logical lines (rectangles ignore wrapping).
    pub(crate) fn line_params(&self) -> LayoutParams {
        let p = self.layout.params();
        LayoutParams { wrap_columns: None, ..p }
    }

    pub(crate) fn tab_width(&self) -> usize {
        self.tab_width
    }

    pub(crate) fn soft_tabs(&self) -> bool {
        self.soft_tabs
    }

    pub(crate) fn auto_indent(&self) -> bool {
        crate::settings::current().auto_indent
    }

    /// Applies a plan; an empty plan beeps.
    pub(crate) fn apply_plan(&mut self, plan: EditPlan) {
        if self.extra.read_only { beep(); return; }
        if plan.is_empty() {
            beep();
            return;
        }
        let r = plan.apply(&mut self.model);
        self.after_apply(r);
    }

    pub(crate) fn after_apply(&mut self, r: ApplyResult) {
        self.rect = None;
        self.after_change(r.change);
        self.invalidate();
    }

    pub(crate) fn set_selections(&mut self, sels: Vec<Selection>) {
        self.rect = None;
        self.model.break_undo_coalescing();
        self.model.set_selections(sels);
        self.goal_x = None;
        self.status_changed = true;
        self.scroll_to_caret();
        self.invalidate();
    }

    /// Runs an editing command; false if `cmd` is not one.
    pub(crate) fn edit_command(&mut self, cmd: Command) -> bool {
        let table = self.model.table();
        let sels = self.model.selections().to_vec();
        let plan = match cmd {
            Command::Delete => {
                self.delete_key(true, false);
                return true;
            }
            Command::SelectLine => {
                let s = ec::select_line(table, &sels);
                self.set_selections(s);
                return true;
            }
            Command::SelectWord => {
                let s = ec::select_word(table, &sels);
                self.set_selections(s);
                return true;
            }
            Command::AddNextMatch => {
                match ec::select_next_occurrence(table, &sels) {
                    Some(s) => self.set_selections(s),
                    None => beep(),
                }
                return true;
            }
            Command::AllMatches => {
                match ec::select_all_occurrences(table, &sels) {
                    // The view stays where it is.
                    Some(ec::Occurrences::Selections(s)) => {
                        self.rect = None;
                        self.model.break_undo_coalescing();
                        self.model.set_selections(s);
                        self.goal_x = None;
                        self.status_changed = true;
                        self.invalidate();
                    }
                    Some(ec::Occurrences::TooMany(_)) | None => beep(),
                }
                return true;
            }
            Command::GoToBracket | Command::SelectInBrackets => {
                let found = if cmd == Command::GoToBracket { ec::go_to_bracket(table, &sels) } else { ec::select_in_brackets(table, &sels) };
                match found {
                    Some(s) => self.set_selections(s),
                    None => beep(),
                }
                return true;
            }
            Command::JoinLines => match ec::plan_join_lines(table, &sels) {
                Some(p) => p,
                None => {
                    beep();
                    return true;
                }
            },
            Command::SortLinesDescending => ec::plan_sort_lines_descending(table, &sels),
            Command::ReverseLines => ec::plan_reverse_lines(table, &sels),
            Command::TabsToSpaces => ec::plan_tabs_to_spaces(table, &sels, self.tab_width()),
            Command::SpacesToTabs => ec::plan_spaces_to_tabs(table, &sels, self.tab_width()),
            Command::Indent => ec::plan_shift_right(table, &sels, self.tab_width(), self.soft_tabs()),
            Command::Outdent => ec::plan_shift_left(table, &sels, self.tab_width()),
            Command::ToggleComment => match self.comment_prefix.as_deref() {
                Some(p) => ec::plan_toggle_comment(table, &sels, p),
                None => {
                    beep();
                    return true;
                }
            },
            Command::DuplicateLine => ec::plan_duplicate_line(table, &sels),
            Command::DeleteLine => ec::plan_delete_line(table, &sels),
            Command::MoveLineUp | Command::MoveLineDown => {
                match ec::plan_move_lines(table, &sels, cmd == Command::MoveLineUp) {
                    Some(p) => p,
                    None => {
                        beep();
                        return true;
                    }
                }
            }
            Command::SortLines => ec::plan_sort_lines(table, &sels),
            Command::RemoveDuplicateLines => ec::plan_remove_duplicate_lines(table, &sels),
            Command::TrimTrailingWhitespace => ec::plan_trim_trailing_whitespace(table, &sels),
            Command::Uppercase => ec::plan_uppercase(table, &sels),
            Command::Lowercase => ec::plan_lowercase(table, &sels),
            Command::Capitalize => ec::plan_capitalize(table, &sels),
            Command::ToHalfWidth => ec::plan_to_halfwidth(table, &sels),
            Command::ToFullWidth => ec::plan_to_fullwidth(table, &sels),
            _ => return false,
        };
        self.apply_plan(plan);
        true
    }

    // MARK: Typing

    /// Typed text: into the rectangle's rows, or replacing every selection.
    pub(crate) fn type_text(&mut self, text: &str) {
        if self.extra.read_only { beep(); return; }
        if let Some(r) = self.rect {
            let params = self.line_params();
            let res = rect::rect_replace(&mut self.model, r, text, params, |v| self.widths.cells(v));
            self.after_rect_edit(res);
            return;
        }
        if self.pairs(Some(text)) {
            return;
        }
        self.insert_text(text, EditKind::Typing);
    }

    /// Types `text` (backspace: `None`) with automatic pairs. False if it is an ordinary edit.
    fn pairs(&mut self, text: Option<&str>) -> bool {
        if !crate::settings::current().auto_pairs || self.rect.is_some() {
            return false;
        }
        let Some(plan) = ec::plan_pairs(self.model.table(), self.model.selections(), text) else { return false };
        if plan.is_empty() {
            self.set_selections(plan.selections);
        } else {
            self.apply_plan(plan);
        }
        true
    }

    /// Tidies the text as the settings ask before it is saved.
    pub(crate) fn tidy_for_save(&mut self) {
        let s = crate::settings::current();
        if self.extra.read_only || self.loading || !(s.trim_on_save || s.final_newline_on_save) {
            return;
        }
        let lang = self.doc.language_name.as_deref();
        if let Some(plan) = ec::plan_tidy(self.model.table(), self.model.selections(), s.trim_on_save, s.final_newline_on_save, lang) {
            self.model.break_undo_coalescing();
            self.apply_plan(plan);
        }
    }

    pub(crate) fn after_rect_edit(&mut self, res: rect::RectEditResult) {
        self.after_change(res.apply.change);
        self.rect = Some(res.rect);
        self.scroll_to_caret();
    }

    pub(crate) fn newline(&mut self) {
        if self.doc.language_name.as_deref() == Some("Markdown") && self.rect.is_none() {
            let name = if self.auto_indent() { "enterIndent" } else { "enter" };
            if self.markdown_edit(name).is_ok() { return; }
        }
        let plan = ec::plan_insert_newline(self.model.table(), self.model.selections(), self.auto_indent());
        self.apply_plan(plan);
    }

    pub(crate) fn markdown_edit(&mut self, name: &str) -> Result<(), &'static str> {
        if self.extra.read_only || self.rect.is_some() || self.comp.is_some() {
            return Err("編集できる原文で操作してください。");
        }
        let edits = lightwrite_core::markdown::edit::format(self.model.table(), self.model.selections(), name)?;
        self.apply_plan(EditPlan {
            kind: EditKind::Other,
            selections: edits.iter().map(|e| Selection::new(e.anchor, e.head)).collect(),
            edits: edits.into_iter().map(|e| lightwrite_core::TextEdit::new(e.start..e.end, e.text)).collect(),
        });
        Ok(())
    }

    pub(crate) fn tab(&mut self, back: bool) {
        if self.extra.read_only { beep(); return; }
        if let Some(r) = self.rect {
            if back {
                beep();
                return;
            }
            let params = self.line_params();
            let soft = self.soft_tabs();
            let res = rect::rect_insert_tab(&mut self.model, r, soft, params, |v| self.widths.cells(v));
            self.after_rect_edit(res);
            return;
        }
        let table = self.model.table();
        let sels = self.model.selections();
        let plan = if back {
            ec::plan_insert_backtab(table, sels, self.tab_width())
        } else {
            ec::plan_insert_tab(table, sels, self.soft_tabs(), self.layout.params(), |v| self.widths.cells(v))
        };
        self.apply_plan(plan);
    }

    /// Backspace / Delete, with Ctrl a word at a time.
    pub(crate) fn delete_key(&mut self, forward: bool, word: bool) {
        if self.extra.read_only { beep(); return; }
        if let Some(r) = self.rect {
            if !word {
                let params = self.line_params();
                match rect::rect_delete(&mut self.model, r, !forward, params, |v| self.widths.cells(v)) {
                    Some(res) => self.after_rect_edit(res),
                    None => beep(),
                }
                return;
            }
        }
        if !forward && !word && self.pairs(None) {
            return;
        }
        let table = self.model.table();
        let sels = self.model.selections();
        let plan = match (forward, word) {
            (false, false) => ec::plan_delete_backward(table, sels, self.tab_width(), self.soft_tabs()),
            (true, false) => ec::plan_delete_forward(table, sels),
            (false, true) => ec::plan_delete_word_backward(table, sels),
            (true, true) => ec::plan_delete_word_forward(table, sels),
        };
        self.apply_plan(plan);
    }

    /// Esc: rectangle, then extra cursors, then the selection.
    pub(crate) fn escape(&mut self) -> bool {
        if self.rect.is_some() {
            let head = self.head();
            self.set_selections(vec![Selection::caret(head)]);
            return true;
        }
        if let Some(s) = ec::cancel_multi_cursor(self.model.selections()) {
            self.set_selections(s);
            return true;
        }
        if let Some(s) = self.model.selections().last().filter(|s| !s.is_empty()) {
            let head = s.head;
            self.set_selections(vec![Selection::caret(head)]);
            return true;
        }
        false
    }

    /// Alt+Shift+arrows: grow the rectangle by lines or half-width cells.
    pub(crate) fn extend_rect(&mut self, d_line: isize, d_cell: isize) {
        let params = self.line_params();
        let cur = self.rect;
        // `d_cell` is in half-width columns.
        let res = rect::apply_extend_rect(&mut self.model, cur, d_line, d_cell, params, |v| self.widths.cells(v));
        self.rect = Some(res.rect);
        self.goal_x = None;
        self.status_changed = true;
        self.scroll_to_caret();
        self.invalidate();
    }

    /// Sets the rectangle (Alt+drag) and the selections it covers.
    pub(crate) fn set_rect(&mut self, r: RectSelection) {
        let params = self.line_params();
        let sels = rect::rect_selections(self.model.table(), r, params, |v| self.widths.cells(v));
        self.model.break_undo_coalescing();
        self.model.set_selections(sels);
        self.rect = Some(r);
        self.status_changed = true;
        self.invalidate();
    }

    // MARK: Clipboard

    /// What Copy puts on the clipboard: the rectangle, the selections, or whole lines.
    pub(crate) fn copy_payload(&self) -> ClipboardPayload {
        match self.rect {
            Some(r) => rect::rect_copy(self.model.table(), r, self.line_params(), |v| self.widths.cells(v)),
            None => ec::copy_selections(self.model.table(), self.model.selections()),
        }
    }

    /// Removes what Cut copied.
    pub(crate) fn cut_selection(&mut self) {
        if self.extra.read_only { beep(); return; }
        if let Some(r) = self.rect {
            let params = self.line_params();
            let (_, res) = rect::rect_cut(&mut self.model, r, params, |v| self.widths.cells(v));
            self.after_rect_edit(res);
            return;
        }
        let (_, plan) = ec::plan_cut(self.model.table(), self.model.selections());
        self.apply_plan(plan);
    }

    pub(crate) fn paste_payload(&mut self, text: &str, kind: ClipboardKind) {
        if self.extra.read_only { beep(); return; }
        if kind == ClipboardKind::Rectangular {
            let params = self.line_params();
            let cur = self.rect;
            let r = rect::rect_paste(&mut self.model, cur, text, params, |v| self.widths.cells(v));
            // The paste first clears the box (a change not reported in `r`): those lines are laid out again.
            if let Some(b) = cur {
                self.layout.invalidate_lines(b.lines(), self.model.table(), &self.widths);
                self.forget_lines_from(*b.lines().start());
                if let Some(h) = self.highlighter.as_mut() {
                    let last = *b.lines().end();
                    h.apply(&lightwrite_core::model::TextChange { first_line: *b.lines().start(), old_last_line: last, new_last_line: last });
                }
            }
            self.after_apply(r);
            return;
        }
        if self.rect.is_some() {
            // Ordinary text typed into a rectangle goes into each of its rows.
            self.type_text(&lightwrite_editor::commands::normalize_paste_newlines(text));
            return;
        }
        let plan = ec::plan_paste(self.model.table(), self.model.selections(), text, kind);
        self.apply_plan(plan);
    }
}
