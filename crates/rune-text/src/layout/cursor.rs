//! Caret and selection geometry on a laid-out paragraph: cursor rects, hit testing, line
//! edges and moves, and selection boxes.

use crate::*;

mod selection;

#[cfg(test)]
pub(crate) use selection::{take_range_box_cluster_visits, take_range_box_line_visits};

#[cfg(test)]
thread_local! {
    static PRIMARY_X_CLUSTER_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static PRIMARY_X_RUN_START_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
#[cfg(test)] pub(crate) fn take_primary_x_cluster_visits() -> usize { PRIMARY_X_CLUSTER_VISITS.with(|c| c.replace(0)) }
#[cfg(test)] pub(crate) fn take_primary_x_run_start_visits() -> usize { PRIMARY_X_RUN_START_VISITS.with(|c| c.replace(0)) }
use selection::line_stops;
pub(crate) use selection::{
    RangeBoxCache, clamp_adjacent_line_overlaps_by, for_each_pill_box,
    for_each_pill_box_with_lookup, range_boxes_into, range_boxes_unclamped,
};
#[doc(hidden)]
pub use selection::{range_boxes, space_ahead, visual_step};

/// First-party caret position (`byte_index`, `affinity`) on a [`BrokenParagraph`].
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cursor {
    index: usize,
    affinity: crate::Affinity,
}

impl Cursor {
    /// Creates a caret snapped to the cluster containing `index` in `layout` (`O(log G)`).
    pub fn from_byte_index(layout: &BrokenParagraph, index: usize, affinity: crate::Affinity) -> Self {
        let len = layout.text_len();
        if len == 0 {
            return Self { index: 0, affinity: crate::Affinity::Downstream };
        }
        if index >= len {
            return Self { index: len, affinity };
        }
        let snapped = layout.cluster_at_byte(index).map_or(index, |cl| {
            let r = cl.text_range();
            if index > r.start && index < r.end { r.start } else { index }
        });
        Self { index: snapped, affinity }
    }

    #[inline]
    pub fn from_point(layout: &BrokenParagraph, x: f32, y: f32) -> Self {
        cursor_from_point(layout, x, y)
    }

    #[inline] pub const fn index(&self) -> usize { self.index }
    #[inline] pub const fn affinity(&self) -> crate::Affinity { self.affinity }

    #[inline]
    pub fn geometry(&self, layout: &BrokenParagraph, size: f32) -> BoundingBox {
        cursor_geometry(self, layout, size)
    }
}


pub(crate) fn line_has_mixed_dir(line: &LineView<'_>, base_rtl: bool) -> bool {
    line.runs().any(|r| r.is_rtl() != base_rtl)
}

#[inline]
pub(super) fn run_start_x(run: &crate::RunView<'_>) -> f32 {
    run.offset()
}

#[inline]
pub(super) fn line_vertical_bounds(m: &LineMetrics) -> (f64, f64) {
    (m.block_min_coord.min(m.content_block_min_coord) as f64, m.block_max_coord.max(m.content_block_max_coord) as f64)
}

#[inline]
pub(super) fn snap_to_line_cluster(line: &LineView<'_>, at: usize) -> usize {
    for vc in line.visual_clusters() {
        if vc.cluster.is_hard_line_break() {
            continue;
        }
        let r = vc.cluster.text_range();
        if r.start < at && at < r.end {
            return r.start;
        }
    }
    at
}

/// Affinity for a caret at `byte` on `line_ix`: `Upstream` at the end of a soft-wrapped non-final
/// line so the caret stays visually at the end of that line, else `Downstream`.
#[inline]
pub(super) fn trailing_affinity(layout: &BrokenParagraph, line: &LineView<'_>, line_ix: usize, byte: usize) -> crate::Affinity {
    let r = line.text_range();
    if r.start <= r.end && byte == r.end && line.break_reason() != BreakReason::Explicit && line_ix + 1 < layout.len() {
        crate::Affinity::Upstream
    } else {
        crate::Affinity::Downstream
    }
}

/// Byte start of the trailing newline cluster on an explicit-break line, if present.
fn explicit_break_start(line: &LineView<'_>) -> Option<usize> {
    let r = line.text_range();
    if line.break_reason() != BreakReason::Explicit || r.end <= r.start {
        return None;
    }
    let byte = r.end - 1;
    let run = line.runs().find(|run| run.text_range().contains(&byte))?;
    if run.is_rtl() {
        run.visual_clusters()
            .find(|c| c.text_range().contains(&byte))
            .map(|c| c.text_range().start)
    } else {
        run.clusters()
            .find(|c| c.text_range().contains(&byte))
            .map(|c| c.text_range().start)
    }
}

/// Visual line holding byte `at` with `affinity`, resolving line breaks by byte range in
/// `O(log L)` rather than Parley's `visual_clusters` / `is_end_of_line` (which misplaces RTL
/// line-0 byte 0 before an explicit break and wrapped pills).
pub(crate) fn line_for_cursor(layout: &BrokenParagraph, at: usize, affinity: crate::Affinity) -> Option<(usize, LineView<'_>)> {
    let n = layout.len();
    if n == 0 { return None; }
    let matches = |li: usize, line: &LineView<'_>, lr: &std::ops::Range<usize>| -> bool {
        if at < lr.end {
            true
        } else if at == lr.end {
            li + 1 == n || (line.break_reason() != BreakReason::Explicit && affinity == Affinity::Upstream)
        } else {
            false
        }
    };
    let (mut lo, mut hi, mut found) = (0usize, n, None);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let line = layout.get(mid)?;
        let lr = line.text_range();
        if lr.start <= lr.end {
            if matches(mid, &line, &lr) {
                found = Some(mid);
                hi = mid;
            } else {
                lo = mid + 1;
            }
        } else {
            // Rare inline-box-only line (`usize::MAX..0`): probe right within `(mid + 1)..hi`
            // for the first valid text line so normal layouts stay strictly O(log L).
            let mut probe = mid + 1;
            let mut right_valid = None;
            while probe < hi {
                let pline = layout.get(probe)?;
                let plr = pline.text_range();
                if plr.start <= plr.end {
                    right_valid = Some((probe, matches(probe, &pline, &plr)));
                    break;
                }
                probe += 1;
            }
            match right_valid {
                Some((r_idx, true)) => {
                    found = Some(r_idx);
                    hi = mid;
                }
                Some((r_idx, false)) => lo = r_idx + 1,
                None => hi = mid,
            }
        }
    }
    if let Some(li) = found {
        let line = layout.get(li)?;
        let lr = line.text_range();
        if at < lr.end
            && at == lr.start
            && li > 0
            && affinity == Affinity::Upstream
            && let Some(prev) = layout.get(li - 1)
            && prev.break_reason() != BreakReason::Explicit
        {
            return Some((li - 1, prev));
        }
        return Some((li, line));
    }
    let last = n - 1;
    Some((last, layout.get(last)?))
}


