//! Multi-caret / multi-cursor editing owned by [`TextEdit`].
//!
//! Primary selection stays in [`TextEdit::anchor`] / [`TextEdit::focus`]; extra carets live in a
//! private `Vec` (zero allocation when single-caret). Overlapping or colliding carets merge
//! deterministically, keeping the primary caret primary and secondary carets sorted and disjoint.

use parley::Layout;
use rune_text::{Ink, TextFlow};
use unicode_segmentation::UnicodeSegmentation;

use super::*;

/// One caret or selection in a [`TextEdit`]: byte offsets `(anchor, focus)` on char boundaries
/// of [`TextEdit::text`]. When `anchor == focus` it is a collapsed caret.
///
/// ```
/// use rune_edit::Caret;
///
/// let c = Caret::caret(4);
/// assert!(c.is_empty());
/// assert_eq!(c.range(), (4, 4));
///
/// let sel = Caret::selection(8, 2);
/// assert!(!sel.is_empty());
/// assert_eq!(sel.range(), (2, 8));
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Caret {
    pub anchor: usize,
    pub focus: usize,
}

impl Caret {
    /// A collapsed caret at byte offset `at`.
    #[allow(clippy::self_named_constructors)]
    pub const fn caret(at: usize) -> Self {
        Self { anchor: at, focus: at }
    }

    /// A selection from `anchor` to `focus`.
    pub const fn selection(anchor: usize, focus: usize) -> Self {
        Self { anchor, focus }
    }

    /// Ordered byte range `(start, end)` with `start <= end`.
    pub const fn range(self) -> (usize, usize) {
        if self.anchor <= self.focus {
            (self.anchor, self.focus)
        } else {
            (self.focus, self.anchor)
        }
    }

