//! Line-fold ranges ([`FoldRange`]), sanitized fold projection ([`FoldMap`]), precomputed
//! `O(log F)` byte-offset mapping ([`FoldByteMap`]), byte-range concealment helpers for
//! [`El::conceal`](rune::El::conceal), and accessible gutter disclosure controls shared by
//! [`CodeView`](super::CodeView), [`CodeEditor`](super::CodeEditor), and
//! [`LineNumberGutter`](super::LineNumberGutter).

mod controls;

use std::borrow::Cow;
use std::ops::Range;

pub use self::controls::{FOLD_LANE_WIDTH, FoldLabel};
pub(super) use self::controls::{FoldLabelsFn, FoldMarker, FoldToggleFn, build_fold_controls, erase_fold_toggle};

/// Computes 0-based starting byte offsets for each logical line in `source` (splitting on `'\n'`).
///
/// Always returns at least `[0]` so an empty string represents a single empty line (matching
/// [`CodeView`](super::CodeView) and [`CodeEditor`](super::CodeEditor)).
pub fn source_line_starts(source: &str) -> Vec<usize> {
    let mut starts = vec![0];
    starts.extend(source.match_indices('\n').map(|(idx, _)| idx + 1));
    starts
}

/// Resolves 0-based, monotonic, char-boundary-clamped line-start offsets relative to `source`.
///
/// When `explicit` is `Some` and non-empty, `explicit[0]` is subtracted automatically so callers
/// can pass a sub-slice of a parent file's line-start table zero-copy.
pub(super) fn resolve_line_starts(source: &str, explicit: Option<&[usize]>) -> Vec<usize> {
    let Some(raw) = explicit.filter(|s| !s.is_empty()) else {
        return source_line_starts(source);
    };
    let base = raw[0];
    let mut prev = 0usize;
    raw.iter()
        .map(|&offset| {
            prev = source.floor_char_boundary(offset.saturating_sub(base).min(source.len())).max(prev);
            prev
        })
        .collect()
}

#[inline]
fn strip_line_ending(source: &str, start: usize, raw_end: usize) -> usize {
    let bytes = source.as_bytes();
    let mut end = raw_end;
    if end > start && bytes[end - 1] == b'\n' {
        end -= 1;
        if end > start && bytes[end - 1] == b'\r' {
            end -= 1;
        }
    }
    source.floor_char_boundary(end)
}

/// Returns the byte offset marking the end of `line`'s content in `source` (excluding its
/// trailing `"\r\n"` or `"\n"`).
pub(super) fn line_content_end(source: &str, starts: &[usize], line: usize) -> usize {
    if starts.is_empty() {
        return 0;
    }
    let idx = line.min(starts.len() - 1);
    let start = starts[idx].min(source.len());
    let raw_end = if idx + 1 < starts.len() { starts[idx + 1].min(source.len()) } else { source.len() };
    strip_line_ending(source, start, raw_end)
}

/// A collapsible range of 0-based logical lines within a [`CodeView`](super::CodeView) or
/// [`CodeEditor`](super::CodeEditor) source buffer (matching [`CodeView::active_line`]).
///
/// The header line `start_line` remains visible; when `collapsed` is `true`, the interior body
/// lines `(start_line + 1)..=end_line` (with their leading line breaks) are concealed with zero
/// height via [`El::conceal`](rune::El::conceal) without mutating the source text or
/// [`TextEdit`](rune::TextEdit).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FoldRange {
    /// 0-based logical header line (stays visible even when collapsed).
    pub start_line: usize,
    /// Inclusive 0-based last logical line hidden when collapsed (`end_line > start_line`).
    pub end_line: usize,
    /// Whether lines `(start_line + 1)..=end_line` are currently hidden.
    pub collapsed: bool,
}

impl FoldRange {
    /// Creates a fold range covering header `start_line` and inclusive body end `end_line`.
    pub const fn new(start_line: usize, end_line: usize, collapsed: bool) -> Self {
        Self { start_line, end_line, collapsed }
    }

