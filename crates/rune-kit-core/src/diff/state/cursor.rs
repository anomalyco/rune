//! Keyboard line cursor navigation, range selection, and comment activation for [`DiffState`].

use rune::{Key, KeyEvent, Tx};

use super::{DiffLine, DiffMode, DiffState, LineRange, LineRef, Row};
use crate::diff::Side;

/// Fallback line count for `PageUp` / `PageDown` before a viewport frame reports visible rows.
const DEFAULT_PAGE_STEP: usize = 20;

/// Outcome returned by [`DiffState::handle_key`] when a key targets the diff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DiffAction {
    /// The key was not handled by the diff.
    Ignored,
    /// The key was handled internally (cursor move, scroll, or clipboard copy).
    Handled,
    /// The line selection changed (`Shift` movement, `Space` toggle, or `Escape` clear).
    Select(Option<LineRange>),
    /// The user activated commenting on the active line or selection (`Enter`).
    Comment(LineRange),
}

impl DiffState {
    /// Active keyboard line cursor, when one is set on a visible/expanded row.
    pub fn cursor(&self) -> Option<DiffLine> {
        self.cursor
    }

    /// Set or clear the keyboard line cursor. Clears to `None` when `cursor` is not present in
    /// any currently expanded row (or points at the hidden side of a single-column split file).
    pub fn set_cursor(&mut self, cursor: Option<DiffLine>) {
        match cursor {
            Some(c) if self.cursor_valid(c) => {
                self.cursor = Some(c);
                self.cursor_side = c.at.side;
            }
            _ => {
                self.cursor = None;
            }
        }
    }

    /// Element key/selector of the active cursor line's `listitem` node for
    /// [`rune::El::active_descendant`] (for example `"df0.n2"` in unified mode or `"df0.o2/new"`
    /// in split mode, inserting `"/line"` when the row carries rendered annotations).
    pub fn cursor_key(&self) -> Option<String> {
        let c = self.cursor?;
        let r = self.cursor_row()?;
        let key_buf = self.keys.get(r)?.format_buf();
        let key = key_buf.as_str();
        let row = *self.rows.get(r)?;
        let wrapped = self.has_annotation.get() && self.row_has_annotations(row);
        match (self.mode, wrapped) {
            (DiffMode::Unified, false) => Some(key.to_owned()),
            (DiffMode::Unified, true) => Some([key, "/line"].concat()),
            (DiffMode::Split, false) => Some([key, "/", side_key(c.at.side)].concat()),
            (DiffMode::Split, true) => Some([key, "/line/", side_key(c.at.side)].concat()),
        }
    }

    /// Handle a key for the diff and return the structured [`DiffAction`] so a caller can forward
    /// selection changes (`on_select`) and comment requests (`on_comment`) with any custom filter.
    ///
    /// Handled bindings (ignored while an editable text input, annotation widget, or unrelated
    /// control outside this diff has focus, except `Cmd/Ctrl+C` copy):
    ///
    /// - `Up` / `Down`: move the line cursor across lines, skipping headers, fold gaps, and notes,
    ///   clamping at the first and last line and scrolling to keep it in sight.
    /// - `Home` / `End`: jump to the first or last line of the diff.
    /// - `PageUp` / `PageDown`: move by a viewport's worth of lines (clamped at either end).
    /// - `Shift` with any of the above: extend the line selection from the anchor (starting a new
    ///   single-line selection when crossing into another file) and return [`DiffAction::Select`].
    /// - `Left` / `Right` (in [`DiffMode::Split`] only): switch between the old and new halves of
    ///   a two-sided row; returns [`DiffAction::Ignored`] when already on that side, on a
    ///   single-column file, or in unified mode so horizontal scrolling stays free.
    /// - `Space` (when focus is on the diff stop or unfocused, with a cursor): toggle single-line
    ///   selection on the cursor line and return [`DiffAction::Select`].
    /// - `Enter` (when focus is on the diff stop or unfocused, with a cursor): return
    ///   [`DiffAction::Comment`] for the current selection if it contains the cursor, else for the
    ///   cursor line alone.
    /// - `j` / `k`: next and previous hunk (also moving the cursor when one is active).
    /// - `]` / `[`: next and previous file (also moving the cursor when one is active).
    /// - `Escape`: clear the active line selection and return [`DiffAction::Select`] with `None`.
    /// - `Cmd/Ctrl+C` (or `Ctrl+Insert` off macOS): copy [`DiffState::selected_text`], unless a
    ///   selectable text selection is active (in which case it returns [`DiffAction::Ignored`] so
    ///   the runtime copies the selected text).
    pub fn handle_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> DiffAction {
        let ext_mod = { let ms = tx.key_modifier_state(); ms.hyper() || ms.xkb_meta() };
        if ev.is_command('c') || (!ext_mod && ev.edit_command_on(tx.key_platform()) == Some('c')) {
            if has_text_selection(tx) {
                return DiffAction::Ignored;
            }
            return match self.selected_text() {
                Some(text) => {
                    tx.copy(text);
                    DiffAction::Handled
                }
                None => DiffAction::Ignored,
            };
        }
        if !self.allows_key(tx) || ev.mods.cmd || ev.mods.ctrl || ev.mods.alt {
            return DiffAction::Ignored;
        }
        let shift = ev.mods.shift;
        match &ev.key {
            Key::Down => self.move_cursor_by(1, shift, tx),
            Key::Up => self.move_cursor_by(-1, shift, tx),
            Key::PageDown => self.move_cursor_by(self.page_step() as isize, shift, tx),
            Key::PageUp => self.move_cursor_by(-(self.page_step() as isize), shift, tx),
            Key::Home => self.move_cursor_edge(true, shift, tx),
            Key::End => self.move_cursor_edge(false, shift, tx),
            Key::Left if !shift => self.switch_split_side(Side::Old),
            Key::Right if !shift => self.switch_split_side(Side::New),
            Key::Text(t) if !shift => match t.as_str() {
                "j" => self.jump_hunk(true, tx),
                "k" => self.jump_hunk(false, tx),
                "]" => self.jump_file(true, tx),
                "[" => self.jump_file(false, tx),
                " " if self.allows_activate_key(tx) => self.toggle_cursor_selection(tx),
                _ => DiffAction::Ignored,
            },
            Key::Enter if !shift && self.allows_activate_key(tx) => match self.cursor {
                Some(c) => DiffAction::Comment(self.comment_range_for(c.file, c.at)),
                None => DiffAction::Ignored,
            },
            Key::Escape if !shift && self.selection().is_some() => {
                self.set_selection(None);
                DiffAction::Select(None)
            }
            _ => DiffAction::Ignored,
        }
    }

