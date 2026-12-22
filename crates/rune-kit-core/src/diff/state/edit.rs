//! Editing a file of the diff in place: the line the caret is on is a text field, and the diff
//! of the old side against the text as typed follows each keystroke.

use rune::{KeyEvent, TextEdit, Tx};

use std::rc::Rc;

use super::{DiffState, FileUi, GapFold, LineRef, digits, hunks_ordered, is_file_monotonic};
use crate::diff::edit::{Editing, Keyed};
use crate::diff::{DiffOptions, FileDiff, Side};

impl DiffState {
    /// Whether `file`'s new side can be edited in place: it is in bounds, has both stored whole
    /// texts (not a bare parsed patch), is not binary, and is not deleted or old-side-only.
    pub fn can_edit(&self, file: usize) -> bool {
        self.files.get(file).is_some_and(Editing::can_edit)
    }

    /// Edit file `file`'s new side in place, putting the caret at the start of its 1-based line
    /// `line` (clamped): that line becomes an inline text field (wrapping when
    /// [`DiffState::wrap`] is enabled), other new-side lines place the caret where they're
    /// clicked, and the diff follows each keystroke.
    ///
    /// Every unchanged range of `file` opens so each line can be reached, and the active line
    /// selection and keyboard line cursor are cleared. The text is re-diffed against the old side
    /// using `options`.
    ///
    /// Returns `false` (leaving any active edit unchanged) when `file` cannot be edited: out of
    /// bounds, binary, deleted, old-side-only, or parsed from a patch without both whole texts.
    pub fn start_edit(&mut self, file: usize, line: u32, options: DiffOptions) -> bool {
        let Some(e) = self.files.get(file).and_then(|f| Editing::new(file, f, line, options, self.wrap)) else {
            return false;
        };
        let switched_from = self.edit.replace(e).map(|old| old.file).filter(|&old_f| old_f != file);
        self.edit_settled_rev = None;
        if let Some(old_f) = switched_from {
            self.refresh_file_width(old_f, false);
        }
        self.set_selection(None);
        self.cursor = None;
        self.cursor_before_drag = None;
        self.apply_edit_files(switched_from);
        true
    }

    /// Stop editing, keeping the edited new-side text and recomputed diff in place.
    pub fn stop_edit(&mut self) {
        if let Some(e) = self.edit.take() {
            self.refresh_file_width(e.file, false);
            self.rebuild();
            self.edit_settled_rev = Some(self.rev);
        }
    }

    /// Stop editing and revert the edited file's new side back to the text it had when editing
    /// started (or when [`DiffState::set_files`] last carried the edit across a matching reload).
    ///
    /// Returns `true` when an edit session was active and cancelled.
    pub fn cancel_edit(&mut self) -> bool {
        let Some(e) = self.edit.take() else {
            return false;
        };
        let f = e.file;
        let file = e.initial_diff();
        if f < self.files.len() {
            self.replace_file_diff(f, file, false);
        }
        self.rebuild();
        self.edit_settled_rev = Some(self.rev);
        true
    }

    /// Whether virtual-list row changes should land immediately without fading ghost rows:
    /// active throughout an edit session and on the commit that settles editing.
    pub(crate) fn instant_edit_rows(&self) -> bool {
        self.edit.is_some() || self.edit_settled_rev == Some(self.rev)
    }

    /// The index in [`DiffState::files`] of the file being edited in place, if any.
    pub fn editing(&self) -> Option<usize> {
        self.edit.as_ref().map(|e| e.file)
    }

    /// The full new-side text of the file being edited, with its original line endings and
    /// trailing newline state, ready to save.
    pub fn edit_text(&self) -> Option<String> {
        self.edit.as_ref().map(Editing::text)
    }

    /// The new-side line the inline edit caret is currently on.
    pub fn edit_line(&self) -> Option<LineRef> {
        self.edit.as_ref().map(|e| LineRef::new(Side::New, e.line))
    }

    /// The virtual row key of the line the caret is on while a file is edited (`"df{file}.edit"`).
    /// The key stays constant across line moves and hunk-kind changes so the field keeps focus.
    pub fn edit_key(&self) -> Option<String> {
        self.edit.as_ref().map(|e| edit_row_key(e.file))
    }

    /// Fallible mutable access to the active inline edit field, for [`rune::El::on_edit_opt`].
    /// Returns `None` once editing stops so stale events are dropped cleanly without panicking.
    pub(crate) fn edit_field_opt(&mut self) -> Option<&mut TextEdit> {
        self.edit.as_mut().map(|e| &mut e.field)
    }

    pub(crate) fn edit_field_ref(&self) -> Option<&TextEdit> {
        self.edit.as_ref().map(|e| &e.field)
    }

    /// Whether file `f`'s line `line` of `side` is the one the caret is on.
    pub(crate) fn edit_at(&self, f: usize, side: Side, line: Option<u32>) -> bool {
        self.edit.as_ref().is_some_and(|e| e.file == f && side == Side::New && line == Some(e.line))
    }

    /// Whether row `i` holds the line the caret is on.
    pub(crate) fn edit_row(&self, i: usize) -> bool {
        let Some(e) = &self.edit else { return false };
        self.rows.get(i).is_some_and(|&r| r.file() == e.file && self.row_line(r, Side::New) == Some(e.line))
    }