    /// Creates an expanded fold range (`collapsed: false`).
    pub const fn expanded(start_line: usize, end_line: usize) -> Self {
        Self { start_line, end_line, collapsed: false }
    }

    /// Creates a collapsed fold range (`collapsed: true`).
    pub const fn collapsed(start_line: usize, end_line: usize) -> Self {
        Self { start_line, end_line, collapsed: true }
    }

    /// Number of body lines currently hidden by this range alone (`0` when expanded or empty).
    pub const fn hidden_line_count(self) -> usize {
        if self.collapsed { self.end_line.saturating_sub(self.start_line) } else { 0 }
    }

    /// Returns `true` when `line` lies inside the collapsible body `(start_line + 1)..=end_line`.
    pub const fn contains_body_line(self, line: usize) -> bool {
        line > self.start_line && line <= self.end_line
    }

    /// Returns a copy of this range with `collapsed` inverted.
    pub const fn toggled(self) -> Self {
        Self { collapsed: !self.collapsed, ..self }
    }
}

/// Toggles `collapsed` on every entry in `ranges` starting at `start_line`.
///
/// Returns `true` if at least one matching fold range was toggled.
pub fn toggle_fold(ranges: &mut [FoldRange], start_line: usize) -> bool {
    let mut toggled = false;
    for r in ranges.iter_mut().filter(|r| r.start_line == start_line) {
        r.collapsed = !r.collapsed;
        toggled = true;
    }
    toggled
}

/// Sanitized, queryable fold model for a document of `line_count` 0-based logical lines.
///
/// Construction:
/// 1. Clamps each `end_line` to `line_count.saturating_sub(1)`.
/// 2. Drops invalid or single-line ranges (`start_line >= end_line`, including out-of-bounds
///    starts).
/// 3. Sorts by `(start_line ASC, end_line DESC, collapsed DESC)` and keeps one range per
///    `start_line` (widest wins; collapsed wins on exact ties).
/// 4. Preserves nested ranges so expanding an outer fold restores each inner fold's state.
/// 5. Merges overlapping or adjacent collapsed bodies `(start_line + 1)..=end_line` into sorted,
///    disjoint half-open hidden-line intervals.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct FoldMap {
    line_count: usize,
    ranges: Vec<FoldRange>,
    /// Sorted, disjoint, non-empty half-open hidden logical line ranges (`start >= 1`).
    hidden: Vec<Range<usize>>,
    /// Visible line index where each `hidden[i]` collapses (`hidden[i].start - hidden_before[i]`),
    /// strictly increasing and `>= 1` (the enclosing header sits at `hidden_vis_start[i] - 1`).
    hidden_vis_start: Vec<usize>,
    /// Total hidden logical line count (`sum(r.len() for r in hidden)`).
    hidden_total: usize,
}

impl FoldMap {
    /// Builds a sanitized [`FoldMap`] for `line_count` logical lines.
    pub fn new(line_count: usize, raw: &[FoldRange]) -> Self {
        if line_count < 2 || raw.is_empty() {
            return Self::empty(line_count);
        }
        let max_line = line_count - 1;
        let mut ranges: Vec<FoldRange> = raw
            .iter()
            .filter(|r| r.start_line < max_line)
            .map(|&r| FoldRange { end_line: r.end_line.min(max_line), ..r })
            .filter(|r| r.end_line > r.start_line)
            .collect();
        rune_core::sort::small_sort_unstable_by(&mut ranges, |a, b| (a.start_line, b.end_line, b.collapsed) < (b.start_line, a.end_line, a.collapsed));
        ranges.dedup_by_key(|r| r.start_line);

        let mut map = Self {
            line_count,
            ranges,
            hidden: Vec::new(),
            hidden_vis_start: Vec::new(),
            hidden_total: 0,
        };
        map.rebuild_hidden();
        map
    }

    /// Creates an empty [`FoldMap`] with no folds for `line_count` logical lines.
    pub const fn empty(line_count: usize) -> Self {
        Self { line_count, ranges: Vec::new(), hidden: Vec::new(), hidden_vis_start: Vec::new(), hidden_total: 0 }
    }