/// Primary (enclosing-direction) caret x on `line` at byte `at`, matching UAX #9 and Blink's
/// `BidiAdjustment`: at a boundary between opposite-direction runs, attaches to the lower-level
/// enclosing run; at a line start or end whose adjacent run runs opposite to `base_rtl`, places
/// the caret at the line's leading or trailing edge in `base_rtl`.
pub(super) fn primary_x_on_line(line: &LineView<'_>, base_rtl: bool, at: usize) -> f32 {
    let m = line.metrics();
    let at = snap_to_line_cluster(line, at);
    let mut first_x0: Option<f32> = None;
    let mut last_x1 = 0.0_f32;
    let mut prev: Option<(usize, usize, f32, bool)> = None;
    let mut next: Option<(usize, usize, f32, bool)> = None;
    for (idx, vc) in line
        .visual_clusters()
        .filter(|vc| !vc.cluster.is_hard_line_break())
        .enumerate()
    {
        if first_x0.is_none() {
            first_x0 = Some(vc.x0);
        }
        last_x1 = vc.x1;
        let r = vc.cluster.text_range();
        let rtl = vc.cluster.is_rtl();
        if r.end <= at && prev.is_none_or(|(_, best_end, _, _)| r.end >= best_end) {
            let trailing = if rtl { vc.x0 } else { vc.x1 };
            prev = Some((idx, r.end, trailing, rtl));
        }
        if r.start >= at && next.is_none_or(|(_, best_start, _, _)| r.start < best_start) {
            let leading = if rtl { vc.x1 } else { vc.x0 };
            next = Some((idx, r.start, leading, rtl));
        }
    }
    let Some(first_x0) = first_x0 else {
        return m.inline_min_coord + m.offset;
    };
    match (prev, next) {
        (Some((pi, _, p_trail, p_rtl)), Some((ni, _, n_lead, n_rtl))) => {
            if p_rtl == n_rtl {
                p_trail
            } else {
                // By UAX #9 L2, logically adjacent clusters with opposite directions have
                // `pi > ni` iff their enclosing bidi level is odd (RTL).
                let enclosing_rtl = pi > ni;
                if p_rtl == enclosing_rtl { p_trail } else { n_lead }
            }
        }
        (Some((_, _, p_trail, p_rtl)), None) => {
            if p_rtl == base_rtl { p_trail } else if base_rtl { first_x0 } else { last_x1 }
        }
        (None, Some((_, _, n_lead, n_rtl))) => {
            if n_rtl == base_rtl { n_lead } else if base_rtl { last_x1 } else { first_x0 }
        }
        (None, None) => m.inline_min_coord + m.offset,
    }
}