    /// Whether `Enter` / `Space` may activate the active cursor line (avoids stealing activation
    /// keys from focusable child chrome inside the diff root).
    fn allows_activate_key(&self, tx: &Tx) -> bool {
        tx.focused().is_none() || tx.key_on_focused()
    }

    pub(crate) fn set_has_annotation(&self, has: bool) {
        self.has_annotation.set(has);
    }

    pub(crate) fn cursor_row(&self) -> Option<usize> {
        let c = self.cursor?;
        self.row_of_line(c.file, c.at.side, c.at.line)
    }

    /// Which side holds the active cursor on virtual row `r`, if any.
    pub(crate) fn row_cursor(&self, r: usize) -> Option<Side> {
        let c = self.cursor?;
        (self.cursor_row()? == r).then_some(c.at.side)
    }

    pub(super) fn cursor_valid(&self, c: DiffLine) -> bool {
        if self.row_of_line(c.file, c.at.side, c.at.line).is_none() {
            return false;
        }
        !(self.mode == DiffMode::Split && self.single_column(c.file).is_some_and(|sole| c.at.side != sole))
    }

    pub(super) fn prune_cursor(&mut self) {
        if let Some(c) = self.cursor
            && !self.cursor_valid(c)
        {
            self.cursor = None;
        }
    }

    fn is_line_row(&self, r: usize) -> bool {
        matches!(self.rows.get(r), Some(Row::Ctx { .. } | Row::Line { .. } | Row::Pair { .. }))
    }

    fn row_cursor_line(&self, r: usize, preferred: Side) -> Option<DiffLine> {
        let row = *self.rows.get(r)?;
        if !self.is_line_row(r) {
            return None;
        }
        let file = row.file();
        let pick = |side: Side| self.row_line(row, side).map(|line| DiffLine { file, at: LineRef::new(side, line) });
        if self.mode == DiffMode::Split {
            if let Some(sole) = self.single_column(file) {
                return pick(sole);
            }
            let other = if preferred == Side::Old { Side::New } else { Side::Old };
            pick(preferred).or_else(|| pick(other))
        } else {
            pick(Side::New).or_else(|| pick(Side::Old))
        }
    }

    fn first_line_row(&self, from: usize) -> Option<usize> {
        (from.min(self.rows.len())..self.rows.len()).find(|&r| self.is_line_row(r))
    }

    fn last_line_row(&self, up_to: usize) -> Option<usize> {
        if self.rows.is_empty() {
            return None;
        }
        let end = up_to.min(self.rows.len() - 1);
        (0..=end).rfind(|&r| self.is_line_row(r))
    }

    fn step_line_row(&self, from: usize, delta: isize) -> Option<usize> {
        if self.rows.is_empty() {
            return None;
        }
        let mut cur = from.min(self.rows.len() - 1);
        let mut last = self.is_line_row(cur).then_some(cur);
        let steps = delta.unsigned_abs();
        let mut moved = 0usize;
        if delta > 0 {
            while cur + 1 < self.rows.len() && moved < steps {
                cur += 1;
                if self.is_line_row(cur) {
                    last = Some(cur);
                    moved += 1;
                }
            }
        } else if delta < 0 {
            while cur > 0 && moved < steps {
                cur -= 1;
                if self.is_line_row(cur) {
                    last = Some(cur);
                    moved += 1;
                }
            }
        }
        last
    }