    fn rebuild_hidden(&mut self) {
        self.hidden.clear();
        self.hidden_vis_start.clear();
        self.hidden_total = 0;
        for &r in &self.ranges {
            if !r.collapsed {
                continue;
            }
            let start = r.start_line + 1;
            let end = r.end_line + 1;
            if let Some(last) = self.hidden.last_mut()
                && start <= last.end
            {
                if end > last.end {
                    self.hidden_total += end - last.end;
                    last.end = end;
                }
            } else {
                self.hidden_vis_start.push(start - self.hidden_total);
                self.hidden_total += end - start;
                self.hidden.push(start..end);
            }
        }
    }

    /// Total authored (unfolded) logical line count.
    pub const fn line_count(&self) -> usize {
        self.line_count
    }

    /// Sanitized fold ranges sorted strictly by `start_line`.
    pub fn ranges(&self) -> &[FoldRange] {
        &self.ranges
    }

    /// Whether at least one valid fold range exists (collapsed or expanded).
    pub fn has_folds(&self) -> bool {
        !self.ranges.is_empty()
    }

    /// Whether at least one logical line is currently hidden by a collapsed fold.
    pub fn has_collapsed(&self) -> bool {
        self.hidden_total > 0
    }

    /// Total number of visible logical lines (`line_count - hidden_line_count`).
    pub const fn visible_line_count(&self) -> usize {
        self.line_count.saturating_sub(self.hidden_total)
    }

    /// Total number of hidden logical lines across all merged collapsed bodies.
    pub const fn hidden_line_count(&self) -> usize {
        self.hidden_total
    }

    /// Sorted, disjoint half-open hidden logical line intervals (`start..end`).
    pub fn hidden_intervals(&self) -> &[Range<usize>] {
        &self.hidden
    }

    /// Looks up the sanitized fold range starting at 0-based `start_line`, if any.
    pub fn fold_at(&self, start_line: usize) -> Option<FoldRange> {
        self.index_of(start_line).map(|idx| self.ranges[idx])
    }

    fn index_of(&self, start_line: usize) -> Option<usize> {
        self.ranges.binary_search_by_key(&start_line, |r| r.start_line).ok()
    }

    /// Returns `true` when a fold starts at `start_line` and is currently collapsed.
    pub fn is_collapsed(&self, start_line: usize) -> bool {
        self.fold_at(start_line).is_some_and(|r| r.collapsed)
    }

    /// Returns `true` when 0-based `source_line` is concealed inside a collapsed fold body.
    pub fn is_line_hidden(&self, source_line: usize) -> bool {
        let idx = self.hidden.partition_point(|r| r.end <= source_line);
        self.hidden.get(idx).is_some_and(|r| source_line >= r.start)
    }

    /// Flips the collapsed state of the fold starting at `start_line`.
    ///
    /// Returns `true` if a fold starts at `start_line`.
    pub fn toggle(&mut self, start_line: usize) -> bool {
        self.fold_at(start_line).is_some_and(|r| self.set_collapsed(start_line, !r.collapsed))
    }

    /// Sets the collapsed state of the fold starting at `start_line`.
    ///
    /// Returns `true` if the fold existed and its state changed.
    pub fn set_collapsed(&mut self, start_line: usize, collapsed: bool) -> bool {
        let Some(idx) = self.index_of(start_line).filter(|&idx| self.ranges[idx].collapsed != collapsed) else {
            return false;
        };
        self.ranges[idx].collapsed = collapsed;
        self.rebuild_hidden();
        true
    }

    /// Collapses every fold range in this map.
    pub fn collapse_all(&mut self) {
        self.set_all(true);
    }

    /// Expands every fold range in this map.
    pub fn expand_all(&mut self) {
        self.set_all(false);
    }

    fn set_all(&mut self, collapsed: bool) {
        self.ranges.iter_mut().for_each(|r| r.collapsed = collapsed);
        self.rebuild_hidden();
    }