/// Zero-allocation fast path for [`primary_x_on_line`] on unidirectional lines (every run matches
/// `base_rtl`). Returns `None` if any run or cluster runs opposite to `base_rtl` (mixed bidi) or
/// if an overlapping byte range falls inside a snapped cluster, so callers fall back to
/// [`primary_x_on_line`] with full UAX #9 L2 handling.
fn primary_x_unidirectional(line: &LineView<'_>, base_rtl: bool, at: usize) -> Option<f32> {
    let m = line.metrics();
    let mut prev: Option<(usize, f32)> = None;
    let mut next: Option<(usize, f32)> = None;
    let mut snapped: Option<(usize, f32)> = None;
    for run in line.runs() {
        if run.is_rtl() != base_rtl { return None; }
        let rr = run.text_range();
        if rr.start >= rr.end { continue; }
        let can_snap = snapped.is_none() && rr.start < at && at < rr.end;
        let can_prev = rr.start < at && prev.is_none_or(|(best, _)| rr.end >= best);
        let can_next = prev.is_none() && snapped.is_none() && rr.end > at && next.is_none_or(|(best, _)| rr.start < best);
        if !can_snap && !can_prev && !can_next { continue; }
        #[cfg(test)] PRIMARY_X_RUN_START_VISITS.with(|c| c.set(c.get() + 1));
        let mut cx = run_start_x(&run);
        for cl in run.visual_clusters() {
            #[cfg(test)] PRIMARY_X_CLUSTER_VISITS.with(|c| c.set(c.get() + 1));
            let adv = cl.advance();
            if !cl.is_hard_line_break() {
                if cl.is_rtl() != base_rtl {
                    return None;
                }
                let r = cl.text_range();
                let x0 = cx;
                let x1 = cx + adv;
                let (leading, trailing) = if base_rtl { (x1, x0) } else { (x0, x1) };
                if snapped.is_none() && r.start < at && at < r.end {
                    snapped = Some((r.start, leading));
                }
                if r.end <= at && prev.is_none_or(|(best, _)| r.end >= best) {
                    prev = Some((r.end, trailing));
                }
                if r.start >= at && next.is_none_or(|(best, _)| r.start < best) {
                    next = Some((r.start, leading));
                }
                if (base_rtl && r.end <= at) || (!base_rtl && r.end >= at) { break; }
            }
            cx += adv;
        }
    }
    if let Some((snapped_at, snapped_leading)) = snapped {
        if let Some((best_end, px)) = prev {
            if best_end > snapped_at {
                return None;
            }
            return Some(px);
        }
        return Some(snapped_leading);
    }
    Some(match (prev, next) {
        (Some((_, px)), _) => px,
        (None, Some((_, nx))) => nx,
        (None, None) => m.inline_min_coord + m.offset,
    })
}

/// Resolved base direction of the paragraph owning `line` (accurate on mixed-direction
/// multi-paragraph auto layouts such as `"Hello\nمرحبا"`).
#[inline]
pub(super) fn line_is_rtl(layout: &BrokenParagraph, line: &LineView<'_>) -> bool {
    let r = line.text_range();
    if layout.text_len() == 0 || r.start > r.end {
        return layout.is_rtl();
    }
    layout.shaped.paragraph_level_at_byte(r.start.min(u32::MAX as usize) as u32).is_rtl()
}

/// Primary caret x on `line` at byte `at`, using the zero-allocation unidirectional scan when
/// every run matches the line's paragraph base direction.
#[inline]
fn primary_x(layout: &BrokenParagraph, line: &LineView<'_>, at: usize) -> f32 {
    let base_rtl = line_is_rtl(layout, line);
    primary_x_unidirectional(line, base_rtl, at).unwrap_or_else(|| primary_x_on_line(line, base_rtl, at))
}

/// Caret x on `line` at byte `at`, moving carets outside pill chips and inside leading `SpanBox`
/// padding on `Affinity::Downstream` when inline boxes exist.
#[inline]
fn caret_x_on_line(layout: &BrokenParagraph, line: &LineView<'_>, at: usize, side: Affinity) -> f32 {
    pill_edge(layout, line, at)
        .or_else(|| span_box_edge(layout, line, at, side))
        .unwrap_or_else(|| primary_x(layout, line, at))
}