    /// True when `anchor == focus` (no text selected).
    pub const fn is_empty(self) -> bool {
        self.anchor == self.focus
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct SecondaryCaret {
    pub(super) anchor: usize,
    pub(super) focus: usize,
    pub(super) column: Column,
    pub(super) affinity: parley::Affinity,
}

impl SecondaryCaret {
    pub(super) fn new(anchor: usize, focus: usize) -> Self {
        Self { anchor, focus, column: Column::Free, affinity: parley::Affinity::Downstream }
    }

    pub(super) fn range(&self) -> (usize, usize) {
        (self.anchor.min(self.focus), self.anchor.max(self.focus))
    }

    pub(super) fn as_caret(&self) -> Caret {
        Caret { anchor: self.anchor, focus: self.focus }
    }
}

struct Entry {
    order: usize,
    primary: bool,
    anchor: usize,
    focus: usize,
    column: Column,
    affinity: parley::Affinity,
}

impl Entry {
    fn range(&self) -> (usize, usize) {
        (self.anchor.min(self.focus), self.anchor.max(self.focus))
    }
}

/// Whether two ascending-sorted ranges `(a1, b1)` and `(a2, b2)` (`a1 <= a2`) overlap or
/// collide; abutting non-empty selections stay distinct.
fn ranges_overlap((a1, b1): (usize, usize), (a2, b2): (usize, usize)) -> bool {
    if a1 == b1 && a2 == b2 {
        a1 == a2
    } else if a1 < b1 && a2 < b2 {
        a2 < b1
    } else {
        a2 <= b1
    }
}

impl TextEdit {
    /// All active carets/selections: the primary caret (`anchor` / `focus`) first, followed by
    /// any secondary carets in document order.
    ///
    /// ```
    /// use rune_edit::{Caret, TextEdit};
    ///
    /// let mut edit = TextEdit::new("one\ntwo");
    /// edit.set_caret(0);
    /// assert!(edit.add_caret(4));
    /// assert_eq!(edit.carets(), vec![Caret::caret(0), Caret::caret(4)]);
    /// ```
    pub fn carets(&self) -> Vec<Caret> {
        let mut out = Vec::with_capacity(1 + self.secondary.len());
        let (a, b) = self.range();
        let primary = if self.anchor <= self.focus { Caret::selection(a, b) } else { Caret::selection(b, a) };
        out.push(primary);
        for c in &self.secondary {
            let ca = Self::clamp_char_boundary(&self.text, c.anchor);
            let cf = Self::clamp_char_boundary(&self.text, c.focus);
            out.push(Caret::selection(ca, cf));
        }
        out
    }

    /// Secondary carets (excluding primary) as `(anchor, focus, affinity)`, for painting and
    /// layout queries. Empty in single-caret mode.
    #[doc(hidden)]
    pub fn secondary_carets(&self) -> impl Iterator<Item = (usize, usize, parley::Affinity)> + '_ {
        self.secondary.iter().map(|c| (
            Self::clamp_char_boundary(&self.text, c.anchor),
            Self::clamp_char_boundary(&self.text, c.focus),
            c.affinity,
        ))
    }

    /// Secondary carets as raw `(anchor, focus)` pairs for change detection and undo snapshots.
    pub(crate) fn secondary_pairs(&self) -> Vec<(usize, usize)> {
        self.secondary.iter().map(|c| (c.anchor, c.focus)).collect()
    }

    /// Whether this field currently has more than one caret.
    pub fn has_extra_carets(&self) -> bool {
        !self.secondary.is_empty()
    }

    /// Whether any active caret (primary or secondary) has a non-empty selection.
    #[doc(hidden)]
    pub fn has_any_selection(&self) -> bool {
        let (a, b) = self.range();
        if a != b {
            return true;
        }
        self.secondary.iter().any(|c| c.anchor != c.focus)
    }

    /// Selected text across all active carets. For a single caret this equals
    /// [`Self::selected`]; for multiple carets it joins every non-empty selection in document
    /// order with `"\n"`.
    pub fn selected_all(&self) -> String {
        if self.secure {
            return String::new();
        }
        if self.secondary.is_empty() {
            return self.selected().to_owned();
        }
        let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(1 + self.secondary.len());
        let (pa, pb) = self.range();
        if pa < pb {
            ranges.push((pa, pb));
        }
        for c in &self.secondary {
            let a = Self::clamp_char_boundary(&self.text, c.anchor.min(c.focus));
            let b = Self::clamp_char_boundary(&self.text, c.anchor.max(c.focus));
            if a < b {
                ranges.push((a, b));
            }
        }
        ranges.sort_unstable();
        let joined =
            ranges.iter().map(|&(a, b)| b - a).sum::<usize>() + ranges.len().saturating_sub(1);
        let mut out = String::with_capacity(joined);
        for (idx, (a, b)) in ranges.into_iter().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            out.push_str(&self.text[a..b]);
        }
        out
    }

    /// Add a collapsed secondary caret at `byte` (clamped to a char boundary and snapped out of
    /// pills). Overlapping or duplicate carets merge automatically. No-op on [`secure`](Self::secure)
    /// fields. Returns `true` if the caret set changed.
    pub fn add_caret(&mut self, byte: usize) -> bool {
        self.add_selection(byte, byte)
    }

    /// Add a secondary selection `(anchor, focus)` (clamped to char boundaries and snapped out of
    /// pills). Overlapping carets merge automatically. No-op on [`secure`](Self::secure) fields.
    /// Returns `true` if the caret set changed.
    pub fn add_selection(&mut self, anchor: usize, focus: usize) -> bool {
        if self.secure {
            return false;
        }
        self.sync_invariants();
        let before = self.carets();
        let a = Self::clamp_char_boundary(&self.text, anchor);
        let f = Self::clamp_char_boundary(&self.text, focus);
        self.secondary.push(SecondaryCaret::new(a, f));
        self.normalize_carets();
        self.typing = Typing::Inherited;
        self.carets() != before
    }