    /// Whether a click on file `f`'s new side places the caret: while any file is edited, any
    /// editable file (including the currently edited file even if temporarily emptied).
    pub(crate) fn edit_places(&self, f: usize) -> bool {
        let Some(e) = &self.edit else { return false };
        e.file == f || self.can_edit(f)
    }

    /// The field's text changed: returns the file being edited when that changed its text.
    pub(crate) fn edit_input(&mut self, tx: &mut Tx) -> Option<usize> {
        let changed = self.edit.as_mut().is_some_and(Editing::sync);
        if !changed {
            return None;
        }
        self.apply_edit();
        self.reveal_caret(tx);
        self.editing()
    }

    /// A key in the field, before the field takes it.
    pub(crate) fn edit_typed(&mut self, ev: &KeyEvent, tx: &mut Tx) -> Keyed {
        let Some(e) = self.edit.as_mut() else { return Keyed::Pass };
        let old_line = e.line;
        let k = e.key(ev);
        match k {
            Keyed::Changed => self.apply_edit(),
            Keyed::Moved => self.move_edit_key(old_line),
            _ => {}
        }
        if matches!(k, Keyed::Changed | Keyed::Moved) {
            self.reveal_caret(tx);
        }
        k
    }

    /// A paste into the field: true when the edit model took it (multi-line or tab paste).
    pub(crate) fn edit_paste(&mut self, text: &str, tx: &mut Tx) -> bool {
        if !self.edit.as_mut().is_some_and(|e| e.paste(text)) {
            return false;
        }
        self.apply_edit();
        self.reveal_caret(tx);
        true
    }

    /// A press on file `f`'s new line `line`, at raw UTF-8 byte offset `byte`: moves the caret
    /// there, switching the active edit session to `f` if it wasn't the one edited.
    pub(crate) fn edit_place_byte(&mut self, f: usize, line: u32, byte: usize) {
        let Some(options) = self.edit.as_ref().map(|e| e.options) else { return };
        if self.editing() != Some(f) && !self.start_edit(f, line, options) {
            return;
        }
        let Some(e) = self.edit.as_mut() else { return };
        let old_line = e.line;
        e.place_byte(line, byte);
        self.move_edit_key(old_line);
    }

    /// A press on file `f`'s new line `line`, `column` drawn columns into its code: moves the
    /// caret there, switching the active edit session to `f` if it wasn't the one edited.
    #[cfg(test)]
    pub(crate) fn edit_place(&mut self, f: usize, line: u32, column: f32) {
        let Some(options) = self.edit.as_ref().map(|e| e.options) else { return };
        if self.editing() != Some(f) && !self.start_edit(f, line, options) {
            return;
        }
        let Some(e) = self.edit.as_mut() else { return };
        let old_line = e.line;
        e.place(line, column);
        self.move_edit_key(old_line);
    }

    /// Re-diff the file being edited and splice its rows into the virtual row layout.
    fn apply_edit(&mut self) {
        self.apply_edit_files(None);
    }

    fn apply_edit_files(&mut self, prev: Option<usize>) {
        let Some(e) = &self.edit else { return };
        let f = e.file;
        let file = e.diff();
        self.replace_file_diff(f, file, true);
        match prev.filter(|&old_f| old_f != f) {
            Some(old_f) => self.rebuild_two_files(old_f, f),
            None => self.rebuild_file(f),
        }
    }

    fn replace_file_diff(&mut self, f: usize, file: FileDiff, keep_expanded: bool) {
        self.side_lines.replace_file(f, &file);
        self.hunks_ordered[f] = hunks_ordered(&file, &self.side_lines, f);
        self.gaps.replace_file(f, &file, None);
        self.monotonic[f] = is_file_monotonic(&file, &self.side_lines, f, &self.gaps[f]);
        self.digits[f] = digits(&file, None);
        self.sole_sides[f] = file.sole_side();
        self.ui[f] =
            FileUi { collapsed: false, folds: vec![GapFold::Folded { top: 0, bottom: 0 }; self.gaps[f].len()] };
        Rc::make_mut(&mut self.files)[f] = file;
        if keep_expanded {
            self.reveal_all(f);
        }
        self.chunks.borrow_mut().remove_file_side(f as u32, Side::New);
        self.refresh_file_width(f, keep_expanded);
    }

    /// Open every unchanged range of file `f`.
    pub(super) fn reveal_all(&mut self, f: usize) {
        self.ui[f].folds.fill(GapFold::Expanded);
    }

    fn reveal_caret(&self, tx: &mut Tx) {
        let Some(e) = &self.edit else { return };
        if let Some(r) = self.row_of_line(e.file, Side::New, e.line) {
            self.reveal_cursor(r as u32, tx);
        } else if let Some(key) = self.edit_key() {
            self.scroll_key_into_view(&key, tx);
        }
    }
}

/// The key of the row the caret is on, the same whichever line that is, so the field keeps its
/// focus as the caret moves and the line's kind changes under it.
pub(super) fn edit_row_key(file: usize) -> String {
    super::CompactDiffKey::edit(file).to_key_string()
}