/// Vertical line-box extent `(block_min_coord, block_max_coord)` in layout device px of the visual
/// line holding `cursor`, matching `TextFlow::line_span` and `TextFlow::block_lines`.
pub(crate) fn line_block_bounds(cursor: &Cursor, layout: &BrokenParagraph) -> Option<(f32, f32)> {
    let (_, line) = line_for_cursor(layout, cursor.index(), cursor.affinity())?;
    let m = line.metrics();
    Some((m.block_min_coord, m.block_max_coord))
}

/// Caret rectangle in layout device px, resolving the line by byte range and affinity and placing
/// bidi boundaries at their primary (enclosing-direction) visual edge. Also adds
/// `line.metrics().inline_min_coord` for indented blocks, moves carets outside pill chips, and
/// places `Affinity::Downstream` carets inside a padded `SpanBox`'s leading edge.
#[doc(hidden)]
pub fn cursor_geometry(cursor: &Cursor, layout: &BrokenParagraph, size: f32) -> BoundingBox {
    let at = cursor.index();
    let Some((_, line)) = line_for_cursor(layout, at, cursor.affinity()) else { return BoundingBox::default(); };
    let m = line.metrics();
    let (y0, y1) = line_vertical_bounds(&m);
    let mut x = caret_x_on_line(layout, &line, at, cursor.affinity());
    let w = if size.is_finite() && size > 0.0 { size } else { 0.0 };
    x = selection::clamp_post_pill_caret_x(layout, &line, at, x, w, &m);
    BoundingBox::new(x, y0 as f32, x + w, y1 as f32)
}

/// Inner (glyph-facing) edge of a padded `SpanBox`'s leading spacer at `at` for a downstream
/// caret; trailing edges already resolve to the inner edge via `primary_x`.
fn span_box_edge(layout: &BrokenParagraph, line: &LineView<'_>, at: usize, side: Affinity) -> Option<f32> {
    if side != Affinity::Downstream { return None; }
    let lead_id = layout.inline_boxes().find(|b| b.index == at && b.id & SPAN_BOX != 0 && b.id & 1 == 0)?.id;
    let lead = line.items().find_map(|it| match it {
        PositionedItem::InlineBox(b) if b.id == lead_id && b.width > 0.0 => Some(b),
        _ => None,
    })?;
    let rtl = line.runs().find(|r| r.text_range().contains(&at)).map_or_else(|| line_is_rtl(layout, line), |r| r.is_rtl());
    Some(if rtl { lead.x } else { lead.x + lead.width })
}

/// The x just outside the pill chip whose label starts or ends at byte `at`, on `line`: after
/// the chip of a pill ending there, else before one starting there.
fn pill_edge(layout: &BrokenParagraph, line: &LineView<'_>, at: usize) -> Option<f32> {
    layout.inline_boxes().next()?;
    let ids: Vec<u64> = layout.inline_boxes().filter(|b| b.index == at && b.id & PILL_BOX != 0).map(|b| b.id).collect();
    if ids.is_empty() { return None; }
    let boxes: Vec<InlineBoxView<'_>> = line.items().filter_map(|it| match it {
        PositionedItem::InlineBox(b) if ids.contains(&b.id) => Some(b),
        _ => None,
    }).collect();
    if let Some(t) = boxes.iter().find(|b| b.id & 1 == 1) { return Some(t.x + t.width); }
    let lead = boxes.first()?;
    // If bidi reordering moved `lead` away from the pill's glyph run, step left from the run.
    let start_byte = layout.inline_boxes().find(|b| b.id == lead.id)?.index;
    let gr_x0 = line.items().find_map(|it| match it {
        PositionedItem::GlyphRun(gr) if gr.run().text_range().contains(&start_byte) => Some(gr.offset()),
        _ => None,
    });
    if let Some(gx) = gr_x0.filter(|&gx| (lead.x + lead.width - gx).abs() >= 1.0) { return Some(gx - lead.width); }
    Some(lead.x)
}

pub(crate) fn line_for_offset(layout: &BrokenParagraph, offset: f32) -> Option<(usize, LineView<'_>)> {
    line_for_offset_in(layout, 0..layout.len(), offset)
}

pub(crate) fn line_for_offset_in(layout: &BrokenParagraph, lines: std::ops::Range<usize>, offset: f32) -> Option<(usize, LineView<'_>)> {
    let end = lines.end.min(layout.len());
    let start = lines.start.min(end);
    if start >= end || offset.is_nan() { return None; }
    let slice = &layout.lines[start..end];
    if offset < slice[0].top {
        return Some((start, layout.get(start)?));
    }
    let rel = slice.partition_point(|l| l.bottom <= offset);
    if rel >= slice.len() {
        return None;
    }
    let rec = slice[rel];
    let best = if offset < rec.top {
        // `offset >= slice[0].top` guarantees `rel > 0` (offset sits in the gap between `rel - 1` and `rel`).
        if rel > 0 && offset - slice[rel - 1].bottom <= rec.top - offset {
            start + rel - 1
        } else {
            start + rel
        }
    } else {
        start + rel
    };
    Some((best, layout.get(best)?))
}