    /// Replace the primary and secondary carets at once, clamping to char boundaries and merging
    /// overlaps. On [`secure`](Self::secure) fields, secondary carets are ignored.
    pub fn set_carets(&mut self, primary: Caret, secondary: impl IntoIterator<Item = Caret>) {
        self.anchor = Self::clamp_char_boundary(&self.text, primary.anchor);
        self.focus = Self::clamp_char_boundary(&self.text, primary.focus);
        self.secondary.clear();
        if !self.secure {
            for c in secondary {
                let a = Self::clamp_char_boundary(&self.text, c.anchor);
                let f = Self::clamp_char_boundary(&self.text, c.focus);
                self.secondary.push(SecondaryCaret::new(a, f));
            }
        }
        self.typing = Typing::Inherited;
        self.column = Column::Free;
        self.affinity = parley::Affinity::Downstream;
        self.normalize_carets();
        self.composition.forget_display_map_if_stale(self.text.len(), self.range());
    }

    /// Drop all secondary carets, keeping only the primary `anchor` / `focus`. Returns `true` if
    /// any extra carets were removed.
    pub fn clear_extra_carets(&mut self) -> bool {
        if self.secondary.is_empty() {
            return false;
        }
        self.secondary.clear();
        true
    }

    /// Add a caret one line above the topmost active caret, preserving visual column when
    /// `layout` is provided (or character column per `\n` line when `layout` is `None`).
    /// Returns `true` if a new caret was added.
    pub fn add_caret_above(&mut self, layout: Option<&Layout<Ink>>) -> bool {
        self.add_caret_vertical(layout.map(TextFlow::Single), false)
    }

    /// Add a caret one line below the bottommost active caret, preserving visual column when
    /// `layout` is provided (or character column per `\n` line when `layout` is `None`).
    /// Returns `true` if a new caret was added.
    pub fn add_caret_below(&mut self, layout: Option<&Layout<Ink>>) -> bool {
        self.add_caret_vertical(layout.map(TextFlow::Single), true)
    }

    fn add_caret_vertical(&mut self, layout: Option<TextFlow<'_>>, down: bool) -> bool {
        if self.secure || self.is_single_line() {
            return false;
        }
        self.sync_invariants();
        // Pick the topmost (down == false) or bottommost (down == true) caret.
        let mut edge_focus = self.focus;
        let mut edge_col = self.column;
        for c in &self.secondary {
            if (down && c.focus > edge_focus) || (!down && c.focus < edge_focus) {
                edge_focus = c.focus;
                edge_col = c.column;
            }
        }
        let target = if let Some(l) = layout && !self.is_masked() {
            let disp = self.display_index(edge_focus);
            l.move_line(disp, down, edge_col.goal()).and_then(|(j, x)| {
                let m = self.model_index(j);
                (m != edge_focus).then_some((m, Column::Kept(x)))
            })
        } else {
            self.logical_vertical_step(edge_focus, down).map(|m| (m, Column::Free))
        };
        let Some((at, col)) = target else {
            return false;
        };
        let before = self.carets();
        let mut sc = SecondaryCaret::new(at, at);
        sc.column = col;
        self.secondary.push(sc);
        self.normalize_carets();
        self.typing = Typing::Inherited;
        self.carets() != before
    }

    fn logical_vertical_step(&self, byte: usize, down: bool) -> Option<usize> {
        let line_idx = self.line_of_byte(byte);
        let line_count = 1 + count_newlines(self.text.as_bytes());
        let target_line = if down {
            (line_idx + 1 < line_count).then_some(line_idx + 1)?
        } else {
            line_idx.checked_sub(1)?
        };
        let cur_range = self.line_range(line_idx);
        let char_col = self.text[cur_range.start..byte.clamp(cur_range.start, cur_range.end)].chars().count();
        let target_range = self.line_range(target_line);
        let target_slice = &self.text[target_range.clone()];
        let offset = target_slice
            .char_indices()
            .nth(char_col)
            .map_or(target_slice.len(), |(i, _)| i);
        Some(target_range.start + offset)
    }