    /// Maps a 0-based authored `source_line` to its 0-based visible line index.
    ///
    /// Lines inside a collapsed fold body snap up to the enclosing visible header line right
    /// before the hidden interval. Out-of-range lines clamp to the last visible line (or `0` when
    /// `line_count == 0`).
    pub fn source_to_visible_line(&self, source_line: usize) -> usize {
        if self.line_count == 0 {
            return 0;
        }
        let line = source_line.min(self.line_count - 1);
        if self.hidden.is_empty() {
            return line;
        }
        let idx = self.hidden.partition_point(|r| r.end <= line);
        if let Some(r) = self.hidden.get(idx)
            && line >= r.start
        {
            // Snap hidden line back to the visible header line (`r.start - 1`).
            return self.hidden_vis_start[idx].saturating_sub(1);
        }
        let hidden_before = if idx == 0 { 0 } else { self.hidden[idx - 1].end - self.hidden_vis_start[idx - 1] };
        line.saturating_sub(hidden_before)
    }

    /// Maps a 0-based `visible_line` index back to its 0-based authored source line index.
    ///
    /// Out-of-range indices clamp to the last visible source line (or `0` when `line_count == 0`).
    pub fn visible_to_source_line(&self, visible_line: usize) -> usize {
        let vis_count = self.visible_line_count();
        if vis_count == 0 {
            return 0;
        }
        let vis = visible_line.min(vis_count - 1);
        if self.hidden_vis_start.is_empty() {
            return vis;
        }
        let idx = self.hidden_vis_start.partition_point(|&v| v <= vis);
        let hidden_before = if idx == 0 { 0 } else { self.hidden[idx - 1].end - self.hidden_vis_start[idx - 1] };
        vis.saturating_add(hidden_before).min(self.line_count - 1)
    }

    /// Returns all visible 0-based authored source line indices in ascending order.
    pub fn visible_source_lines(&self) -> Vec<usize> {
        let mut out = Vec::with_capacity(self.visible_line_count());
        let mut hidden_idx = 0usize;
        let mut line = 0usize;
        while line < self.line_count {
            if let Some(h) = self.hidden.get(hidden_idx)
                && line >= h.start
            {
                line = h.end;
                hidden_idx += 1;
                continue;
            }
            out.push(line);
            line += 1;
        }
        out
    }

    /// Projects visible 0-based line starts into `out` in one `O(V + F)` pass, matching
    /// `resolve_line_starts`, `Self::visible_source_lines`, and `FoldByteMap::source_to_display_byte`.
    pub(super) fn project_visible_line_starts_into(
        &self,
        source: &str,
        line_starts: &[usize],
        byte_map: Option<&FoldByteMap>,
        out: &mut Vec<usize>,
    ) {
        out.clear();
        let vis_len = self.visible_line_count();
        if vis_len == 0 { return; }
        let owned_starts;
        let raw = if line_starts.is_empty() { owned_starts = source_line_starts(source); owned_starts.as_slice() } else { line_starts };
        out.reserve(vis_len);
        let (base, max_line, source_len) = (raw[0], raw.len() - 1, source.len());
        let clamp = |off: usize| source.floor_char_boundary(off.saturating_sub(base).min(source_len));
        let step = |raw_max: &mut usize, idx: usize| match raw.get(idx) {
            Some(&off) => { *raw_max = (*raw_max).max(off); clamp(*raw_max) }
            None => source_len,
        };
        let (mut raw_max, mut prev_vis, mut hidden_idx, mut span_idx, mut inline_hidden, mut line) =
            (base, 0usize, 0usize, 0usize, 0usize, 0usize);
        while line < self.line_count {
            let next_hidden = self.hidden.get(hidden_idx).filter(|h| h.start < self.line_count);
            let run_end = next_hidden.map_or(self.line_count, |h| h.start);
            while line < run_end {
                prev_vis = step(&mut raw_max, line);
                out.push(match byte_map {
                    Some(bm) => bm.map_monotonic(prev_vis, &mut span_idx),
                    None => prev_vis.saturating_sub(inline_hidden),
                });
                line += 1;
            }
            let Some(h) = next_hidden else { break };
            hidden_idx += 1;
            if byte_map.is_none() && source_len > 0 && h.start > 0 && h.start <= max_line {
                let h_end_incl = (h.end - 1).min(max_line);
                if h_end_incl >= h.start {
                    let h_start_byte = step(&mut raw_max, h.start);
                    let source_start = strip_line_ending(source, prev_vis, h_start_byte);
                    let h_end_byte = if h_end_incl > h.start {
                        raw_max = raw[(h.start + 1)..=h_end_incl].iter().copied().fold(raw_max, usize::max);
                        clamp(raw_max)
                    } else {
                        h_start_byte
                    };
                    let next_byte = step(&mut raw_max, h_end_incl + 1);
                    let source_end = strip_line_ending(source, h_end_byte, next_byte);
                    inline_hidden += source_end.saturating_sub(source_start);
                }
            } else if h.start < raw.len() {
                raw_max = raw[h.start..h.end.min(raw.len())].iter().copied().fold(raw_max, usize::max);
            }
            line = h.end;
        }
    }