/// Visual line within `start..end` clamped vertically to `[first, last]` for `y`.
fn clamped_line_for_y(layout: &BrokenParagraph, start: usize, end: usize, y: f32) -> Option<(usize, LineView<'_>)> {
    let y = if y.is_nan() { 0.0 } else { y };
    let first = layout.get(start)?;
    if y <= first.metrics().block_min_coord { return Some((start, first)); }
    let last_idx = end - 1;
    let last = layout.get(last_idx)?;
    if y >= last.metrics().block_max_coord { return Some((last_idx, last)); }
    Some(line_for_offset_in(layout, start..end, y).unwrap_or((last_idx, last)))
}

/// Returns the zero-advance placeholder cluster (e.g. `U+2060`) anchored at `index` when an
/// `INLINE_BOX` replaces an authored text run.
#[inline]
pub(super) fn replaced_inline_cluster<'a>(layout: &'a BrokenParagraph, index: usize) -> Option<ClusterView<'a>> {
    let cl = layout.cluster_at_byte(index)?;
    (cl.advance() == 0.0 && cl.text_range().start == index && cl.text_range().end > index).then_some(cl)
}

/// Hit-tests `(x, y)` (layout device px) to a [`Cursor`], accounting for line
/// indentation and pill inline boxes (where Parley's `Cluster::from_point` falls through to the
/// end of the document when a line starts or ends with an inline box, or folds a trailing box's
/// width into the following cluster).
#[doc(hidden)]
pub fn cursor_from_point(layout: &BrokenParagraph, x: f32, y: f32) -> Cursor {
    cursor_from_point_in_lines(layout, 0..layout.len(), x, y)
}

/// Like [`cursor_from_point`], clamped strictly to visual lines inside `lines` (used by
/// multi-column hit-testing so clicks above or below a column never escape into a neighbour).
pub(crate) fn cursor_from_point_in_lines(layout: &BrokenParagraph, lines: std::ops::Range<usize>, x: f32, y: f32) -> Cursor {
    let (x, y) = (if x.is_nan() { 0.0 } else { x }, if y.is_nan() { 0.0 } else { y });
    let end = lines.end.min(layout.len());
    let start = lines.start.min(end);
    if start >= end { return Cursor::from_byte_index(layout, 0, Affinity::Downstream); }
    let first = layout.get(start).unwrap();
    let (fm, fr) = (first.metrics(), first.text_range());
    if !line_is_rtl(layout, &first) && fr.start <= fr.end && y <= fm.block_min_coord && x <= fm.inline_min_coord + fm.offset {
        return Cursor::from_byte_index(layout, fr.start, Affinity::Downstream);
    }
    let last = layout.get(end - 1).unwrap();
    let (lm, lr_last) = (last.metrics(), last.text_range());
    if !line_is_rtl(layout, &last) && lr_last.start <= lr_last.end && y >= lm.block_max_coord && x >= lm.inline_min_coord + lm.offset + lm.advance {
        if let Some(s) = explicit_break_start(&last) { return Cursor::from_byte_index(layout, s, Affinity::Downstream); }
        return Cursor::from_byte_index(layout, lr_last.end, Affinity::Upstream);
    }
    let (line_ix, line) = clamped_line_for_y(layout, start, end, y).unwrap();
    cursor_from_point_on_line(layout, line_ix, line, x)
}

/// True when `x` falls in the leading (left) half of a cluster spanning `[cx, cx + adv]`.
/// Uses `x - cx <= adv * 0.5` to preserve exact `f32` midpoint rounding.
#[inline]
fn cluster_leading_half(x: f32, cx: f32, adv: f32) -> bool {
    x - cx <= adv * 0.5
}

