//! Multi-caret / multi-cursor editing owned by [`TextEdit`].
//!
//! Primary selection stays in [`TextEdit::anchor`] / [`TextEdit::focus`]; extra carets live in a
//! private `Vec` (zero allocation when single-caret). Overlapping or colliding carets merge
//! deterministically, keeping the primary caret primary and secondary carets sorted and disjoint.

use std::hash::Hasher;

use rune_text_types::{EditFlowRef, EditParagraph};

use super::*;
use crate::caret_motion::SingleFlow;

mod edit;
mod normalize;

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

/// Stack-inline snapshot of a [`TextEdit`]'s carets and bidi affinity for O(1),
/// zero-allocation selection-change detection in single-caret mode.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq)]
pub enum CaretStamp {
    Single(usize, usize, Affinity),
    /// Active carets (`[0]` is primary), primary bidi affinity, and a digest of secondary carets'
    /// bidi affinities in document order.
    Multi(Vec<Caret>, Affinity, u64),
}

impl CaretStamp {
    /// Whether the caret byte offsets and bidi affinities (primary and secondary) are equal.
    #[inline]
    pub fn same_carets(&self, other: &Self) -> bool {
        self == other
    }
}

/// Snapshot of one caret's full state (`anchor`, `focus`, preferred vertical column, and bidi
/// affinity), produced by [`TextEdit::snapshot_carets`] and restored by
/// [`TextEdit::restore_carets`] or [`TextEdit::set_primary_with_saved_carets`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SavedCaret {
    pub(crate) anchor: usize,
    pub(crate) focus: usize,
    pub(crate) column: Column,
    pub(crate) affinity: Affinity,
}

impl SavedCaret {
    /// Byte offset of this caret's selection anchor.
    pub const fn anchor(&self) -> usize {
        self.anchor
    }

    /// Byte offset of this caret's active focus (cursor) end.
    pub const fn focus(&self) -> usize {
        self.focus
    }