    /// Computes canonical sorted, disjoint UTF-8 byte ranges to pass to
    /// [`El::conceal`](rune::El::conceal) so every collapsed body line—including the line break
    /// preceding each hidden span—takes zero height without leaving a phantom trailing blank line.
    pub fn concealed_byte_ranges(&self, source: &str, line_starts: Option<&[usize]>) -> Vec<Range<usize>> {
        if self.hidden.is_empty() || source.is_empty() {
            return Vec::new();
        }
        let starts = resolve_line_starts(source, line_starts);
        self.concealed_byte_ranges_with_starts(source, &starts)
    }

    pub(super) fn concealed_byte_ranges_with_starts(&self, source: &str, starts: &[usize]) -> Vec<Range<usize>> {
        if self.hidden.is_empty() || starts.len() < 2 {
            return Vec::new();
        }
        let max_line = starts.len() - 1;
        let mut out = Vec::with_capacity(self.hidden.len());
        for h in &self.hidden {
            if h.start == 0 || h.start > max_line {
                continue;
            }
            let h_end_incl = (h.end - 1).min(max_line);
            if h_end_incl < h.start {
                continue;
            }
            let byte_start = line_content_end(source, starts, h.start - 1);
            let byte_end = line_content_end(source, starts, h_end_incl);
            if byte_start < byte_end {
                out.push(byte_start..byte_end);
            }
        }
        out
    }

    /// Precomputes an allocation-free `O(log F)` byte-offset index ([`FoldByteMap`]) between
    /// `source` and its fold-projected display text.
    ///
    /// Build once per source or fold revision and reuse across pointer, selection, and layout
    /// lookups instead of calling [`Self::source_to_display_byte`] or
    /// [`Self::display_to_source_byte`] repeatedly.
    pub fn byte_map(&self, source: &str, line_starts: Option<&[usize]>) -> FoldByteMap {
        if self.hidden.is_empty() || source.is_empty() {
            return FoldByteMap::empty(source.len());
        }
        let starts = resolve_line_starts(source, line_starts);
        self.byte_map_with_starts(source, &starts)
    }

    pub(super) fn byte_map_with_starts(&self, source: &str, starts: &[usize]) -> FoldByteMap {
        if self.hidden.is_empty() || source.is_empty() || starts.len() < 2 {
            return FoldByteMap::empty(source.len());
        }
        let max_line = starts.len() - 1;
        let mut spans = Vec::with_capacity(self.hidden.len());
        let mut hidden_after = 0usize;
        for h in &self.hidden {
            if h.start == 0 || h.start > max_line {
                continue;
            }
            let h_end_incl = (h.end - 1).min(max_line);
            if h_end_incl < h.start {
                continue;
            }
            let source_start = line_content_end(source, starts, h.start - 1);
            let source_end = line_content_end(source, starts, h_end_incl);
            if source_start < source_end {
                hidden_after += source_end - source_start;
                spans.push(FoldByteSpan { source_start, source_end, hidden_after });
            }
        }
        FoldByteMap { source_len: source.len(), spans: spans.into_boxed_slice() }
    }