/// Resolves `(byte_index, affinity)` for horizontal coordinate `x` (layout device px) on visual
/// line `line_ix` in a single fused run walk, avoiding full-layout `Cursor::from_byte_index`
/// rescans and redundant per-run `visual_offset()` passes on plain layouts.
fn byte_and_affinity_from_point_on_line(
    layout: &BrokenParagraph,
    line_ix: usize,
    line: &LineView<'_>,
    x: f32,
) -> (usize, crate::Affinity) {
    let rtl = line_is_rtl(layout, line);
    let plain = layout.inline_boxes().next().is_none();
    let (m, r) = (line.metrics(), line.text_range());
    if r.start == r.end {
        if line_ix + 1 == layout.len()
            && (plain || !line.items().any(|it| matches!(it, PositionedItem::InlineBox(_))))
            && line.runs().all(|run| run.visual_clusters().next().is_none())
        {
            return (r.start, Affinity::Downstream);
        }
        return (r.start, Affinity::Upstream);
    }
    // Parley shapes an empty string (`""`) with a synthetic strut space whose line `text_range`
    // stays `0..1` while `layout.text_len() == 0`; `Cursor::from_byte_index` always clamps to
    // `(0, Upstream)` because no real cluster exists.
    if layout.text_len() == 0 {
        return (0, Affinity::Upstream);
    }
    let mixed_dir = || {
        let stops = line_stops(line, rtl);
        let chosen = if x <= stops[0].1 {
            stops[0].0
        } else if x >= stops.last().unwrap().1 {
            stops.last().unwrap().0
        } else {
            stops.windows(2)
                .find_map(|w| (x <= w[1].1).then(|| if x - w[0].1 <= (w[1].1 - w[0].1) * 0.5 { w[0].0 } else { w[1].0 }))
                .unwrap_or_else(|| stops.last().unwrap().0)
        };
        let aff = if chosen == 0 {
            Affinity::Downstream
        } else if line_ix + 1 == layout.len() && chosen >= r.end {
            Affinity::Upstream
        } else {
            trailing_affinity(layout, line, line_ix, chosen)
        };
        (chosen, aff)
    };
    let normalize = |idx: usize, aff: Affinity| -> (usize, Affinity) {
        (idx, if idx == 0 { Affinity::Downstream } else { aff })
    };
    // Left of a right-to-left line is its end, and right of it its start.
    if x <= m.inline_min_coord + m.offset {
        if line_has_mixed_dir(line, rtl) {
            return mixed_dir();
        }
        if rtl {
            if let Some(s) = explicit_break_start(line) {
                return (s, Affinity::Downstream);
            }
            return normalize(r.end, Affinity::Upstream);
        }
        return (r.start, Affinity::Downstream);
    }
    let mut run_offset = m.offset;
    let mut runs = line.runs();
    while let Some(run) = runs.next() {
        if run.is_rtl() != rtl {
            return mixed_dir();
        }
        let mut cx = if plain {
            m.inline_min_coord + run_offset
        } else {
            run_start_x(&run)
        };
        let mut run_adv = 0.0f32;
        for cl in run.visual_clusters() {
            let adv = cl.advance();
            if x <= cx + adv {
                if cl.is_rtl() != rtl || runs.any(|rem| rem.is_rtl() != rtl) {
                    return mixed_dir();
                }
                let leading = cluster_leading_half(x, cx, adv);
                let cr = cl.text_range();
                let (idx, aff) = if rtl {
                    if cl.is_hard_line_break() {
                        (cr.start, Affinity::Downstream)
                    } else if leading {
                        (cr.end, Affinity::Upstream)
                    } else {
                        (cr.start, Affinity::Downstream)
                    }
                } else if leading || cl.is_hard_line_break() {
                    (cr.start, Affinity::Downstream)
                } else {
                    (cr.end, Affinity::Upstream)
                };
                return normalize(idx, aff);
            }
            cx += adv;
            run_adv += adv;
        }
        if plain {
            run_offset += run_adv;
        }
    }
    if rtl {
        return (r.start, Affinity::Downstream);
    }
    if let Some(s) = explicit_break_start(line) {
        return (s, Affinity::Downstream);
    }
    normalize(r.end, Affinity::Upstream)
}