    /// Select the word under the primary caret if nothing is selected, or add a secondary
    /// selection on the next uncovered occurrence of the primary selection (wrapping around).
    ///
    /// Returns `true` if the selection or caret set changed.
    pub fn add_next_occurrence(&mut self) -> bool {
        if self.secure {
            return false;
        }
        self.sync_invariants();
        let (pa, pb) = self.range();
        if pa == pb {
            let word = self
                .text
                .split_word_bound_indices()
                .map(|(i, w)| (i, i + w.len(), w))
                .find(|&(s, e, w)| !w.trim().is_empty() && s <= pa && pa <= e);
            let Some((ws, we, _)) = word else {
                return false;
            };
            self.anchor = ws;
            self.focus = we;
            self.normalize_carets();
            self.typing = Typing::Inherited;
            return true;
        }
        let needle = &self.text[pa..pb];
        if needle.is_empty() {
            return false;
        }
        let forward = self.focus >= self.anchor;
        let existing: Vec<(usize, usize)> = self.carets().into_iter().map(Caret::range).collect();
        let overlaps_existing = |s: usize, e: usize| {
            existing.iter().any(|&(a, b)| if a == b { s <= a && a <= e } else { s < b && a < e })
        };
        let start_from = existing.iter().map(|&(_, b)| b).max().unwrap_or(pb);
        let found = self.text[start_from..]
            .match_indices(needle)
            .map(|(off, _)| (start_from + off, start_from + off + needle.len()))
            .chain(
                self.text[..start_from]
                    .match_indices(needle)
                    .map(|(off, _)| (off, off + needle.len())),
            )
            .find(|&(s, e)| !overlaps_existing(s, e));
        let Some((s, e)) = found else {
            return false;
        };
        let (a, f) = if forward { (s, e) } else { (e, s) };
        self.add_selection(a, f)
    }

    fn snap_pair_to_pills(&self, mut anchor: usize, mut focus: usize) -> (usize, usize) {
        if !self.marks.iter().any(|m| m.mark.is_pill()) {
            return (anchor, focus);
        }
        if anchor == focus {
            if let Some((s, e)) = self.pill_around(focus) {
                let to = if focus - s < e - focus { s } else { e };
                (anchor, focus) = (to, to);
            }
        } else {
            let forward = focus > anchor;
            anchor = self.out_of_pill(anchor, !forward);
            focus = self.out_of_pill(focus, forward);
        }
        (anchor, focus)
    }