    /// Projects `source` with all collapsed fold byte ranges omitted, matching the displayed text
    /// shaped by [`El::conceal`](rune::El::conceal). Borrows `source` zero-copy when no folds are
    /// collapsed.
    pub fn display_text<'a>(&self, source: &'a str, line_starts: Option<&[usize]>) -> Cow<'a, str> {
        if !self.has_collapsed() {
            return Cow::Borrowed(source);
        }
        self.byte_map(source, line_starts).display_text(source)
    }

    /// Maps an authored UTF-8 `byte` offset in `source` to its displayed UTF-8 byte offset.
    ///
    /// Offsets inside a collapsed fold body snap to the end of the enclosing visible header line.
    /// For repeated lookups (such as pointer or selection mapping), build a [`FoldByteMap`] once
    /// via [`Self::byte_map`] to avoid reallocating concealed byte ranges on each call.
    pub fn source_to_display_byte(&self, source: &str, line_starts: Option<&[usize]>, byte: usize) -> usize {
        let clamped = source.floor_char_boundary(byte.min(source.len()));
        if !self.has_collapsed() {
            return clamped;
        }
        let concealed = self.concealed_byte_ranges(source, line_starts);
        map_source_to_display_byte(&concealed, clamped)
    }

    /// Maps a displayed UTF-8 `display_byte` offset back to its authored UTF-8 byte offset in
    /// `source`.
    ///
    /// At a collapsed fold boundary (`header_end`), returns the end of the visible header line
    /// rather than jumping across the concealed body. For repeated lookups (such as pointer or
    /// selection mapping), build a [`FoldByteMap`] once via [`Self::byte_map`] to avoid
    /// reallocating concealed byte ranges on each call.
    pub fn display_to_source_byte(&self, source: &str, line_starts: Option<&[usize]>, display_byte: usize) -> usize {
        if !self.has_collapsed() {
            return source.floor_char_boundary(display_byte.min(source.len()));
        }
        let concealed = self.concealed_byte_ranges(source, line_starts);
        let raw = map_display_to_source_byte(&concealed, display_byte, source.len());
        source.floor_char_boundary(raw)
    }
}

/// One concealed byte span in a [`FoldByteMap`] paired with its cumulative concealed byte prefix
/// sum so both directions map in `O(log F)` without heap allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FoldByteSpan {
    source_start: usize,
    source_end: usize,
    hidden_after: usize,
}

impl FoldByteSpan {
    /// Displayed UTF-8 byte offset where this concealed span collapses
    /// (`source_start - hidden_before == source_end - hidden_after`).
    #[inline]
    const fn display_start(self) -> usize {
        self.source_end - self.hidden_after
    }
}

/// Precomputed byte-offset projection between an authored source buffer and its fold-projected
/// display text.
///
/// Built once per source or fold revision via [`FoldMap::byte_map`] (or
/// [`FoldByteMap::from_concealed`]) and reused across pointer, selection, and layout queries so
/// [`Self::display_to_source_byte`] and [`Self::source_to_display_byte`] run in `O(log F)` with
/// zero heap allocations.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct FoldByteMap {
    source_len: usize,
    spans: Box<[FoldByteSpan]>,
}

impl FoldByteMap {
    /// Creates an identity [`FoldByteMap`] with no concealed spans for a source of `source_len`
    /// UTF-8 bytes.
    pub fn empty(source_len: usize) -> Self {
        Self { source_len, spans: Box::default() }
    }