    /// This snapshot's `(anchor, focus)` offsets as a [`Caret`].
    pub const fn as_caret(&self) -> Caret {
        Caret::selection(self.anchor, self.focus)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct SecondaryCaret {
    pub(super) anchor: usize,
    pub(super) focus: usize,
    pub(super) column: Column,
    pub(super) affinity: Affinity,
}

impl SecondaryCaret {
    pub(super) fn new(anchor: usize, focus: usize) -> Self {
        Self { anchor, focus, column: Column::Free, affinity: Affinity::Downstream }
    }

    pub(super) fn range(&self) -> (usize, usize) {
        (self.anchor.min(self.focus), self.anchor.max(self.focus))
    }

    pub(super) fn as_caret(&self) -> Caret {
        Caret { anchor: self.anchor, focus: self.focus }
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

    /// Stack-inline caret/selection stamp for O(1), zero-allocation change detection in
    /// single-caret mode.
    #[doc(hidden)]
    #[inline]
    pub fn caret_stamp(&self) -> CaretStamp {
        if self.secondary.is_empty() {
            let (a, b) = self.range();
            let (anchor, focus) = if self.anchor <= self.focus { (a, b) } else { (b, a) };
            CaretStamp::Single(anchor, focus, self.affinity)
        } else {
            let mut h = rune_core::fx::FxHasher::default();
            for c in &self.secondary {
                h.write_u8((c.affinity as u8) + 1);
            }
            CaretStamp::Multi(self.carets(), self.affinity, h.finish())
        }
    }

    /// Secondary carets (excluding primary) as `(anchor, focus, affinity)`, for painting and
    /// layout queries. Empty in single-caret mode.
    #[doc(hidden)]
    pub fn secondary_carets(&self) -> impl Iterator<Item = (usize, usize, Affinity)> + '_ {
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
        rune_core::sort::small_sort_unstable_by(&mut ranges, |a, b| a < b);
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
    /// horizontal rules and pills). Overlapping or duplicate carets merge automatically. No-op on
    /// [`secure`](Self::secure) fields. Returns `true` if the caret set changed.
    pub fn add_caret(&mut self, byte: usize) -> bool {
        self.add_selection(byte, byte)
    }

    /// Add a secondary selection `(anchor, focus)` (clamped to char boundaries and snapped out of
    /// horizontal rules and pills). Overlapping carets merge automatically. No-op on
    /// [`secure`](Self::secure) fields. Returns `true` if the caret set changed.
    pub fn add_selection(&mut self, anchor: usize, focus: usize) -> bool {
        if self.secure {
            return false;
        }
        self.sync_invariants();
        let before = self.carets();
        let mut a = Self::clamp_char_boundary(&self.text, anchor);
        let mut f = Self::clamp_char_boundary(&self.text, focus);
        if a == f && self.on_rule(f) {
            let to = self.out_of_rule(f, f >= self.focus);
            if self.on_rule(to) {
                return false;
            }
            (a, f) = (to, to);
        }
        self.secondary.push(SecondaryCaret::new(a, f));
        self.normalize_carets();
        self.typing = Typing::Inherited;
        self.carets() != before
    }

    /// Replace the primary and secondary carets at once, clamping to char boundaries, snapping off
    /// horizontal rules and pills, and merging overlaps. On [`secure`](Self::secure) fields,
    /// secondary carets are ignored.
    pub fn set_carets(&mut self, primary: Caret, secondary: impl IntoIterator<Item = Caret>) {
        let prev_focus = self.focus;
        self.sync_invariants();
        self.anchor = Self::clamp_char_boundary(&self.text, primary.anchor);
        self.focus = Self::clamp_char_boundary(&self.text, primary.focus);
        let forward = self.focus >= prev_focus;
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
        self.affinity = Affinity::Downstream;
        self.normalize_carets_with_rule_dir(forward);
        self.composition.forget_display_map_if_stale(self.text.len(), self.range());
    }

    /// Snapshots all active carets (primary followed by secondary) including preferred vertical
    /// column and bidi affinity, for restoring with [`Self::restore_carets`] or
    /// [`Self::set_primary_with_saved_carets`].
    pub fn snapshot_carets(&self) -> Vec<SavedCaret> {
        let mut out = Vec::with_capacity(1 + self.secondary.len());
        out.push(SavedCaret {
            anchor: Self::clamp_char_boundary(&self.text, self.anchor),
            focus: Self::clamp_char_boundary(&self.text, self.focus),
            column: self.column,
            affinity: self.affinity,
        });
        for c in &self.secondary {
            out.push(SavedCaret {
                anchor: Self::clamp_char_boundary(&self.text, c.anchor),
                focus: Self::clamp_char_boundary(&self.text, c.focus),
                column: c.column,
                affinity: c.affinity,
            });
        }
        out
    }

    /// Restores all carets (primary from `saved[0]`, secondary from `saved[1..]`) from a snapshot
    /// returned by [`Self::snapshot_carets`], preserving preferred vertical column and bidi
    /// affinity while clamping out-of-bounds or mid-codepoint offsets, snapping off rules and
    /// pills, and merging overlaps.
    ///
    /// Does nothing when `saved` is empty. On [`secure`](Self::secure) fields, restores only
    /// `saved[0]` via [`Self::set_selection`].
    ///
    /// ```
    /// use rune_edit::{Caret, TextEdit};
    ///
    /// let mut edit = TextEdit::new("one\ntwo");
    /// edit.set_caret(1);
    /// assert!(edit.add_caret(5));
    /// let saved = edit.snapshot_carets();
    /// edit.set_caret(0);
    /// edit.restore_carets(&saved);
    /// assert_eq!(edit.carets(), vec![Caret::caret(1), Caret::caret(5)]);
    /// ```
    pub fn restore_carets(&mut self, saved: &[SavedCaret]) {
        let Some((first, rest)) = saved.split_first() else {
            return;
        };
        self.install_saved_carets(*first, true, rest);
    }

    /// Removes an existing collapsed caret at `byte` when more than one caret is active.
    ///
    /// If the primary caret is removed, the last remaining secondary caret is promoted to primary
    /// so at least one caret always remains. Returns `true` if a collapsed caret was removed.
    pub fn remove_collapsed_caret_at(&mut self, byte: usize) -> bool {
        if self.secure || self.secondary.is_empty() {
            return false;
        }
        self.sync_invariants();
        self.normalize_carets();
        if self.secondary.is_empty() {
            return false;
        }
        let byte = Self::clamp_char_boundary(&self.text, byte);
        if self.anchor == self.focus && self.focus == byte {
            if let Some(promoted) = self.secondary.pop() {
                self.anchor = promoted.anchor;
                self.focus = promoted.focus;
                self.column = promoted.column;
                self.affinity = promoted.affinity;
                self.snap_off_rules(true);
                self.typing = Typing::Inherited;
                self.normalize_carets();
                self.composition.forget_display_map_if_stale(self.text.len(), self.range());
                return true;
            }
            return false;
        }
        if let Some(idx) = self.secondary.iter().position(|c| c.anchor == c.focus && c.focus == byte) {
            self.secondary.remove(idx);
            self.typing = Typing::Inherited;
            self.normalize_carets();
            return true;
        }
        false
    }

    /// Sets `(anchor, focus)` as the primary caret (with `affinity` when collapsed) and installs
    /// `base` as secondary carets, then clamps, snaps, and merges overlaps.
    ///
    /// Preserves each [`SavedCaret`]'s `(anchor, focus, column, affinity)` so dragging an additive
    /// caret across and back off an earlier caret restores it losslessly.
    pub fn set_primary_with_saved_carets(
        &mut self,
        anchor: usize,
        focus: usize,
        affinity: Affinity,
        base: &[SavedCaret],
    ) {
        let primary = SavedCaret { anchor, focus, column: Column::Free, affinity };
        self.install_saved_carets(primary, false, base);
    }

    fn install_saved_carets(
        &mut self,
        primary: SavedCaret,
        preserve_selection_affinity: bool,
        secondary: &[SavedCaret],
    ) {
        if self.secure {
            self.set_selection(primary.anchor, primary.focus);
            return;
        }
        let prev_focus = self.focus;
        self.sync_invariants();
        self.anchor = Self::clamp_char_boundary(&self.text, primary.anchor);
        self.focus = Self::clamp_char_boundary(&self.text, primary.focus);
        let forward = self.focus >= prev_focus;
        self.column = primary.column;
        self.affinity = if preserve_selection_affinity || self.anchor == self.focus {
            primary.affinity
        } else {
            Affinity::Downstream
        };
        self.secondary.clear();
        self.secondary.reserve(secondary.len());
        for c in secondary {
            let mut a = Self::clamp_char_boundary(&self.text, c.anchor);
            let mut f = Self::clamp_char_boundary(&self.text, c.focus);
            if a == f && self.on_rule(f) {
                let to = self.out_of_rule(f, true);
                (a, f) = (to, to);
            }
            self.secondary.push(SecondaryCaret {
                anchor: a,
                focus: f,
                column: c.column,
                affinity: c.affinity,
            });
        }
        self.snap_off_rules(forward);
        self.typing = Typing::Inherited;
        self.normalize_carets();
        if self.anchor == self.focus && self.on_rule(self.focus) {
            self.snap_off_rules(forward);
            self.normalize_carets();
        }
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
    pub fn add_caret_above(&mut self, layout: Option<&dyn EditParagraph>) -> bool {
        let single = layout.map(SingleFlow);
        self.add_caret_vertical(single.as_ref().map(|f| EditFlowRef(f)), false)
    }

    /// Add a caret one line below the bottommost active caret, preserving visual column when
    /// `layout` is provided (or character column per `\n` line when `layout` is `None`).
    /// Returns `true` if a new caret was added.
    pub fn add_caret_below(&mut self, layout: Option<&dyn EditParagraph>) -> bool {
        let single = layout.map(SingleFlow);
        self.add_caret_vertical(single.as_ref().map(|f| EditFlowRef(f)), true)
    }

    fn add_caret_vertical(&mut self, layout: Option<EditFlowRef<'_>>, down: bool) -> bool {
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
            let mut cur_disp = self.display_index(edge_focus);
            let mut cur_goal = edge_col.goal();
            loop {
                let Some((j, x)) = l.move_line(cur_disp, down, cur_goal) else {
                    break None;
                };
                if (down && j <= cur_disp) || (!down && j >= cur_disp) {
                    break None;
                }
                let m = self.model_index(j);
                let col = if x.is_finite() { Column::Kept(x) } else { Column::Free };
                if self.on_rule(m) {
                    cur_disp = j;
                    cur_goal = col.goal();
                    continue;
                }
                break (m != edge_focus).then_some((m, col));
            }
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
        let bytes = self.text.as_bytes();
        let at = input::snap_mid_crlf(bytes, Self::clamp_char_boundary(&self.text, byte));
        let strip_cr = |nl: usize| if nl > 0 && bytes[nl - 1] == b'\r' { nl - 1 } else { nl };
        let cur_start = self.text[..at].rfind('\n').map_or(0, |i| i + 1);
        let mut cur_nl = self.text[at..].find('\n').map(|i| at + i);
        let cur_end = cur_nl.map_or(bytes.len(), strip_cr);
        let char_col = self.text[cur_start..at.clamp(cur_start, cur_end)].chars().count();
        let mut line_start = cur_start;
        let (target_start, target_end) = loop {
            let (start, end) = if down {
                let nl = cur_nl?;
                let start = nl + 1;
                cur_nl = self.text[start..].find('\n').map(|i| start + i);
                (start, cur_nl.map_or(bytes.len(), strip_cr))
            } else {
                let prev_nl = line_start.checked_sub(1)?;
                let start = self.text[..prev_nl].rfind('\n').map_or(0, |i| i + 1);
                line_start = start;
                (start, strip_cr(prev_nl))
            };
            if !self.on_rule(start) {
                break (start, end);
            }
        };
        let target_slice = &self.text[target_start..target_end];
        let offset = target_slice
            .char_indices()
            .nth(char_col)
            .map_or(target_slice.len(), |(i, _)| i);
        Some(target_start + offset)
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
            let word = rune_text_types::segmenter::split_word_bound_indices(&self.text)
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
        let text = self.text.as_str();
        let needle = &text[pa..pb];
        if needle.is_empty() {
            return false;
        }
        let forward = self.focus >= self.anchor;
        // `sync_invariants` kept `self.secondary` sorted and disjoint from `(pa, pb)`.
        let mut covered = Vec::with_capacity(1 + self.secondary.len());
        let mut primary_inserted = false;
        for c in &self.secondary {
            let r = c.range();
            if !primary_inserted && (pa, pb) <= r {
                covered.push((pa, pb));
                primary_inserted = true;
            }
            covered.push(r);
        }
        if !primary_inserted {
            covered.push((pa, pb));
        }
        // Scan `match_indices` with a single monotonic cursor over `covered` for `O(N + K)` work
        // while keeping exact `match_indices` stepping and overlap parity with linear filtering.
        let start_from = covered.last().map_or(pb, |&(_, b)| b);
        let scan = |base: usize, slice: &str, mut ei: usize| {
            for (off, _) in slice.match_indices(needle) {
                let (s, e) = (base + off, base + off + needle.len());
                while let Some(&(a, b)) = covered.get(ei) && (b < s || (a < b && b == s)) {
                    ei += 1;
                }
                let overlaps = covered.get(ei).is_some_and(|&(a, b)| if a == b { a <= e } else { a < e });
                if !overlaps {
                    return Some((s, e));
                }
            }
            None
        };
        let tail_ei = covered.len().saturating_sub(1);
        let found = scan(start_from, &text[start_from..], tail_ei)
            .or_else(|| scan(0, &text[..start_from], 0));
        let Some((s, e)) = found else {
            return false;
        };
        let (a, f) = if forward { (s, e) } else { (e, s) };
        if self.marks.is_empty() && self.concealed.is_empty() && self.replacements.is_empty() {
            let pos = self.secondary.partition_point(|c| c.range() < (s, e));
            self.secondary.insert(pos, SecondaryCaret::new(a, f));
            self.typing = Typing::Inherited;
            return true;
        }
        self.add_selection(a, f)
    }
}

#[cfg(test)]
#[path = "multi_caret_tests.rs"]
mod tests;
#[cfg(test)]
mod rule_tests;
