//! Scrolling, viewport tracking, sticky file headers, hunk/file navigation, and key bindings.

use rune::{KeyEvent, Tx};

use super::{DiffAction, DiffState, Expand, GAP_H, HEADER_H, LINE_H, LineRef, NOTE_H, Row};
use crate::diff::Side;

impl DiffState {
    pub fn visible_file(&self) -> usize {
        self.visible
    }

    /// Scroll `file`'s header to the top.
    pub fn scroll_to_file(&mut self, file: usize, tx: &mut Tx) {
        if self.only.is_some_and(|o| o != file) {
            return;
        }
        let Some(&r) = self.file_rows.get(file).filter(|&&r| (r as usize) < self.rows.len()) else { return };
        self.reveal_at_top(r, tx);
        self.visible = file;
        self.nav = Some(r);
    }

    /// Scroll to `file`'s line `at`, opening the range it's in if it's hidden, and put it
    /// below the header.
    pub fn scroll_to_line(&mut self, file: usize, at: LineRef, tx: &mut Tx) {
        if self.only.is_some_and(|o| o != file) {
            return;
        }
        if self.collapsed(file) {
            self.set_collapsed(file, false);
        }
        if self.row_of_line(file, at.side, at.line).is_none() {
            let gap = self.gaps.get(file).and_then(|g| {
                g.iter().position(|g| {
                    let first = if at.side == Side::Old { g.old } else { g.new };
                    at.line >= first && g.len.is_none_or(|n| u64::from(at.line) < u64::from(first) + u64::from(n))
                })
            });
            if let Some(gap) = gap {
                self.expand(file, gap, Expand::All);
            }
        }
        let Some(r) = self.row_of_line(file, at.side, at.line).map(|r| r as u32) else { return };
        self.reveal_below_header(r, tx);
        self.visible = file;
        self.nav = Some(r);
    }

    /// Bring the next (or previous) hunk to just below the sticky header.
    pub fn next_hunk(&mut self, forward: bool, tx: &mut Tx) -> bool {
        let from = self.position();
        let target = if forward {
            self.hunk_rows.iter().copied().find(|&r| r > from)
        } else {
            self.hunk_rows.iter().rev().copied().find(|&r| r < from)
        };
        let Some(r) = target else { return false };
        let Some(&row) = self.rows.get(r as usize) else { return false };
        self.reveal_below_header(r, tx);
        self.visible = row.file();
        self.nav = Some(r);
        true
    }

    /// Scroll to the next (or previous) file's header.
    pub fn next_file(&mut self, forward: bool, tx: &mut Tx) -> bool {
        if self.only.is_some() {
            return false;
        }
        let Some(&row) = self.rows.get(self.position() as usize) else { return false };
        let at = row.file();
        let target = if forward { at + 1 } else { at.wrapping_sub(1) };
        let Some(f) = (target < self.files.len()).then_some(target) else { return false };
        self.scroll_to_file(f, tx);
        true
    }

    /// The row under the sticky header: where navigation last put it, unless the list has
    /// scrolled away since.
    pub(super) fn position(&self) -> u32 {
        let top = self.row_below_header();
        match (self.nav, top) {
            (Some(n), Some(t)) if t.abs_diff(n) <= 3 => n,
            (_, Some(t)) => t,
            (Some(n), None) => n,
            (None, None) => 0,
        }
    }

    pub(super) fn row_below_header(&self) -> Option<u32> {
        if self.visible_rows.is_empty() {
            return None;
        }
        let mut r = self.visible_rows.start;
        if self.sticky().is_some() {
            let mut room = 0.0;
            while r + 1 < self.rows.len() && room < self.header_h() {
                room += self.estimate(r);
                r += 1;
            }
        }
        Some(r as u32)
    }