/// Hit-tests horizontal coordinate `x` (layout device px) directly on visual line `line_ix`
/// without scanning unrelated lines in `layout`.
fn cursor_from_point_on_line(layout: &BrokenParagraph, line_ix: usize, line: LineView<'_>, x: f32) -> Cursor {
    let rtl = line_is_rtl(layout, &line);
    let (m, r) = (line.metrics(), line.text_range());
    // Trailing empty line (e.g. after a final `\n`, or an empty layout): match Parley's
    // `Cursor::from_point` EOF `Affinity::Downstream` rather than `from_byte_index`'s `Upstream`.
    // Guard the `items()` / `runs()` scan behind `r.start == r.end && line_ix + 1 == layout.len()`
    // so non-empty and non-final lines short-circuit on two integer comparisons.
    if r.start == r.end
        && line_ix + 1 == layout.len()
        && !line
            .items()
            .any(|it| matches!(it, PositionedItem::InlineBox(_)))
        && line.runs().all(|run| run.visual_clusters().next().is_none())
    {
        return Cursor { index: r.start, affinity: Affinity::Downstream };
    }
    if layout.inline_boxes().next().is_some() {
        for item in line.items() {
            if let PositionedItem::InlineBox(b) = item
                && x >= b.x && x <= b.x + b.width
                && let Some(ib) = layout.inline_boxes().find(|ib| ib.id == b.id)
            {
                if b.id & (PILL_BOX | SPAN_BOX) != 0 {
                    // A replaced pill (`InlineImage` / `El::pill_inline_image`) occupies its whole
                    // visual box inside the leading `PILL_BOX` (`baseline.is_some()`); clicking its
                    // trailing half places the caret after the pill, matching glyph hit-testing.
                    if b.id & PILL_BOX != 0 && b.id & 1 == 0 && ib.baseline.is_some() {
                        let trail_left = line.items().find_map(|it| match it {
                            PositionedItem::InlineBox(t) if t.id == (b.id | 1) => Some(t.x <= b.x),
                            _ => None,
                        }).unwrap_or(rtl);
                        let trailing_half = if trail_left { x < b.x + b.width * 0.5 } else { x > b.x + b.width * 0.5 };
                        if trailing_half && let Some(trail) = layout.inline_boxes().find(|t| t.id == (b.id | 1)) {
                            return Cursor::from_byte_index(layout, trail.index, Affinity::Upstream);
                        }
                    }
                    let aff = if b.id & 1 == 0 { Affinity::Downstream } else { Affinity::Upstream };
                    return Cursor::from_byte_index(layout, ib.index, aff);
                }
                if b.id & INLINE_BOX != 0 {
                    // An inline box replacing an authored run via a zero-advance placeholder cluster
                    // (e.g. U+2060) splits hit-testing at its midpoint so partial drags include it.
                    if let Some(cl) = replaced_inline_cluster(layout, ib.index) {
                        let trailing = if cl.is_rtl() { x < b.x + b.width * 0.5 } else { x > b.x + b.width * 0.5 };
                        if trailing { return Cursor::from_byte_index(layout, cl.text_range().end, Affinity::Upstream); }
                    }
                    return Cursor::from_byte_index(layout, ib.index, trailing_affinity(layout, &line, line_ix, ib.index));
                }
            }
        }
    }
    // A line holding only inline boxes (no glyph runs) reports `usize::MAX..0`; snap to the
    // nearest inline box's byte offset so clicks left or right of it stay in bounds.
    if r.start > r.end {
        let mut box_ids = line.items().filter_map(|it| match it { PositionedItem::InlineBox(b) => Some(b.id), _ => None });
        let edge_box = if x <= m.inline_min_coord + m.offset { box_ids.next() } else { box_ids.last() };
        let idx = edge_box.and_then(|id| layout.inline_boxes().find(|ib| ib.id == id)).map_or(0, |ib| ib.index);
        return Cursor::from_byte_index(layout, idx, Affinity::Downstream);
    }
    let (idx, aff) = byte_and_affinity_from_point_on_line(layout, line_ix, &line, x);
    Cursor::from_byte_index(layout, idx, aff)
}

/// Starting byte of the visual cluster directly under `(x, y)` on a mixed-direction line,
/// used by [`TextFlow::hit`] so double-click word selection picks the clicked cluster even
/// when primary-caret hit-testing maps the boundary to the opposite side of an embedded run.
pub(crate) fn cluster_start_at_point(layout: &BrokenParagraph, x: f32, y: f32) -> Option<usize> {
    cluster_start_at_point_in_lines(layout, 0..layout.len(), x, y)
}

pub(crate) fn cluster_start_at_point_in_lines(layout: &BrokenParagraph, lines: std::ops::Range<usize>, x: f32, y: f32) -> Option<usize> {
    if !x.is_finite() || !y.is_finite() { return None; }
    let end = lines.end.min(layout.len());
    let start = lines.start.min(end);
    if start >= end { return None; }
    let (_, line) = clamped_line_for_y(layout, start, end, y)?;
    if !line_has_mixed_dir(&line, line_is_rtl(layout, &line)) { return None; }
    line.visual_clusters().find(|vc| !vc.cluster.is_hard_line_break() && x >= vc.x0 && x <= vc.x1).map(|vc| vc.cluster.text_range().start)
}

/// Start (`!end`) or end (`end`) byte of the visual line containing `byte`.
#[doc(hidden)]
pub fn line_edge(layout: &BrokenParagraph, byte: usize, end: bool) -> usize {
    line_edge_with_affinity(layout, byte, crate::Affinity::Downstream, end).0
}