    /// Clamps primary and secondary carets to char boundaries, snaps them out of pills, and
    /// merges overlapping or duplicate carets while keeping primary primary and secondary sorted.
    pub(super) fn normalize_carets(&mut self) {
        self.anchor = Self::clamp_char_boundary(&self.text, self.anchor);
        self.focus = Self::clamp_char_boundary(&self.text, self.focus);
        let (pa, pf) = self.snap_pair_to_pills(self.anchor, self.focus);
        let (pa, pf) = self.snap_pair_to_display_transforms(pa, pf);
        self.anchor = pa;
        self.focus = pf;
        if self.secure {
            self.secondary.clear();
            return;
        }
        if self.secondary.is_empty() {
            return;
        }
        let mut entries = Vec::with_capacity(1 + self.secondary.len());
        entries.push(Entry {
            order: 0,
            primary: true,
            anchor: self.anchor,
            focus: self.focus,
            column: self.column,
            affinity: self.affinity,
        });
        let prev_secondary = std::mem::take(&mut self.secondary);
        for (idx, mut c) in prev_secondary.into_iter().enumerate() {
            c.anchor = Self::clamp_char_boundary(&self.text, c.anchor);
            c.focus = Self::clamp_char_boundary(&self.text, c.focus);
            let (a, f) = self.snap_pair_to_pills(c.anchor, c.focus);
            let (a, f) = self.snap_pair_to_display_transforms(a, f);
            entries.push(Entry {
                order: idx + 1,
                primary: false,
                anchor: a,
                focus: f,
                column: c.column,
                affinity: c.affinity,
            });
        }
        entries.sort_unstable_by_key(|e| {
            let (s, end) = e.range();
            (s, end, !e.primary, e.order)
        });
        let mut merged: Vec<Entry> = Vec::with_capacity(entries.len());
        for cur in entries {
            if let Some(prev) = merged.last_mut() {
                let (a1, b1) = prev.range();
                let (a2, b2) = cur.range();
                if ranges_overlap((a1, b1), (a2, b2)) {
                    let start = a1.min(a2);
                    let end = b1.max(b2);
                    let forward = if cur.primary {
                        cur.focus >= cur.anchor
                    } else {
                        prev.focus >= prev.anchor
                    };
                    if cur.primary {
                        prev.primary = true;
                        prev.column = cur.column;
                        prev.affinity = cur.affinity;
                    }
                    (prev.anchor, prev.focus) = if forward { (start, end) } else { (end, start) };
                    continue;
                }
            }
            merged.push(cur);
        }
        for e in merged {
            if e.primary {
                self.anchor = e.anchor;
                self.focus = e.focus;
                self.column = e.column;
                self.affinity = e.affinity;
            } else {
                self.secondary.push(SecondaryCaret {
                    anchor: e.anchor,
                    focus: e.focus,
                    column: e.column,
                    affinity: e.affinity,
                });
            }
        }
    }

    /// All carets in ascending document order as `(is_primary, range)`, clamped to the text's
    /// character boundaries first: `text` is public, so an app may have replaced it under them.
    fn sorted_caret_ranges(&mut self) -> Vec<(bool, (usize, usize))> {
        for c in &mut self.secondary {
            c.anchor = Self::clamp_char_boundary(&self.text, c.anchor);
            c.focus = Self::clamp_char_boundary(&self.text, c.focus);
        }
        let mut out = Vec::with_capacity(1 + self.secondary.len());
        out.push((true, self.range()));
        for c in &self.secondary {
            out.push((false, c.range()));
        }
        out.sort_unstable_by_key(|&(_, (a, b))| (a, b));
        out
    }

