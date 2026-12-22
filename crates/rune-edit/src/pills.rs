//! Atomic [`Mark::Pill`] queries, insertion, and caret/selection snapping on [`TextEdit`].

use super::*;

impl TextEdit {
    /// The [`Mark::Pill`]s in `self.text`, in order, with their byte ranges and ids.
    pub fn pills(&self) -> impl Iterator<Item = (Range<usize>, &str)> + '_ {
        let t = &self.text;
        self.marks.iter().filter_map(move |m| {
            let id = m.mark.pill_id()?;
            (m.start < m.end && m.end <= t.len() && t.is_char_boundary(m.start) && t.is_char_boundary(m.end) && !t.as_bytes()[m.start..m.end].contains(&b'\n'))
                .then(|| (m.range(), id))
        })
    }

    /// Replace the selection with `label` as one [`Mark::Pill`] carrying `id`, and put the
    /// caret after it: one undo step. Line breaks in `label` become spaces.
    ///
    /// Under a [`BudgetScope::AllEdits`] [`InputBudget`], the pill is atomic: if the sanitized
    /// `label` would exceed the budget, the call is rejected whole without mutating text,
    /// selections, carets, or undo/redo history. [`BudgetScope::UserInputOnly`] leaves this
    /// unrestricted.
    pub fn insert_pill(&mut self, id: impl Into<String>, label: &str) {
        let (a, b) = self.range();
        self.replace_with_pill(a..b, id, label);
    }

    /// Replace byte range `range` with `label` as one [`Mark::Pill`] carrying `id` (an `@query`
    /// the user typed, say), and put the caret after it: one undo step. The range grows to
    /// cover any pill it cuts into. Line breaks in `label` become spaces; an empty label or a
    /// secure field inserts nothing.
    ///
    /// Under a [`BudgetScope::AllEdits`] [`InputBudget`], the pill is atomic: if the sanitized
    /// `label` would exceed the budget after expanding `range` to cover intersected pills, the
    /// call is rejected whole without mutating text, selections, carets, or undo/redo history.
    /// [`BudgetScope::UserInputOnly`] leaves this unrestricted.
    #[inline]
    pub fn replace_with_pill(&mut self, range: Range<usize>, id: impl Into<String>, label: &str) {
        if self.secure || label.is_empty() {
            return;
        }
        self.replace_with_pill_inner(range, id.into(), label);
    }

    fn replace_with_pill_inner(&mut self, range: Range<usize>, id: String, label: &str) {
        // A replacement space is never longer than the char it replaces, so `label.len()` is
        // an exact or upper-bound capacity.
        let mut clean = String::with_capacity(label.len());
        let flat = |c: char| if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') { ' ' } else { c };
        clean.extend(label.chars().map(flat));
        let label = clean;
        if let Some(budget) = self.active_budget(EditOrigin::Programmatic) {
            let a = Self::clamp_char_boundary(&self.text, range.start.min(range.end));
            let b = Self::clamp_char_boundary(&self.text, range.end.max(range.start));
            let (a, b) = self.cover_pills_read_only(a, b);
            if !self.fits_all(budget, a, b, &label) {
                return;
            }
        }
        self.sync_invariants();
        // The pill replaces one range: extra carets would be left pointing into it.
        self.clear_extra_carets();
        self.break_history_group();
        let a = Self::clamp_char_boundary(&self.text, range.start.min(range.end));
        let b = Self::clamp_char_boundary(&self.text, range.end.max(range.start));
        let (a, b) = self.cover_pills(a, b);
        let before = self.ranged(a, b, EditKind::Other);
        self.typing = Typing::Inherited;
        self.apply_text_and_attr_replace((a, b), &label, &[], None, false);
        // Code blocks keep no inline marks: there the label stays plain text.
        self.marks.push(MarkRange { start: a, end: a + label.len(), mark: Mark::Pill(id) });
        self.normalize_marks();
        self.record_ranged_with_shifts(
            before,
            &label,
            EditKind::Other,
            &[crate::display_map::TransformShift { at: a, del: b - a, ins: label.len() }],
        );
    }

    /// Read-only equivalent of `cover_pills` after `normalize_marks`: clamps pill mark bounds to
    /// valid char boundaries in `self.text` and filters pills that normalization would drop
    /// (disallowed, empty, newline-spanning, on `Block::Code` lines, or overlapping an earlier
    /// pill) without mutating `self`.
    fn cover_pills_read_only(&self, a: usize, b: usize) -> (usize, usize) {
        if !self.marks.iter().any(|m| m.mark.is_pill())
            || !self.allows_mark(&Mark::Pill(String::new()))
        {
            return (a, b);
        }
        let strip_code =
            self.allows_block(Block::Code) && self.blocks.any(|blk| blk == Block::Code);
        let mut pills: Vec<(usize, usize)> = self
            .marks
            .iter()
            .filter(|m| m.mark.is_pill())
            .filter_map(|m| {
                let s = Self::clamp_char_boundary(&self.text, m.start);
                let e = Self::clamp_char_boundary(&self.text, m.end);
                (s < e && !self.text.as_bytes()[s..e].contains(&b'\n')).then_some((s, e))
            })
            .collect();
        if pills.is_empty() {
            return (a, b);
        }
        rune_core::sort::small_sort_unstable_by(&mut pills, |x, y| x < y);
        let bytes = self.text.as_bytes();
        let mut cur_byte = 0;
        let mut cur_line = 0;
        let mut end = 0;
        pills.retain(|&(s, e)| {
            if strip_code {
                cur_line += count_newlines(&bytes[cur_byte..s]);
                cur_byte = s;
                if self.blocks.get(cur_line) == Block::Code {
                    return false;
                }
            }
            if s >= end {
                end = e;
                true
            } else {
                false
            }
        });
        let out_of = |i: usize, forward: bool| {
            pills
                .iter()
                .find(|&&(s, e)| s < i && i < e)
                .map_or(i, |&(s, e)| if forward { e } else { s })
        };
        if a == b {
            let i = out_of(a, true);
            (i, i)
        } else {
            (out_of(a, false), out_of(b, true))
        }
    }

    /// The pill strictly containing byte `i` (`start < i < end`).
    pub(crate) fn pill_around(&self, i: usize) -> Option<(usize, usize)> {
        self.pills().find(|(r, _)| r.start < i && i < r.end).map(|(r, _)| (r.start, r.end))
    }

    /// Whether the half-open byte range `a..b` overlaps any valid [`Mark::Pill`].
    pub(crate) fn range_intersects_pill(&self, a: usize, b: usize) -> bool {
        a < b && self.pills().any(|(r, _)| r.start < b && a < r.end)
    }

    /// `i` moved out of any pill it lands inside, to its end when `forward`, else its start.
    pub(crate) fn out_of_pill(&self, i: usize, forward: bool) -> usize {
        self.pill_around(i).map_or(i, |(s, e)| if forward { e } else { s })
    }

    /// `a..b` grown to cover any pill either end cuts into; an empty range inside one moves
    /// to its end.
    pub(crate) fn cover_pills(&self, a: usize, b: usize) -> (usize, usize) {
        if a == b {
            let i = self.out_of_pill(a, true);
            return (i, i);
        }
        (self.out_of_pill(a, false), self.out_of_pill(b, true))
    }

    /// Keeps the caret off a pill's inside: a caret goes to the nearer edge, a selection grows
    /// to cover the pill.
    #[doc(hidden)]
    pub fn snap_to_pills(&mut self) {
        if !self.marks.iter().any(|m| m.mark.is_pill()) {
            return;
        }
        if self.anchor == self.focus {
            if let Some((s, e)) = self.pill_around(self.focus) {
                let to = if self.focus - s < e - self.focus { s } else { e };
                (self.anchor, self.focus) = (to, to);
            }
        } else {
            let forward = self.focus > self.anchor;
            self.anchor = self.out_of_pill(self.anchor, !forward);
            self.focus = self.out_of_pill(self.focus, forward);
        }
    }

    /// Return the current selection as plain text, replacing each wholly contained
    /// [`Mark::Pill`] with `pill_text(id)` when it returns `Some`, and keeping
    /// the pill's display label otherwise.
    ///
    /// Returns an empty string when the selection is empty or the field is secure. A pill only
    /// partially covered by the selection stays plain text, matching [`Self::selected_html`].
    ///
    /// ```
    /// # use rune_edit::TextEdit;
    /// let mut edit = TextEdit::new("See ").rich();
    /// edit.insert_pill("https://example.com/1", "Doc 1");
    /// edit.insert(" today");
    /// edit.set_selection(0, edit.text.len());
    /// let plain = edit.selected_with_pills(|id| Some(id.to_owned()));
    /// assert_eq!(plain, "See https://example.com/1 today");
    /// ```
    #[inline]
    pub fn selected_with_pills(&self, mut pill_text: impl FnMut(&str) -> Option<String>) -> String {
        self.selected_with_pills_dyn(&mut pill_text)
    }

    /// The body of [`Self::selected_with_pills`], compiled once instead of per closure type.
    fn selected_with_pills_dyn(&self, pill_text: &mut dyn FnMut(&str) -> Option<String>) -> String {
        let (a, b) = self.range();
        if a == b || self.secure {
            return String::new();
        }
        let mut out = String::with_capacity(b - a);
        let mut at = a;
        for (r, id) in self.pills() {
            if r.end <= a {
                continue;
            }
            if r.start >= b {
                break;
            }
            if r.start < at || r.end > b {
                continue;
            }
            out.push_str(&self.text[at..r.start]);
            match pill_text(id) {
                Some(replacement) => out.push_str(&replacement),
                None => out.push_str(&self.text[r.clone()]),
            }
            at = r.end;
        }
        out.push_str(&self.text[at..b]);
        out
    }
}