    /// Builds a [`FoldByteMap`] for `source` from `concealed` UTF-8 byte ranges.
    ///
    /// Endpoints are clamped to `source.len()` and rounded down to UTF-8 char boundaries
    /// (`str::floor_char_boundary`), matching [`Self::display_text`] and
    /// [`El::conceal`](rune::El::conceal); empty ranges (including sub-character ranges that round
    /// to empty) and out-of-bounds ranges are ignored; unsorted, overlapping, or touching ranges
    /// are normalized into sorted, disjoint spans.
    pub fn from_concealed(source: &str, concealed: &[Range<usize>]) -> Self {
        let source_len = source.len();
        if concealed.is_empty() || source_len == 0 {
            return Self::empty(source_len);
        }
        let mut prev_end = 0usize;
        let mut canonical = true;
        for (idx, r) in concealed.iter().enumerate() {
            if r.start >= r.end
                || r.end > source_len
                || !source.is_char_boundary(r.start)
                || !source.is_char_boundary(r.end)
                || (idx > 0 && r.start <= prev_end)
            {
                canonical = false;
                break;
            }
            prev_end = r.end;
        }
        if canonical {
            let mut hidden_after = 0usize;
            let spans: Box<[FoldByteSpan]> = concealed
                .iter()
                .map(|r| {
                    hidden_after += r.end - r.start;
                    FoldByteSpan { source_start: r.start, source_end: r.end, hidden_after }
                })
                .collect();
            return Self { source_len, spans };
        }

        let mut normalized: Vec<Range<usize>> = concealed
            .iter()
            .filter_map(|r| {
                let s = source.floor_char_boundary(r.start.min(source_len));
                let e = source.floor_char_boundary(r.end.min(source_len));
                (s < e).then_some(s..e)
            })
            .collect();
        if normalized.is_empty() {
            return Self::empty(source_len);
        }
        rune_core::sort::small_sort_unstable_by(&mut normalized, |a, b| (a.start, a.end) < (b.start, b.end));
        let mut spans: Vec<FoldByteSpan> = Vec::with_capacity(normalized.len());
        let mut hidden_after = 0usize;
        for r in normalized {
            if let Some(last) = spans.last_mut()
                && r.start <= last.source_end
            {
                if r.end > last.source_end {
                    hidden_after += r.end - last.source_end;
                    last.source_end = r.end;
                    last.hidden_after = hidden_after;
                }
            } else {
                hidden_after += r.end - r.start;
                spans.push(FoldByteSpan { source_start: r.start, source_end: r.end, hidden_after });
            }
        }
        Self { source_len, spans: spans.into_boxed_slice() }
    }

    /// Authored source length in UTF-8 bytes.
    pub const fn source_len(&self) -> usize {
        self.source_len
    }

    /// Total concealed UTF-8 byte count across all collapsed fold spans.
    pub fn hidden_byte_count(&self) -> usize {
        self.spans.last().map_or(0, |s| s.hidden_after)
    }

    /// Displayed text length in UTF-8 bytes (`source_len - hidden_byte_count`).
    pub fn display_len(&self) -> usize {
        self.source_len.saturating_sub(self.hidden_byte_count())
    }

    /// Number of sorted, disjoint concealed byte spans indexed by this map.
    pub fn span_count(&self) -> usize {
        self.spans.len()
    }