    /// Handle a key for the diff: `Up`/`Down`/`Home`/`End`/`PageUp`/`PageDown` move the line
    /// cursor (with `Shift` extending the selection), `Left`/`Right` switch sides in split mode,
    /// `Space` toggles selection on the cursor line, `j`/`k` jump hunks, `]`/`[` jump files,
    /// `Escape` clears the line selection, and `Cmd/Ctrl+C` copies it (yielding to any active
    /// selectable text selection). Call it from the app's
    /// window `on_key` or from an element's `on_key` wrapping [`DiffView`](crate::diff::DiffView);
    /// it returns whether it took the key.
    ///
    /// Use [`DiffState::handle_key`] (or [`DiffView::focusable`](crate::diff::DiffView::focusable))
    /// when the caller also needs `on_select` notifications or `Enter` comment activation; `key`
    /// leaves `Enter` unhandled (`false`) because it has no comment callback.
    ///
    /// Navigation and `Escape` are ignored while an editable text field has focus, while focus
    /// sits inside an annotation widget, or when an unrelated control outside this diff has focus.
    pub fn key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        matches!(self.handle_key(ev, tx), DiffAction::Handled | DiffAction::Select(_))
    }

    pub(super) fn allows_key(&self, tx: &Tx) -> bool {
        if tx.text_focused() {
            return false;
        }
        if tx.focused().is_none() || tx.key_on_focused() {
            return true;
        }
        let scope = self.view_scope.borrow();
        if scope.root.is_empty() || !tx.focus_within(&scope.root) {
            return false;
        }
        self.annotations.is_empty() || !self.focus_in_annotation(tx, &scope.rows)
    }

    fn focus_in_annotation(&self, tx: &Tx, rows_prefix: &str) -> bool {
        let mut selector = String::new();
        for &(file, side, line) in self.by_line.keys() {
            let Some(row) = self.row_of_line(file as usize, side, line) else { continue };
            let Some(&row_key) = self.keys.get(row) else { continue };
            let key_buf = row_key.format_buf();
            selector.clear();
            selector.push_str(rows_prefix);
            selector.push('/');
            selector.push_str(key_buf.as_str());
            selector.push_str("/notes");
            if tx.focus_within(&selector) {
                return true;
            }
        }
        false
    }

    /// The scroll viewport's rect.
    pub(crate) fn set_viewport(&self, r: [f32; 4]) {
        self.view_w.set(if r[2].is_finite() && r[2] > 0.0 { r[2] } else { 0.0 });
    }

    /// The height the view draws a code line at, so row estimates match what it lays out.
    pub(crate) fn set_line_height(&self, h: f32) {
        self.line_h.set(if h.is_finite() && h > 0.0 { h } else { LINE_H });
    }

    /// Explicit file header band height from the view, or `None` to use `HEADER_H * text_scale`.
    pub(crate) fn set_header_height(&self, h: Option<f32>) {
        self.header_h.set(h.and_then(|v| v.is_finite().then_some(if v > 0.0 { v } else { 0.0 })));
    }

    pub(crate) fn set_sticky_enabled(&self, enabled: bool) {
        self.sticky_enabled.set(enabled);
    }

    pub(crate) fn set_text_scale(&self, s: f32) {
        self.text_scale.set(if s.is_finite() && s > 0.0 { s } else { 1.0 });
    }

    pub(crate) fn set_view_scope(&self, root: &str, rows_parent: &str) {
        let mut scope = self.view_scope.borrow_mut();
        if scope.root != root {
            scope.root.clear();
            scope.root.push_str(root);
        }
        let want_rows_len = rows_parent.len() + "/rows".len();
        if scope.rows.len() != want_rows_len || !scope.rows.starts_with(rows_parent) || !scope.rows.ends_with("/rows") {
            scope.rows.clear();
            scope.rows.reserve(want_rows_len);
            scope.rows.push_str(rows_parent);
            scope.rows.push_str("/rows");
        }
    }

    pub(crate) fn header_h(&self) -> f32 {
        self.header_h.get().unwrap_or_else(|| HEADER_H * self.text_scale.get())
    }

    pub(crate) fn view_width(&self) -> f32 {
        self.view_w.get()
    }

    /// The virtual list's visible row range changed to `rows`: returns `(reported_file, sticky_changed)`.
    pub(crate) fn set_visible_rows(&mut self, rows: std::ops::Range<usize>) -> (Option<usize>, bool) {
        let before_sticky = self.sticky();
        self.visible_rows = rows;
        let reported = if !self.visible_rows.is_empty()
            && !self.files.is_empty()
            && let Some(&r) = self.rows.get(self.visible_rows.start)
        {
            self.visible = r.file();
            (self.reported != Some(self.visible)).then(|| {
                self.reported = Some(self.visible);
                self.visible
            })
        } else {
            None
        };
        (reported, self.sticky() != before_sticky)
    }

    /// The row reached by moving `y` points vertically from the top of row `from`.
    pub(crate) fn row_from(&self, from: u32, mut y: f32) -> Option<u32> {
        if y.is_nan() {
            return None;
        }
        let last = self.rows.len().checked_sub(1)?;
        let mut r = usize::try_from(from).ok()?.min(last);
        if y == f32::NEG_INFINITY {
            return Some(0);
        }
        if y == f32::INFINITY {
            return Some(last as u32);
        }
        // Hidden file headers (`header_height(0.0)`) intentionally have zero height and consume
        // zero vertical distance; non-finite, negative, or zero non-header estimates break
        // immediately so malformed scales cannot poison `y` into a runaway scan.
        let traversable = |row: usize, h: f32| {
            h.is_finite() && (h > 0.0 || (h == 0.0 && matches!(self.rows[row], Row::File(_))))
        };
        while y < 0.0 && r > 0 {
            let prev = r - 1;
            let h = self.estimate(prev);
            if !traversable(prev, h) {
                break;
            }
            r = prev;
            y += h;
        }
        while r < last {
            let h = self.estimate(r);
            if !traversable(r, h) || y < h {
                break;
            }
            y -= h;
            r += 1;
        }
        Some(r as u32)
    }

    /// The visible file's header has scrolled above the viewport's top, so a copy of it sticks
    /// there.
    pub(crate) fn sticky(&self) -> Option<usize> {
        if !self.sticky_enabled.get() || self.files.is_empty() || self.visible_rows.is_empty() || self.header_h() <= 0.0
        {
            return None;
        }
        let f = self.visible;
        if self.only.is_some_and(|o| o != f) {
            return None;
        }
        let header = *self.file_rows.get(f)? as usize;
        (self.visible_rows.start > header).then_some(f)
    }

    /// Keep cursor row `r` inside the viewport and clear of any sticky file header.
    pub(super) fn reveal_cursor(&self, r: u32, tx: &mut Tx) {
        let Some(&key) = self.keys.get(r as usize) else { return };
        if self.visible_rows.is_empty() {
            self.scroll_key_into_view(key.format_buf().as_str(), tx);
            return;
        }
        if self.row_below_header().is_some_and(|top| r < top) {
            self.reveal_below_header(r, tx);
        } else if (r as usize).saturating_add(1) >= self.visible_rows.end {
            self.scroll_key_into_view(key.format_buf().as_str(), tx);
        }
    }

    pub(super) fn scroll_key_into_view(&self, key: &str, tx: &mut Tx) {
        let root = &self.view_scope.borrow().root;
        if root.is_empty() {
            tx.scroll_into_view(key.to_owned());
        } else {
            tx.scroll_into_view_in(root.clone(), key.to_owned());
        }
    }

    /// Scroll so row `r` is at the top: to the end first, so the reveal comes from below.
    fn reveal_at_top(&self, r: u32, tx: &mut Tx) {
        let Some(&key) = self.keys.get(r as usize) else { return };
        if let Some(&last) = self.keys.last() {
            self.scroll_key_into_view(last.format_buf().as_str(), tx);
        }
        self.scroll_key_into_view(key.format_buf().as_str(), tx);
    }

    /// Scroll so row `r` sits just below the sticky header: the row a header's height above
    /// it goes to the top.
    pub(super) fn reveal_below_header(&self, r: u32, tx: &mut Tx) {
        let mut top = r as usize;
        if top >= self.rows.len() {
            return;
        }
        if self.sticky_enabled.get() {
            let mut room = 0.0;
            while top > 0 && room < self.header_h() {
                if matches!(self.rows[top], Row::File(_)) {
                    break;
                }
                top -= 1;
                room += self.estimate(top);
            }
        }
        self.reveal_at_top(top as u32, tx);
    }

    fn estimate(&self, r: usize) -> f32 {
        match self.rows[r] {
            Row::File(_) => self.header_h(),
            Row::Note(_) => NOTE_H * self.text_scale.get(),
            Row::Gap { .. } => GAP_H * self.text_scale.get(),
            _ => self.line_h.get(),
        }
    }
}