/// Start (`!end`) or end (`end`) byte and affinity of the visual line holding `(byte, side)`.
/// Soft-wrapped line ends return `Affinity::Upstream` so the caret stays visually at the end of
/// the wrapped line rather than jumping to the start of the following line.
#[doc(hidden)]
pub fn line_edge_with_affinity(layout: &BrokenParagraph, byte: usize, side: crate::Affinity, end: bool) -> (usize, crate::Affinity) {
    let Some((line_ix, line)) = line_for_cursor(layout, byte, side) else { return (byte, Affinity::Downstream); };
    let r = line.text_range();
    if r.start > r.end { return (byte, Affinity::Downstream); }
    if !end { return (r.start, Affinity::Downstream); }
    if line.break_reason() == BreakReason::Explicit && r.end > r.start {
        (explicit_break_start(&line).unwrap_or(r.end - 1), Affinity::Downstream)
    } else {
        (r.end, trailing_affinity(layout, &line, line_ix, r.end))
    }
}

/// The caret a hit at `x` on line `idx` puts down, at that line's vertical middle: where a run of
/// Up and Down lands.
pub(crate) fn hit_line_middle(layout: &BrokenParagraph, idx: usize, x: f32) -> Option<Cursor> {
    let x = if x.is_nan() { 0.0 } else { x };
    let line = layout.get(idx)?;
    Some(cursor_from_point_on_line(layout, idx, line, x))
}

/// Byte index on the previous (`!down`) or next (`down`) visual line at `goal`'s x (the column
/// a run of Up and Down keeps), else `byte`'s, and that x; the start on the first line moving
/// up, `None` on the last moving down.
#[doc(hidden)]
pub fn move_line(layout: &BrokenParagraph, byte: usize, down: bool, goal: Option<f32>) -> Option<(usize, f32)> {
    if layout.is_empty() { return None; }
    let (idx, line) = line_for_cursor(layout, byte, crate::Affinity::Downstream)?;
    let limit = layout.len() - 1;
    if down && idx >= limit { return None; }
    let plain = layout.inline_boxes().next().is_none();
    let x = match goal.filter(|gx| gx.is_finite()) {
        Some(gx) => gx,
        None => {
            let at = if plain {
                byte
            } else {
                Cursor::from_byte_index(layout, byte, crate::Affinity::Downstream).index()
            };
            caret_x_on_line(layout, &line, at, crate::Affinity::Downstream)
        }
    };
    if !down && idx == 0 { return Some((0, x)); }
    let target_idx = if down { idx + 1 } else { idx - 1 };
    let target_byte = if plain {
        let target_line = layout.get(target_idx)?;
        byte_and_affinity_from_point_on_line(layout, target_idx, &target_line, x).0
    } else {
        hit_line_middle(layout, target_idx, x)?.index()
    };
    Some((target_byte, x))
}

/// Like [`move_line`], but respects `side` affinity on wrapped lines and returns `None` at both
/// the first line moving up and the last line moving down so multi-text callers can cross into
/// adjacent sibling texts.
#[doc(hidden)]
pub fn move_line_strict(layout: &BrokenParagraph, byte: usize, side: crate::Affinity, down: bool, goal: Option<f32>) -> Option<(usize, crate::Affinity, f32)> {
    if layout.is_empty() { return None; }
    let (idx, line) = line_for_cursor(layout, byte, side)?;
    if (!down && idx == 0) || (down && idx + 1 >= layout.len()) { return None; }
    let plain = layout.inline_boxes().next().is_none();
    let x = match goal.filter(|gx| gx.is_finite()) {
        Some(gx) => gx,
        None => {
            let at = if plain {
                byte
            } else {
                Cursor::from_byte_index(layout, byte, side).index()
            };
            caret_x_on_line(layout, &line, at, side)
        }
    };
    let target_idx = if down { idx + 1 } else { idx - 1 };
    if plain {
        let target_line = layout.get(target_idx)?;
        let (target_byte, target_aff) = byte_and_affinity_from_point_on_line(layout, target_idx, &target_line, x);
        Some((target_byte, target_aff, x))
    } else {
        let hit = hit_line_middle(layout, target_idx, x)?;
        Some((hit.index(), hit.affinity(), x))
    }
}

/// Horizontal width of a selected/highlighted line break from font metrics (or line's last run).
pub(crate) fn font_newline_width(fm: &crate::engine::FontMetrics) -> f64 { (fm.ascent as f64 + fm.descent as f64) * 0.25 }
pub(crate) fn newline_width(line: &LineView<'_>, fallback: f32) -> f64 {
    line.runs().last().map_or(fallback as f64, |r| font_newline_width(&r.metrics()))
}

#[cfg(test)]
#[path = "cursor/overlap_tests.rs"]
mod overlap_tests;
#[cfg(test)]
#[path = "cursor_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "cursor/stops_tests.rs"]
mod stops_tests;

#[cfg(test)]
#[path = "cursor/fast_path_tests.rs"]
mod fast_path_tests;

#[cfg(test)]
#[path = "cursor/range_boxes_tests.rs"]
mod range_boxes_tests;
