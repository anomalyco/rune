//! Per-line paint-only text-range highlights for [`DiffView`] (such as find-in-diff matches).

use std::any::Any;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

use rune::TextHighlight;

use super::{DiffView, MarkedLineFn, View};
use crate::FindHighlightColors;
use crate::diff::state::{DiffState, Row};
use crate::diff::{DiffMode, LineRef, Side};

/// Semantic style of a text-range mark returned by [`DiffView::marks`].
///
/// Resolved from [`FindHighlightColors::from_kit`] so find-in-diff highlights stay visually
/// identical to Markdown and [`Kit::find_highlight`](crate::Kit::find_highlight) across light and
/// dark themes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mark {
    /// A standard (inactive) match, painted with [`FindHighlightColors::match_highlight`].
    Match,
    /// The active (current) match, painted with [`FindHighlightColors::current_highlight`].
    Active,
}

pub(super) type MarksFn<S> = Rc<dyn Fn(&S, usize, LineRef) -> Vec<(Range<usize>, Mark)>>;
pub(super) type HighlightsFn<S> = Rc<dyn Fn(&S, usize, LineRef) -> Vec<TextHighlight>>;

/// Resolved paint-only highlights for a single diff row before tab/wrap expansion.
#[derive(Default)]
pub(super) struct RowHighlights {
    pub(super) old: Vec<TextHighlight>,
    pub(super) new: Vec<TextHighlight>,
}

impl RowHighlights {
    /// Returns `0` when both sides have no highlights, and a non-zero fingerprint hashing every
    /// [`TextHighlight`] field otherwise so memoised rows rebuild only when their highlights
    /// change.
    pub(super) fn version(&self) -> u64 {
        if self.old.is_empty() && self.new.is_empty() {
            return 0;
        }
        let mut h = std::hash::DefaultHasher::new();
        self.old.len().hash(&mut h);
        for item in &self.old {
            hash_highlight(item, &mut h);
        }
        self.new.len().hash(&mut h);
        for item in &self.new {
            hash_highlight(item, &mut h);
        }
        h.finish().max(1)
    }
}

fn f32_hash_bits(x: f32) -> u32 {
    if x == 0.0 {
        0
    } else if x.is_nan() {
        f32::NAN.to_bits()
    } else {
        x.to_bits()
    }
}

fn hash_highlight<H: Hasher>(item: &TextHighlight, state: &mut H) {
    item.start.hash(state);
    item.end.hash(state);
    item.authored_start.hash(state);
    item.authored_end.hash(state);
    item.bg.hash(state);
    item.fg.hash(state);
    item.ring.map(|(c, w)| (c, f32_hash_bits(w))).hash(state);
    f32_hash_bits(item.pad).hash(state);
    f32_hash_bits(item.radius).hash(state);
    f32_hash_bits(item.vpad).hash(state);
    item.key.hash(state);
    f32_hash_bits(item.caret_width).hash(state);
    f32_hash_bits(item.caret_inset).hash(state);
    item.caret_upstream.hash(state);
}

/// Collects non-empty [`TextHighlight`]s for `(file, at)` from optional `.marks` and
/// `.text_highlights` hooks (`marks` first, then `text_highlights`).
pub(super) fn collect_line_highlights<S>(
    s: &S,
    file: usize,
    at: LineRef,
    marks: Option<&MarksFn<S>>,
    text_highlights: Option<&HighlightsFn<S>>,
    colors: Option<&FindHighlightColors>,
) -> Vec<TextHighlight> {
    let mut out = Vec::new();
    if let (Some(f), Some(colors)) = (marks, colors) {
        for (range, mark) in f(s, file, at) {
            if range.start < range.end {
                let h = colors.highlight(range, mark == Mark::Active);
                if h.start < h.end {
                    out.push(h);
                }
            }
        }
    }
    if let Some(f) = text_highlights {
        for h in f(s, file, at) {
            if h.start < h.end {
                out.push(h);
            }
        }
    }
    out
}

/// Clamps raw UTF-8 byte `range` to `code` and expands partial multi-byte UTF-8 offsets to their
/// enclosing character boundaries. Returns `None` for empty, inverted, or entirely out-of-bounds
/// ranges.
pub(super) fn clamp_char_range(code: &str, range: Range<usize>) -> Option<Range<usize>> {
    if range.start >= range.end || range.start >= code.len() {
        return None;
    }
    let start = code.floor_char_boundary(range.start);
    let end = code.ceil_char_boundary(range.end.min(code.len()));
    (start < end).then_some(start..end)
}

pub(super) fn row_marked<S: 'static>(cb: Option<&MarkedLineFn<S>>, s: &dyn Any, d: &DiffState, r: Row) -> (bool, bool) {
    let Some((cb, s)) = cb.zip(s.downcast_ref::<S>()) else { return (false, false) };
    let check = |side: Side| d.row_line(r, side).is_some_and(|n| cb(s, r.file(), side, n));
    (check(Side::Old), check(Side::New))
}