    /// Applies one replacement per active caret as a single atomic undo step.
    /// `edits` must be sorted by ascending range start; overlapping deletion ranges are merged.
    pub(super) fn apply_multi_replace(
        &mut self,
        mut edits: Vec<(usize, bool, (usize, usize), String)>,
        kind: EditKind,
        new_line_block: Option<Block>,
        soft: bool,
        origin: EditOrigin,
    ) {
        self.sync_invariants();
        // Cover pills and merge any ranges that now overlap (e.g., adjacent carets deleting).
        // The carets these ranges came from may predate the app replacing `text`, so clamp them
        // to its boundaries again after syncing.
        for (_, _, r, _) in &mut edits {
            let (a, b) = *r;
            *r = (
                Self::clamp_char_boundary(&self.text, a.min(b)),
                Self::clamp_char_boundary(&self.text, b.max(a)),
            );
            *r = self.cover_pills(r.0, r.1);
        }
        edits.sort_unstable_by_key(|&(i, p, (a, b), _)| (a, b, !p, i));
        let mut merged: Vec<(bool, (usize, usize), String)> = Vec::with_capacity(edits.len());
        for (_, p, (a, b), s) in edits {
            if let Some(prev) = merged.last_mut() {
                let (pa, pb) = prev.1;
                if ranges_overlap((pa, pb), (a, b)) {
                    prev.0 |= p;
                    prev.1 = (pa.min(a), pb.max(b));
                    if prev.2.is_empty() && !s.is_empty() {
                        prev.2 = s;
                    }
                    continue;
                }
            }
            merged.push((p, (a, b), s));
        }

        let apply_flags = match self.active_budget(origin) {
            Some(budget) => match self.fit_multi(budget, &mut merged) {
                Some(flags) => Some(flags),
                None => return,
            },
            None => None,
        };

        if kind == EditKind::Other {
            self.break_history_group();
        }
        let before = self.snapshot();
        self.typing = Typing::Inherited;

        // Precompute new caret positions/selections from ascending order.
        let mut new_positions: Vec<(bool, usize, usize)> = Vec::with_capacity(merged.len());
        let mut delta: isize = 0;
        for (i, &(is_primary, (a, b), ref s)) in merged.iter().enumerate() {
            if apply_flags.as_ref().is_none_or(|f| f[i]) {
                let pos = (a as isize + delta + s.len() as isize).max(0) as usize;
                new_positions.push((is_primary, pos, pos));
                delta += s.len() as isize - (b - a) as isize;
            } else {
                let na = (a as isize + delta).max(0) as usize;
                let nb = (b as isize + delta).max(0) as usize;
                new_positions.push((is_primary, na, nb));
            }
        }

        // Apply replacements in descending order so earlier byte offsets remain valid.
        let mut shifts = Vec::with_capacity(merged.len());
        for (i, &(_, (a, b), ref s)) in merged.iter().enumerate().rev() {
            if apply_flags.as_ref().is_some_and(|f| !f[i]) {
                continue;
            }
            let inserted_marks = if s.is_empty() { Vec::new() } else { self.replacement_marks(a, b) };
            self.apply_text_and_attr_replace((a, b), s, &inserted_marks, new_line_block, soft);
            shifts.push(crate::display_map::TransformShift { at: a, del: b - a, ins: s.len() });
        }

        self.secondary.clear();
        let mut primary_set = false;
        for (is_primary, anchor, focus) in new_positions {
            if is_primary && !primary_set {
                self.anchor = anchor;
                self.focus = focus;
                primary_set = true;
            } else {
                self.secondary.push(SecondaryCaret::new(anchor, focus));
            }
        }
        self.column = Column::Free;
        self.affinity = parley::Affinity::Downstream;
        self.sync_invariants();
        self.mark_edited();
        self.record_change_with_shifts(before, kind, &shifts);
    }

    /// Inserts `s` at every active caret as one undo step.
    pub(super) fn multi_insert(&mut self, s: &str, kind: EditKind, origin: EditOrigin) {
        let carets = self.sorted_caret_ranges();
        let edits = carets.into_iter().enumerate().map(|(i, (p, r))| (i, p, r, s.to_owned())).collect();
        self.apply_multi_replace(edits, kind, None, false, origin);
    }

    /// Pastes `s` across active carets: when `s` has the exact same number of `\n`-delimited
    /// lines as active carets, each caret receives its matching line; otherwise every caret
    /// receives the full `s`.
    pub(super) fn multi_paste(&mut self, s: &str) {
        let carets = self.sorted_caret_ranges();
        let lines: Vec<&str> = s.split('\n').collect();
        let edits = if lines.len() == carets.len() {
            carets
                .into_iter()
                .zip(lines)
                .enumerate()
                .map(|(i, ((p, r), line))| (i, p, r, line.to_owned()))
                .collect()
        } else {
            carets.into_iter().enumerate().map(|(i, (p, r))| (i, p, r, s.to_owned())).collect()
        };
        self.apply_multi_replace(edits, EditKind::Other, None, false, EditOrigin::User);
    }

    /// Multi-caret backspace (char, word, or line-start) as one undo step.
    pub(super) fn multi_backspace(&mut self, word: bool, line: bool) {
        let kind = if line || word { EditKind::DeleteRun } else { EditKind::Delete };
        self.multi_erase(kind, |this, a| {
            if a == 0 {
                return (0, 0);
            }
            let from = if line {
                this.text[..a].rfind('\n').map_or(0, |i| i + 1)
            } else if word {
                this.prev_word(a)
            } else if this.has_display_transforms() {
                this.display_backspace_from(a)
            } else {
                prev_backspace(&this.text, a)
            };
            (from, a)
        });
    }

