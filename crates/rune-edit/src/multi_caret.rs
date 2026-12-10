//! Multi-caret / multi-cursor editing owned by [`TextEdit`].
//!
//! Primary selection stays in [`TextEdit::anchor`] / [`TextEdit::focus`]; extra carets live in a
//! private `Vec` (zero allocation when single-caret). Overlapping or colliding carets merge
//! deterministically, keeping the primary caret primary and secondary carets sorted and disjoint.

use parley::Layout;
use rune_text::{Ink, TextFlow};
use unicode_segmentation::UnicodeSegmentation;

use super::*;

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
}

#[cfg(test)]
#[path = "multi_caret_tests.rs"]
mod tests;