    /// Returns `true` when no bytes are concealed (every mapping is the clamped identity).
    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }

    /// Iterates over the sorted, disjoint concealed UTF-8 byte ranges in ascending order without
    /// heap allocation.
    pub fn concealed_ranges(&self) -> impl ExactSizeIterator<Item = Range<usize>> + DoubleEndedIterator + '_ {
        self.spans.iter().map(|s| s.source_start..s.source_end)
    }

    /// Projects `source` with all concealed spans omitted, borrowing `source` zero-copy when no
    /// bytes are concealed.
    pub fn display_text<'a>(&self, source: &'a str) -> Cow<'a, str> {
        if self.spans.is_empty() {
            return Cow::Borrowed(source);
        }
        let mut out = String::with_capacity(source.len().saturating_sub(self.hidden_byte_count()));
        let mut cursor = 0usize;
        for span in self.spans.iter() {
            let s = source.floor_char_boundary(span.source_start.min(source.len()));
            let e = source.floor_char_boundary(span.source_end.min(source.len()));
            if s >= e {
                continue;
            }
            if cursor < s {
                out.push_str(&source[cursor..s]);
            }
            cursor = cursor.max(e);
        }
        if cursor < source.len() {
            out.push_str(&source[cursor..]);
        }
        Cow::Owned(out)
    }

    /// Maps an authored UTF-8 `source_byte` offset (clamped to [`Self::source_len`]) to its
    /// displayed UTF-8 byte offset in `O(log F)` without heap allocation.
    ///
    /// Offsets strictly inside a concealed span snap to the end of the enclosing visible header
    /// line. Valid UTF-8 char boundaries map identically to [`FoldMap::source_to_display_byte`].
    pub fn source_to_display_byte(&self, source_byte: usize) -> usize {
        let clamped = source_byte.min(self.source_len);
        if self.spans.is_empty() {
            return clamped;
        }
        let idx = self.spans.partition_point(|s| s.source_end <= clamped);
        self.map_at_span(clamped, idx)
    }

    #[inline]
    fn map_monotonic(&self, source_byte: usize, span_idx: &mut usize) -> usize {
        let clamped = source_byte.min(self.source_len);
        while self.spans.get(*span_idx).is_some_and(|s| s.source_end <= clamped) { *span_idx += 1; }
        self.map_at_span(clamped, *span_idx)
    }

    #[inline]
    fn map_at_span(&self, clamped: usize, idx: usize) -> usize {
        let hidden_before = if idx == 0 { 0 } else { self.spans[idx - 1].hidden_after };
        if let Some(span) = self.spans.get(idx) && clamped > span.source_start { return span.display_start(); }
        clamped.saturating_sub(hidden_before)
    }

    /// Maps a displayed UTF-8 `display_byte` offset back to its authored UTF-8 byte offset
    /// (clamped to [`Self::source_len`]) in `O(log F)` without heap allocation.
    ///
    /// At a collapsed fold boundary (`header_end`), returns the end of the visible header line
    /// rather than jumping across the concealed body. Valid UTF-8 char boundaries map identically
    /// to [`FoldMap::display_to_source_byte`].
    pub fn display_to_source_byte(&self, display_byte: usize) -> usize {
        if self.spans.is_empty() {
            return display_byte.min(self.source_len);
        }
        let idx = self.spans.partition_point(|s| s.display_start() < display_byte);
        let hidden = if idx == 0 { 0 } else { self.spans[idx - 1].hidden_after };
        display_byte.saturating_add(hidden).min(self.source_len)
    }
}

/// Maps an authored UTF-8 `source_byte` offset to its displayed UTF-8 byte offset across sorted,
/// disjoint `concealed` byte ranges without heap allocation.
///
/// Runs in `O(F)` over `concealed`. For repeated lookups on large folded buffers, build a
/// [`FoldByteMap`] once via [`FoldMap::byte_map`] for `O(log F)` lookups.
pub fn map_source_to_display_byte(concealed: &[Range<usize>], source_byte: usize) -> usize {
    let mut hidden = 0usize;
    for c in concealed {
        if source_byte <= c.start {
            return source_byte.saturating_sub(hidden);
        }
        if source_byte < c.end {
            return c.start.saturating_sub(hidden);
        }
        hidden += c.end - c.start;
    }
    source_byte.saturating_sub(hidden)
}

/// Maps a displayed UTF-8 `display_byte` offset back to its authored UTF-8 byte offset (clamped
/// to `source_len`) across sorted, disjoint `concealed` byte ranges without heap allocation.
///
/// Runs in `O(F)` over `concealed`. For repeated lookups on large folded buffers, build a
/// [`FoldByteMap`] once via [`FoldMap::byte_map`] for `O(log F)` lookups.
pub fn map_display_to_source_byte(concealed: &[Range<usize>], display_byte: usize, source_len: usize) -> usize {
    let mut hidden = 0usize;
    for c in concealed {
        if display_byte.saturating_add(hidden) <= c.start {
            break;
        }
        hidden += c.end - c.start;
    }
    display_byte.saturating_add(hidden).min(source_len)
}