    /// Multi-caret forward delete (char or word) as one undo step.
    pub(super) fn multi_delete(&mut self, word: bool) {
        self.multi_delete_on(word, KeyPlatform::current());
    }

    pub(super) fn multi_delete_on(&mut self, word: bool, platform: KeyPlatform) {
        let kind = if word { EditKind::DeleteRun } else { EditKind::Delete };
        self.multi_erase(kind, |this, a| {
            if a >= this.text.len() {
                return (a, a);
            }
            let to = if word { this.next_word_on(a, platform) } else if this.has_display_transforms() { this.display_delete_to(a) } else { next_char(&this.text, a) };
            (a, to)
        });
    }

    /// Multi-caret kill to end of visual line (`!paragraph`) or hard paragraph (`paragraph`)
    /// as one atomic undo step.
    pub(super) fn multi_delete_to_end(&mut self, layout: Option<TextFlow<'_>>, paragraph: bool) {
        self.multi_erase(EditKind::DeleteRun, |this, a| {
            if a >= this.text.len() {
                return (a, a);
            }
            let end = if paragraph {
                this.paragraph_end(a)
            } else if let Some(l) = layout {
                this.model_index(l.line_edge(this.display_index(a), true))
            } else {
                this.paragraph_end(a)
            };
            let to = if end > a {
                end
            } else if paragraph || this.text.as_bytes()[a] == b'\n' {
                next_char(&this.text, a)
            } else {
                a
            };
            (a, to)
        });
    }

    /// Deletes each active caret's selection (or the range returned by `collapsed` for a
    /// collapsed caret) as one atomic undo step.
    fn multi_erase(&mut self, kind: EditKind, collapsed: impl Fn(&Self, usize) -> (usize, usize)) {
        self.sync_invariants();
        let carets = self.sorted_caret_ranges();
        let mut edits = Vec::with_capacity(carets.len());
        let mut any_delete = false;
        for (i, (p, (a, b))) in carets.into_iter().enumerate() {
            let range = if a != b { (a, b) } else { collapsed(self, a) };
            if range.0 < range.1 {
                any_delete = true;
            }
            edits.push((i, p, range, String::new()));
        }
        if !any_delete {
            return;
        }
        self.apply_multi_replace(edits, kind, None, false, EditOrigin::User);
    }

    /// Runs a navigation key (`Left`, `Right`, `Up`, `Down`, `Home`, `End`) independently on
    /// primary and every secondary caret, preserving each caret's vertical `column` goal, then
    /// merges any colliding carets.
    pub(super) fn multi_navigate_on(&mut self, ev: &KeyEvent, layout: Option<TextFlow<'_>>, primary_col: Column, platform: KeyPlatform) {
        let mut secondary = std::mem::take(&mut self.secondary);
        // Move primary using the single-caret read-only navigation path (never mutates text).
        self.column = primary_col;
        let _ = self.key_inner_on(ev, layout, true, platform);
        let p_anchor = self.anchor;
        let p_focus = self.focus;
        let p_col = self.column;
        let p_aff = self.affinity;

        for c in &mut secondary {
            self.anchor = c.anchor;
            self.focus = c.focus;
            self.column = c.column;
            self.affinity = c.affinity;
            let _ = self.key_inner_on(ev, layout, true, platform);
            c.anchor = self.anchor;
            c.focus = self.focus;
            c.column = self.column;
            c.affinity = self.affinity;
        }

        self.anchor = p_anchor;
        self.focus = p_focus;
        self.column = p_col;
        self.affinity = p_aff;
        self.secondary = secondary;
        self.normalize_carets();
    }
}

#[cfg(test)]
#[path = "multi_caret_tests.rs"]
mod tests;
