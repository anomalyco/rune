//! Line selection, drag tracking, and the side used to copy selected text.

use super::{CompactDiffKey, DiffLine, DiffMode, DiffState, LineRange, LineRef, Side};
use crate::line_selection::{Column, LineEvent, LineSelection};

impl DiffState {
    pub fn selection(&self) -> Option<LineRange> {
        self.lines.selected().map(LineRange::from)
    }

    /// Select `sel`, ending any press on the line numbers.
    pub fn set_selection(&mut self, sel: Option<LineRange>) {
        let _ = self.lines.step(LineEvent::Set(sel.map(LineRange::lines)), |_| None);
    }

    /// Whether [`DiffMode::Unified`] selects and copies removed and added lines together
    /// (`false` by default). Has no effect in [`DiffMode::Split`].
    pub fn select_both_sides(&self) -> bool {
        self.select_both_sides
    }

    /// Enable or disable selecting and copying removed and added lines together in
    /// [`DiffMode::Unified`].
    ///
    /// When `true` in unified mode, dragging across code keeps both removed and added lines in
    /// the same text-selection group, and [`Self::selected_text`] returns every selected line in
    /// display order (without line numbers or diff markers). [`DiffMode::Split`] is unchanged.
    pub fn set_select_both_sides(&mut self, on: bool) {
        if self.select_both_sides != on {
            self.select_both_sides = on;
            self.rev = self.rev.wrapping_add(1);
        }
    }

    pub(crate) fn selects_both_sides(&self) -> bool {
        self.select_both_sides && self.mode == DiffMode::Unified
    }

    /// The selected lines' text, one per line, without numbers or markers: what copying the
    /// selection gives.
    ///
    /// By default (and always in [`DiffMode::Split`]), returns only lines on the side the
    /// selection started on. When [`Self::select_both_sides`] is enabled in [`DiffMode::Unified`],
    /// returns every selected line (removed, added, and context) in display order.
    pub fn selected_text(&self) -> Option<String> {
        let sel = self.selection()?;
        let side = sel.start.side;
        let other = if side == Side::Old { Side::New } else { Side::Old };
        let both = self.selects_both_sides();
        let (a, b) = self.selected_rows(&sel)?;
        let mut out = Vec::new();
        for r in a..=b {
            let Some(&row) = self.rows.get(r as usize) else { continue };
            let line = self
                .row_line(row, side)
                .map(|n| (side, n))
                .or_else(|| both.then(|| self.row_line(row, other).map(|n| (other, n))).flatten());
            if let Some((s, n)) = line {
                out.push(self.side_line(sel.file, s, n).unwrap_or_default().to_owned());
            }
        }
        Some(out.join("\n"))
    }

    /// The selection's first and last rows.
    fn selected_rows(&self, sel: &LineRange) -> Option<(u32, u32)> {
        let a = self.row_of_line(sel.file, sel.start.side, sel.start.line)? as u32;
        let b = self.row_of_line(sel.file, sel.end.side, sel.end.line)? as u32;
        Some((a.min(b), a.max(b)))
    }

    /// Whether line `at` is in `sel`.
    pub(crate) fn contains(&self, sel: &LineRange, at: LineRef) -> bool {
        let Some((a, b)) = self.selected_rows(sel) else { return false };
        self.row_of_line(sel.file, at.side, at.line).is_some_and(|r| (a..=b).contains(&(r as u32)))
    }

    /// Whether row `r`'s line on `side` is selected.
    pub(crate) fn row_selected(&self, r: usize, side: Option<Side>) -> bool {
        let Some(sel) = self.selection() else { return false };
        let Some((a, b)) = self.selected_rows(&sel) else { return false };
        let Some(&row) = self.rows.get(r) else { return false };
        if !(a as usize..=b as usize).contains(&r) || row.file() != sel.file {
            return false;
        }
        side.is_none_or(|s| s == sel.start.side || s == sel.end.side)
    }

    /// A press on line `at`'s number: a new selection, or with `shift` one extended to it.
    /// Pressing the one selected line clears it on release, unless the press drags.
    pub(crate) fn press_line(&mut self, file: usize, at: LineRef, shift: bool) {
        self.cursor_before_drag = self.cursor;
        let point = DiffLine { file, at };
        let event = LineEvent::Press { at: point, column: Column::Numbers, shift };
        let mut lines = std::mem::take(&mut self.lines);
        let _ = lines.step(event, |p| self.row_of_line(p.file, p.at.side, p.at.line).map(|r| r as u32));
        self.lines = lines;
        if self.cursor_valid(point) {
            self.cursor = Some(point);
            self.cursor_side = at.side;
        }
    }
    /// The pointer, dragging from a line number, reached line `at`.
    pub(crate) fn drag_to(&mut self, file: usize, at: LineRef) {
        let point = DiffLine { file, at };
        let _ = self.lines.step(LineEvent::Move { at: point }, |_| None);
        if self.lines.tracking() && self.cursor_valid(point) {
            self.cursor = Some(point);
            self.cursor_side = at.side;
        }
    }

    /// The press on the line numbers ended: the selection it leaves.
    pub(crate) fn release_line(&mut self) -> Option<LineRange> {
        self.cursor_before_drag = None;
        let _ = self.lines.step(LineEvent::Release, |_| None);
        self.selection()
    }

    pub(crate) fn cancel_line(&mut self) {
        self.cursor = self.cursor_before_drag.take();
        if let Some(c) = self.cursor {
            self.cursor_side = c.at.side;
        }
        let _ = self.lines.step(LineEvent::Cancel, |_| None);
    }
    pub(crate) fn unselecting(&self) -> Option<LineRange> {
        if let LineSelection::Unselecting { line } = self.lines { Some(LineRange::from(line)) } else { None }
    }
    pub(crate) fn tap_code_line(&mut self, file: usize, at: LineRef) {
        let p = DiffLine { file, at };
        let _ = self.lines.step(LineEvent::Press { at: p, column: Column::Text, shift: false }, |_| None);
        let _ = self.lines.step(LineEvent::Release, |_| None);
        if self.cursor_valid(p) {
            (self.cursor, self.cursor_side) = (Some(p), at.side);
        }
    }

    pub(crate) fn copy_side(&self) -> Side {
        self.copy.side()
    }

    /// The pointer entered or left a line's text on `side`: text selection then copies that
    /// side. A held press keeps the cell it started in entered, so dragging across to the
    /// other side doesn't switch.
    /// Notes the pointer entering or leaving a line's code; returns whether that changed the
    /// side a selection copies, the only part the view reads. When `hold` is true, an active text
    /// selection keeps the current side fixed until a press starts on the other side.
    pub(crate) fn hover_text(&mut self, side: Side, cell: CompactDiffKey, inside: bool, hold: bool) -> bool {
        self.copy.step(side, cell, inside, hold) && !self.selects_both_sides()
    }

    /// Switches the side a text selection copies when a primary press starts on `side`; returns
    /// whether that changed the side.
    pub(crate) fn press_text(&mut self, side: Side) -> bool {
        self.copy.press(side) && !self.selects_both_sides()
    }
}