    fn page_step(&self) -> usize {
        if self.visible_rows.is_empty() {
            return DEFAULT_PAGE_STEP;
        }
        let end = self.visible_rows.end.min(self.rows.len());
        let start = self.visible_rows.start.min(end);
        let lines = (start..end).filter(|&r| self.is_line_row(r)).count();
        lines.saturating_sub(1).max(1)
    }

    fn move_cursor_by(&mut self, delta: isize, extend: bool, tx: &mut Tx) -> DiffAction {
        let prev = self.cursor;
        let target = match self.cursor_row() {
            Some(r) => self.step_line_row(r, delta),
            None => {
                let pos = self.position() as usize;
                if delta >= 0 {
                    self.first_line_row(pos).or_else(|| self.first_line_row(0))
                } else {
                    self.last_line_row(pos).or_else(|| self.first_line_row(0))
                }
            }
        };
        let Some(r) = target else { return DiffAction::Ignored };
        self.apply_cursor_move(r, prev, extend, tx)
    }

    fn move_cursor_edge(&mut self, first: bool, extend: bool, tx: &mut Tx) -> DiffAction {
        let prev = self.cursor;
        let target = if first { self.first_line_row(0) } else { self.last_line_row(self.rows.len().saturating_sub(1)) };
        let Some(r) = target else { return DiffAction::Ignored };
        self.apply_cursor_move(r, prev, extend, tx)
    }

    fn apply_cursor_move(
        &mut self,
        target_row: usize,
        prev: Option<DiffLine>,
        extend: bool,
        tx: &mut Tx,
    ) -> DiffAction {
        let Some(next) = self.row_cursor_line(target_row, self.cursor_side) else {
            return DiffAction::Ignored;
        };
        self.cursor = Some(next);
        if self.visible_rows.is_empty() {
            self.visible = next.file;
        }
        self.nav = Some(target_row as u32);
        self.reveal_cursor(target_row as u32, tx);
        if !extend {
            return DiffAction::Handled;
        }
        if has_text_selection(tx) {
            tx.clear_text_selection();
        }
        let before = self.selection();
        let new_sel = match (before, prev) {
            (Some(sel), Some(p)) if sel.file == next.file && p.file == next.file && sel.end == p.at => {
                LineRange { file: next.file, start: sel.start, end: next.at }
            }
            (_, Some(p)) if p.file == next.file => LineRange { file: next.file, start: p.at, end: next.at },
            _ => LineRange::line(next.file, next.at),
        };
        self.set_selection(Some(new_sel));
        if before != Some(new_sel) { DiffAction::Select(Some(new_sel)) } else { DiffAction::Handled }
    }

    fn switch_split_side(&mut self, side: Side) -> DiffAction {
        if self.mode != DiffMode::Split {
            return DiffAction::Ignored;
        }
        let Some(c) = self.cursor else { return DiffAction::Ignored };
        if c.at.side == side || self.single_column(c.file).is_some() {
            return DiffAction::Ignored;
        }
        let Some(r) = self.cursor_row() else { return DiffAction::Ignored };
        let Some(line) = self.row_line(self.rows[r], side) else {
            return DiffAction::Ignored;
        };
        self.cursor = Some(DiffLine { file: c.file, at: LineRef::new(side, line) });
        self.cursor_side = side;
        DiffAction::Handled
    }

    fn toggle_cursor_selection(&mut self, tx: &mut Tx) -> DiffAction {
        let Some(c) = self.cursor else { return DiffAction::Ignored };
        let single = LineRange::line(c.file, c.at);
        let next = (self.selection() != Some(single)).then_some(single);
        if next.is_some() && has_text_selection(tx) {
            tx.clear_text_selection();
        }
        self.set_selection(next);
        DiffAction::Select(next)
    }

    fn jump_hunk(&mut self, forward: bool, tx: &mut Tx) -> DiffAction {
        if !self.next_hunk(forward, tx) {
            return DiffAction::Ignored;
        }
        if self.cursor.is_some()
            && let Some(nav) = self.nav
            && let Some(r) = self.first_line_row(nav as usize)
            && let Some(next) = self.row_cursor_line(r, self.cursor_side)
        {
            self.cursor = Some(next);
        }
        DiffAction::Handled
    }

    fn jump_file(&mut self, forward: bool, tx: &mut Tx) -> DiffAction {
        if !self.next_file(forward, tx) {
            return DiffAction::Ignored;
        }
        if self.cursor.is_some()
            && let Some(nav) = self.nav
            && let Some(r) = self.first_line_row(nav as usize)
            && self.rows[r].file() == self.visible
            && let Some(next) = self.row_cursor_line(r, self.cursor_side)
        {
            self.cursor = Some(next);
        }
        DiffAction::Handled
    }

    pub(crate) fn comment_range_for(&self, file: usize, at: LineRef) -> LineRange {
        match self.selection() {
            Some(sel) if sel.file == file && self.contains(&sel, at) => sel,
            _ => LineRange::line(file, at),
        }
    }
}

fn has_text_selection(tx: &Tx) -> bool {
    tx.virtual_document_selection().is_some() || tx.text_selection().is_some()
}

fn side_key(side: Side) -> &'static str {
    if side == Side::Old { "old" } else { "new" }
}