impl View {
    pub(super) fn row_highlights(&self, s: &dyn Any, st: &DiffState, r: Row) -> RowHighlights {
        if !self.bind.has_highlights() {
            return RowHighlights::default();
        }
        let f = r.file();
        let colors = self.find_colors.as_ref();
        let query = |side: Side| {
            st.row_line(r, side)
                .map(|n| self.bind.line_highlights(s, f, LineRef::new(side, n), colors))
                .unwrap_or_default()
        };
        match st.mode() {
            DiffMode::Unified => {
                // Context lines carry both old and new numbers; try New first and fall back to Old
                // when New returns empty (matching `DiffView::comment_filter`).
                let mut found = query(Side::New);
                if found.is_empty() {
                    found = query(Side::Old);
                }
                RowHighlights { old: Vec::new(), new: found }
            }
            DiffMode::Split => match st.single_column(f) {
                Some(Side::Old) => RowHighlights { old: query(Side::Old), new: Vec::new() },
                Some(Side::New) => RowHighlights { old: Vec::new(), new: query(Side::New) },
                None => RowHighlights { old: query(Side::Old), new: query(Side::New) },
            },
        }
    }
}

impl<S: 'static> DiffView<S> {
    /// Highlight UTF-8 byte ranges in each code line (such as find-in-diff matches), styled from
    /// the kit's [`FindHighlightColors`] palette (`Mark::Match` for inactive matches,
    /// `Mark::Active` for the current match).
    ///
    /// Ranges are byte offsets into the line's raw (unexpanded) text (as returned by
    /// [`FileDiff::line_text`](crate::diff::FileDiff::line_text) or
    /// [`DiffState::line_text`](crate::diff::DiffState::line_text)) and map automatically across
    /// four-column tab expansion and wrapped soft-break insertions. Empty, inverted, or
    /// out-of-bounds ranges are ignored; ranges ending past the line clamp to its length; partial
    /// UTF-8 characters expand to character boundaries.
    ///
    /// Marks are paint-only: they paint over line and word-change tints and under syntax-coloured
    /// glyphs without reshaping text, shifting line breaks, or changing the line selection. Their
    /// resolved paint is hashed into each row's memo version so only rows whose marks change
    /// rebuild.
    ///
    /// In [`DiffMode::Unified`], unchanged context lines carry both an old and a new line number;
    /// the new side is queried first and the old side is used as a fallback when the new side
    /// returns no marks (matching [`Self::comment_filter`]). In [`DiffMode::Split`], each pane
    /// queries its own side.
    ///
    /// Combine with [`Self::text_highlights`] if you also need custom [`TextHighlight`] paint or
    /// highlight keys.
    ///
    /// ```
    /// # use std::ops::Range;
    /// # use rune_kit_core::{Kit, diff::{DiffState, DiffView, LineRef, Mark}};
    /// # struct App { diff: DiffState }
    /// # fn find_marks(_: &App, _: usize, _: LineRef) -> Vec<(Range<usize>, Mark)> { Vec::new() }
    /// # let s = &App { diff: DiffState::default() };
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
    ///     .marks(|s: &App, file, at| find_marks(s, file, at))
    ///     .build(s, &k)
    /// # ;
    /// ```
    pub fn marks(mut self, f: impl Fn(&S, usize, LineRef) -> Vec<(Range<usize>, Mark)> + 'static) -> Self {
        self.handlers.marks = Some(Rc::new(f));
        self
    }

    /// Attach paint-only [`TextHighlight`] ranges to each code line for custom fill colours,
    /// foreground inks, border rings, padding, radii, or highlight keys (for instance built with
    /// [`Kit::find_highlight`](crate::Kit::find_highlight) or [`FindHighlightColors::highlight`]).
    ///
    /// Byte offsets are relative to the line's raw (unexpanded) text and follow the same clamping,
    /// UTF-8 boundary expansion, tab/wrap offset mapping, unified/split side resolution, and row
    /// memoisation rules as [`Self::marks`]. When both [`Self::marks`] and
    /// [`Self::text_highlights`] are set, marks paint first and custom highlights follow in order.
    ///
    /// ```
    /// # use rune::TextHighlight;
    /// # use rune_kit_core::{Kit, diff::{DiffState, DiffView, LineRef}};
    /// # struct App { diff: DiffState }
    /// # let s = &App { diff: DiffState::default() };
    /// # let k = Kit::neutral(true);
    /// let colors = k.find_highlight_colors();
    /// # let _ =
    /// DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
    ///     .text_highlights(move |_s: &App, _file: usize, at: LineRef| {
    ///         if at.line == 1 { vec![colors.current_highlight(0..3)] } else { Vec::new() }
    ///     })
    ///     .build(s, &k)
    /// # ;
    /// ```
    pub fn text_highlights(mut self, f: impl Fn(&S, usize, LineRef) -> Vec<TextHighlight> + 'static) -> Self {
        self.handlers.text_highlights = Some(Rc::new(f));
        self
    }
    /// Mark lines (such as commented lines) per `(file, side, line)` across unified and split modes.
    pub fn marked_line(mut self, f: impl Fn(&S, usize, Side, u32) -> bool + 'static) -> Self {
        self.handlers.marked_line = Some(Rc::new(f));
        self
    }
}

#[cfg(test)]
#[path = "marks_tests.rs"]
mod tests;
