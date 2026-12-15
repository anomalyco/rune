//! Caret and selection geometry on a laid-out paragraph: cursor rects, hit testing, line
//! edges and moves, and selection boxes.

use crate::*;

mod selection;

#[cfg(test)]
pub(crate) use selection::{take_range_box_cluster_visits, take_range_box_line_visits};
pub(crate) use selection::{
    RangeBoxCache, clamp_adjacent_line_overlaps_by, for_each_pill_box,
    for_each_pill_box_with_lookup, range_boxes_unclamped,
};
#[doc(hidden)]
pub use selection::{range_boxes, space_ahead, visual_step};

#[derive(Clone, Copy)]
pub(super) struct VisCluster {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) x0: f32,
    pub(super) x1: f32,
    pub(super) rtl: bool,
    pub(super) word_boundary: bool,
    pub(super) space: bool,
}

pub(crate) fn line_has_mixed_dir(line: &parley::Line<'_, Ink>, base_rtl: bool) -> bool {
    line.runs().any(|r| r.is_rtl() != base_rtl)
}

#[inline]
pub(super) fn run_start_x(m: &parley::LineMetrics, run: &parley::Run<'_, Ink>) -> f32 {
    m.inline_min_coord + run.visual_clusters().next().and_then(|c| c.visual_offset()).unwrap_or(m.offset)
}

#[inline]
pub(super) fn line_vertical_bounds(m: &parley::LineMetrics) -> (f64, f64) {
    (m.block_min_coord.min(m.content_block_min_coord) as f64, m.block_max_coord.max(m.content_block_max_coord) as f64)
}

#[inline]
pub(super) fn snap_to_cluster(clusters: &[VisCluster], at: usize) -> usize {
    clusters.iter().find(|c| c.start < at && at < c.end).map_or(at, |c| c.start)
}

/// Affinity for a caret at `byte` on `line_ix`: `Upstream` at the end of a soft-wrapped non-final
/// line so the caret stays visually at the end of that line, else `Downstream`.
#[inline]
pub(super) fn trailing_affinity(layout: &Layout<Ink>, line: &parley::Line<'_, Ink>, line_ix: usize, byte: usize) -> parley::layout::Affinity {
    let r = line.text_range();
    if r.start <= r.end && byte == r.end && line.break_reason() != parley::BreakReason::Explicit && line_ix + 1 < layout.len() {
        parley::layout::Affinity::Upstream
    } else {
        parley::layout::Affinity::Downstream
    }
}

/// Byte start of the trailing newline cluster on an explicit-break line, if present.
fn explicit_break_start(line: &parley::Line<'_, Ink>) -> Option<usize> {
    let r = line.text_range();
    if line.break_reason() != parley::BreakReason::Explicit || r.end <= r.start {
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
pub(crate) fn line_for_cursor(layout: &Layout<Ink>, at: usize, affinity: parley::layout::Affinity) -> Option<(usize, parley::Line<'_, Ink>)> {
    use parley::{BreakReason, layout::Affinity};
    let n = layout.len();
    if n == 0 { return None; }
    let matches = |li: usize, line: &parley::Line<'_, Ink>, lr: &std::ops::Range<usize>| -> bool {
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

pub(super) fn line_clusters(line: &parley::Line<'_, Ink>) -> Vec<VisCluster> {
    let m = line.metrics();
    let mut out = Vec::new();
    for run in line.runs() {
        let mut cx = run_start_x(m, &run);
        for cl in run.visual_clusters() {
            let adv = cl.advance();
            if !cl.is_hard_line_break() {
                let r = cl.text_range();
                out.push(VisCluster { start: r.start, end: r.end, x0: cx, x1: cx + adv, rtl: cl.is_rtl(), word_boundary: cl.is_word_boundary(), space: cl.is_space_or_nbsp() });
            }
            cx += adv;
        }
    }
    out
}

/// Primary (enclosing-direction) caret x on `line` at byte `at`, matching UAX #9 and Blink's
/// `BidiAdjustment`: at a boundary between opposite-direction runs, attaches to the lower-level
/// enclosing run; at a line start or end whose adjacent run runs opposite to `base_rtl`, places
/// the caret at the line's leading or trailing edge in `base_rtl`.
pub(super) fn primary_x_on_line(clusters: &[VisCluster], base_rtl: bool, line: &parley::Line<'_, Ink>, at: usize) -> f32 {
    let m = line.metrics();
    if clusters.is_empty() { return m.inline_min_coord + m.offset; }
    let at = snap_to_cluster(clusters, at);
    let prev = clusters.iter().enumerate().filter(|(_, c)| c.end <= at).max_by_key(|(_, c)| c.end);
    let next = clusters.iter().enumerate().filter(|(_, c)| c.start >= at).min_by_key(|(_, c)| c.start);
    let trailing = |c: &VisCluster| if c.rtl { c.x0 } else { c.x1 };
    let leading = |c: &VisCluster| if c.rtl { c.x1 } else { c.x0 };

    match (prev, next) {
        (Some((pi, p)), Some((ni, n))) => {
            if p.rtl == n.rtl {
                trailing(p)
            } else {
                // By UAX #9 L2, logically adjacent clusters with opposite directions have
                // `pi > ni` iff their enclosing bidi level is odd (RTL).
                let enclosing_rtl = pi > ni;
                if p.rtl == enclosing_rtl { trailing(p) } else { leading(n) }
            }
        }
        (Some((_, p)), None) => {
            if p.rtl == base_rtl { trailing(p) } else if base_rtl { clusters.first().unwrap().x0 } else { clusters.last().unwrap().x1 }
        }
        (None, Some((_, n))) => {
            if n.rtl == base_rtl { leading(n) } else if base_rtl { clusters.last().unwrap().x1 } else { clusters.first().unwrap().x0 }
        }
        (None, None) => m.inline_min_coord + m.offset,
    }
}

/// Zero-allocation fast path for [`primary_x_on_line`] on unidirectional lines (every run matches
/// `base_rtl`). Returns `None` if any run or cluster runs opposite to `base_rtl` (mixed bidi) or
/// if an overlapping byte range falls inside a snapped cluster, so callers fall back to
/// [`line_clusters`] + [`primary_x_on_line`] with full UAX #9 L2 handling.
fn primary_x_unidirectional(line: &parley::Line<'_, Ink>, base_rtl: bool, at: usize) -> Option<f32> {
    let m = line.metrics();
    let mut prev: Option<(usize, f32)> = None;
    let mut next: Option<(usize, f32)> = None;
    let mut snapped: Option<(usize, f32)> = None;
    for run in line.runs() {
        if run.is_rtl() != base_rtl {
            return None;
        }
        let mut cx = run_start_x(m, &run);
        for cl in run.visual_clusters() {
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

/// Primary caret x on `line` at byte `at`, using the zero-allocation unidirectional scan when
/// every run matches `layout.is_rtl()`.
#[inline]
fn primary_x(layout: &Layout<Ink>, line: &parley::Line<'_, Ink>, at: usize) -> f32 {
    let base_rtl = layout.is_rtl();
    primary_x_unidirectional(line, base_rtl, at).unwrap_or_else(|| {
        let clusters = line_clusters(line);
        primary_x_on_line(&clusters, base_rtl, line, at)
    })
}

/// Caret x on `line` at byte `at`, moving carets outside pill chips when inline boxes exist.
#[inline]
fn caret_x_on_line(layout: &Layout<Ink>, line: &parley::Line<'_, Ink>, at: usize) -> f32 {
    pill_edge(layout, line, at).unwrap_or_else(|| primary_x(layout, line, at))
}

pub(super) fn line_stops(clusters: &[VisCluster], base_rtl: bool, line: &parley::Line<'_, Ink>) -> Vec<(usize, f32)> {
    if clusters.is_empty() {
        let m = line.metrics();
        return vec![(line.text_range().start, m.inline_min_coord + m.offset)];
    }
    let mut bytes = Vec::with_capacity(clusters.len() + 1);
    for c in clusters { bytes.push(c.start); bytes.push(c.end); }
    bytes.sort_unstable();
    bytes.dedup();
    let mut stops: Vec<(usize, f32)> = bytes.into_iter().map(|b| (b, primary_x_on_line(clusters, base_rtl, line, b))).collect();
    // Byte offsets are deduplicated above, so the `.0` tie-break is total: unstable is exact.
    stops.sort_unstable_by(|a, b| {
        a.1.total_cmp(&b.1).then_with(|| {
            if base_rtl {
                b.0.cmp(&a.0)
            } else {
                a.0.cmp(&b.0)
            }
        })
    });
    stops
}

/// Vertical line-box extent `(block_min_coord, block_max_coord)` in layout device px of the visual
/// line holding `cursor`, matching `TextFlow::line_span` and `TextFlow::block_lines`.
pub(crate) fn line_block_bounds(cursor: &parley::editing::Cursor, layout: &Layout<Ink>) -> Option<(f32, f32)> {
    let (_, line) = line_for_cursor(layout, cursor.index(), cursor.affinity())?;
    let m = line.metrics();
    Some((m.block_min_coord, m.block_max_coord))
}

/// Caret rectangle in layout device px, resolving the line by byte range and affinity and placing
/// bidi boundaries at their primary (enclosing-direction) visual edge. Also adds
/// `line.metrics().inline_min_coord` for indented blocks and moves carets outside pill chips.
#[doc(hidden)]
pub fn cursor_geometry(cursor: &parley::editing::Cursor, layout: &Layout<Ink>, size: f32) -> parley::BoundingBox {
    let at = cursor.index();
    let Some((_, line)) = line_for_cursor(layout, at, cursor.affinity()) else { return parley::BoundingBox::default(); };
    let (y0, y1) = line_vertical_bounds(line.metrics());
    let x = primary_x(layout, &line, at);
    let mut bb = parley::BoundingBox::new(x as f64, y0, (x + size) as f64, y1);
    // Parley puts a caret at a pill's edge against its label, inside the chip: move it outside.
    if let Some(px) = pill_edge(layout, &line, at) {
        let w = bb.x1 - bb.x0;
        bb.x0 = px as f64;
        bb.x1 = bb.x0 + w;
    }
    bb
}

/// The x just outside the pill chip whose label starts or ends at byte `at`, on `line`: after
/// the chip of a pill ending there, else before one starting there.
fn pill_edge(layout: &Layout<Ink>, line: &parley::Line<'_, Ink>, at: usize) -> Option<f32> {
    layout.inline_boxes().next()?;
    let ids: Vec<u64> = layout.inline_boxes().filter(|b| b.index == at && b.id & PILL_BOX != 0).map(|b| b.id).collect();
    if ids.is_empty() { return None; }
    let boxes: Vec<parley::PositionedInlineBox> = line.items().filter_map(|it| match it {
        PositionedLayoutItem::InlineBox(b) if ids.contains(&b.id) => Some(b),
        _ => None,
    }).collect();
    if let Some(t) = boxes.iter().find(|b| b.id & 1 == 1) { return Some(t.x + t.width); }
    let lead = boxes.first()?;
    // If bidi reordering moved `lead` away from the pill's glyph run, step left from the run.
    let start_byte = layout.inline_boxes().find(|b| b.id == lead.id)?.index;
    let gr_x0 = line.items().find_map(|it| match it {
        PositionedLayoutItem::GlyphRun(gr) if gr.run().text_range().contains(&start_byte) => Some(gr.offset()),
        _ => None,
    });
    if let Some(gx) = gr_x0.filter(|&gx| (lead.x + lead.width - gx).abs() >= 1.0) { return Some(gx - lead.width); }
    Some(lead.x)
}

pub(crate) fn line_for_offset(layout: &Layout<Ink>, offset: f32) -> Option<(usize, parley::Line<'_, Ink>)> {
    line_for_offset_in(layout, 0..layout.len(), offset)
}

pub(crate) fn line_for_offset_in(layout: &Layout<Ink>, lines: std::ops::Range<usize>, offset: f32) -> Option<(usize, parley::Line<'_, Ink>)> {
    let end = lines.end.min(layout.len());
    let start = lines.start.min(end);
    if start >= end { return None; }
    let first = layout.get(start)?;
    if offset < first.metrics().block_min_coord { return Some((start, first)); }
    let mut prev: Option<(usize, f32)> = None;
    for i in start..end {
        let Some(line) = layout.get(i) else { break };
        let m = line.metrics();
        if offset < m.block_min_coord {
            let best = match prev { Some((pi, pmax)) if offset - pmax <= m.block_min_coord - offset => pi, _ => i };
            return Some((best, layout.get(best)?));
        }
        if offset < m.block_max_coord { return Some((i, line)); }
        prev = Some((i, m.block_max_coord));
    }
    None
}

/// Visual line within `start..end` clamped vertically to `[first, last]` for `y`.
fn clamped_line_for_y(layout: &Layout<Ink>, start: usize, end: usize, y: f32) -> Option<(usize, parley::Line<'_, Ink>)> {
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
pub(super) fn replaced_inline_cluster<'a>(layout: &'a Layout<Ink>, index: usize) -> Option<parley::Cluster<'a, Ink>> {
    let cl = parley::Cluster::from_byte_index(layout, index)?;
    (cl.advance() == 0.0 && cl.text_range().start == index && cl.text_range().end > index).then_some(cl)
}

/// Hit-tests `(x, y)` (layout device px) to a [`parley::editing::Cursor`], accounting for line
/// indentation and pill inline boxes (where Parley's `Cluster::from_point` falls through to the
/// end of the document when a line starts or ends with an inline box, or folds a trailing box's
/// width into the following cluster).
#[doc(hidden)]
pub fn cursor_from_point(layout: &Layout<Ink>, x: f32, y: f32) -> parley::editing::Cursor {
    let rtl = layout.is_rtl();
    if layout.inline_boxes().next().is_none()
        && layout.lines().all(|l| l.metrics().inline_min_coord == 0.0 && !line_has_mixed_dir(&l, rtl))
    {
        return parley::editing::Cursor::from_point(layout, x, y);
    }
    cursor_from_point_in_lines(layout, 0..layout.len(), x, y)
}

/// Like [`cursor_from_point`], clamped strictly to visual lines inside `lines` (used by
/// multi-column hit-testing so clicks above or below a column never escape into a neighbour).
pub(crate) fn cursor_from_point_in_lines(layout: &Layout<Ink>, lines: std::ops::Range<usize>, x: f32, y: f32) -> parley::editing::Cursor {
    use parley::{editing::Cursor, layout::Affinity};
    let end = lines.end.min(layout.len());
    let start = lines.start.min(end);
    if start >= end { return Cursor::from_byte_index(layout, 0, Affinity::Downstream); }
    let rtl = layout.is_rtl();
    let first = layout.get(start).unwrap();
    let (fm, fr) = (first.metrics(), first.text_range());
    if !rtl && fr.start <= fr.end && y <= fm.block_min_coord && x <= fm.inline_min_coord + fm.offset {
        return Cursor::from_byte_index(layout, fr.start, Affinity::Downstream);
    }
    let last = layout.get(end - 1).unwrap();
    let (lm, lr_last) = (last.metrics(), last.text_range());
    if !rtl && lr_last.start <= lr_last.end && y >= lm.block_max_coord && x >= lm.inline_min_coord + lm.offset + lm.advance {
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
    layout: &Layout<Ink>,
    line_ix: usize,
    line: &parley::Line<'_, Ink>,
    x: f32,
) -> (usize, parley::layout::Affinity) {
    use parley::layout::Affinity;
    let rtl = layout.is_rtl();
    let plain = layout.inline_boxes().next().is_none();
    let (m, r) = (line.metrics(), line.text_range());
    if r.start == r.end {
        if line_ix + 1 == layout.len()
            && (plain || !line.items().any(|it| matches!(it, PositionedLayoutItem::InlineBox(_))))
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
        let clusters = line_clusters(line);
        let stops = line_stops(&clusters, rtl, line);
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
            run_start_x(m, &run)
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
fn cursor_from_point_on_line(layout: &Layout<Ink>, line_ix: usize, line: parley::Line<'_, Ink>, x: f32) -> parley::editing::Cursor {
    use parley::{editing::Cursor, layout::Affinity};
    let rtl = layout.is_rtl();
    let (m, r) = (line.metrics(), line.text_range());
    // Trailing empty line (e.g. after a final `\n`, or an empty layout): match Parley's
    // `Cursor::from_point` EOF `Affinity::Downstream` rather than `from_byte_index`'s `Upstream`.
    // Guard the `items()` / `runs()` scan behind `r.start == r.end && line_ix + 1 == layout.len()`
    // so non-empty and non-final lines short-circuit on two integer comparisons.
    if r.start == r.end
        && line_ix + 1 == layout.len()
        && !line
            .items()
            .any(|it| matches!(it, PositionedLayoutItem::InlineBox(_)))
        && line.runs().all(|run| run.visual_clusters().next().is_none())
    {
        return Cursor::from_point(layout, 0.0, f32::INFINITY);
    }
    if layout.inline_boxes().next().is_some() {
        for item in line.items() {
            if let PositionedLayoutItem::InlineBox(b) = item
                && x >= b.x && x <= b.x + b.width
                && let Some(ib) = layout.inline_boxes().find(|ib| ib.id == b.id)
            {
                if b.id & (PILL_BOX | SPAN_BOX) != 0 {
                    // A replaced pill (`InlineImage` / `El::pill_inline_image`) occupies its whole
                    // visual box inside the leading `PILL_BOX` (`baseline.is_some()`); clicking its
                    // trailing half places the caret after the pill, matching glyph hit-testing.
                    if b.id & PILL_BOX != 0 && b.id & 1 == 0 && ib.baseline.is_some() {
                        let trail_left = line.items().find_map(|it| match it {
                            PositionedLayoutItem::InlineBox(t) if t.id == (b.id | 1) => Some(t.x <= b.x),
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
        let mut box_ids = line.items().filter_map(|it| match it { PositionedLayoutItem::InlineBox(b) => Some(b.id), _ => None });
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
pub(crate) fn cluster_start_at_point(layout: &Layout<Ink>, x: f32, y: f32) -> Option<usize> {
    cluster_start_at_point_in_lines(layout, 0..layout.len(), x, y)
}

pub(crate) fn cluster_start_at_point_in_lines(layout: &Layout<Ink>, lines: std::ops::Range<usize>, x: f32, y: f32) -> Option<usize> {
    let end = lines.end.min(layout.len());
    let start = lines.start.min(end);
    if start >= end { return None; }
    let (_, line) = clamped_line_for_y(layout, start, end, y)?;
    if !line_has_mixed_dir(&line, layout.is_rtl()) { return None; }
    line_clusters(&line).into_iter().find(|c| x >= c.x0 && x <= c.x1).map(|c| c.start)
}

/// Start (`!end`) or end (`end`) byte of the visual line containing `byte`.
#[doc(hidden)]
pub fn line_edge(layout: &Layout<Ink>, byte: usize, end: bool) -> usize {
    line_edge_with_affinity(layout, byte, parley::layout::Affinity::Downstream, end).0
}

/// Start (`!end`) or end (`end`) byte and affinity of the visual line holding `(byte, side)`.
/// Soft-wrapped line ends return `Affinity::Upstream` so the caret stays visually at the end of
/// the wrapped line rather than jumping to the start of the following line.
#[doc(hidden)]
pub fn line_edge_with_affinity(layout: &Layout<Ink>, byte: usize, side: parley::layout::Affinity, end: bool) -> (usize, parley::layout::Affinity) {
    use parley::{BreakReason, layout::Affinity};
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
pub(crate) fn hit_line_middle(layout: &Layout<Ink>, idx: usize, x: f32) -> Option<parley::editing::Cursor> {
    let line = layout.get(idx)?;
    Some(cursor_from_point_on_line(layout, idx, line, x))
}

/// Byte index on the previous (`!down`) or next (`down`) visual line at `goal`'s x (the column
/// a run of Up and Down keeps), else `byte`'s, and that x; the start on the first line moving
/// up, `None` on the last moving down.
#[doc(hidden)]
pub fn move_line(layout: &Layout<Ink>, byte: usize, down: bool, goal: Option<f32>) -> Option<(usize, f32)> {
    if layout.is_empty() { return None; }
    let (idx, line) = line_for_cursor(layout, byte, parley::layout::Affinity::Downstream)?;
    let limit = layout.len() - 1;
    if down && idx >= limit { return None; }
    let plain = layout.inline_boxes().next().is_none();
    let x = match goal {
        Some(gx) => gx,
        None => {
            let at = if plain {
                byte
            } else {
                parley::editing::Cursor::from_byte_index(layout, byte, parley::layout::Affinity::Downstream).index()
            };
            caret_x_on_line(layout, &line, at)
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
pub fn move_line_strict(layout: &Layout<Ink>, byte: usize, side: parley::layout::Affinity, down: bool, goal: Option<f32>) -> Option<(usize, parley::layout::Affinity, f32)> {
    if layout.is_empty() { return None; }
    let (idx, line) = line_for_cursor(layout, byte, side)?;
    if (!down && idx == 0) || (down && idx + 1 >= layout.len()) { return None; }
    let plain = layout.inline_boxes().next().is_none();
    let x = match goal {
        Some(gx) => gx,
        None => {
            let at = if plain {
                byte
            } else {
                parley::editing::Cursor::from_byte_index(layout, byte, side).index()
            };
            caret_x_on_line(layout, &line, at)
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
pub(crate) fn font_newline_width(fm: &parley::FontMetrics) -> f64 { (fm.ascent as f64 + fm.descent as f64) * 0.25 }
pub(crate) fn newline_width(line: &parley::Line<'_, Ink>, fallback: f32) -> f64 {
    line.runs().last().map_or(fallback as f64, |r| font_newline_width(r.font_metrics()))
}

#[cfg(test)]
#[path = "cursor/overlap_tests.rs"]
mod overlap_tests;
#[cfg(test)]
#[path = "cursor_tests.rs"]
mod tests;

#[cfg(test)]
mod fast_path_tests {
    use super::*;
    use parley::{BreakReason, layout::Affinity};

    fn linear_line_for_cursor(
        layout: &Layout<Ink>,
        at: usize,
        affinity: Affinity,
    ) -> Option<usize> {
        let n = layout.len();
        if n == 0 { return None; }
        for (li, line) in layout.lines().enumerate() {
            let lr = line.text_range();
            if lr.start > lr.end { continue; }
            if at < lr.end {
                if at == lr.start && li > 0 && affinity == Affinity::Upstream
                    && let Some(prev) = layout.get(li - 1) && prev.break_reason() != BreakReason::Explicit
                {
                    return Some(li - 1);
                }
                return Some(li);
            }
            if at == lr.end {
                if li + 1 < n {
                    if line.break_reason() != BreakReason::Explicit && affinity == Affinity::Upstream {
                        return Some(li);
                    }
                    continue;
                }
                return Some(li);
            }
        }
        Some(n - 1)
    }

    #[test]
    fn binary_line_for_cursor_and_direct_hit_match_reference_across_all_shapes() {
        let mut ts = TextSystem::default();
        let style = TextStyle::new(14.0, 400.0);

        let ltr_multi = "fi office   \nshort\n\nline with trailing spaces   \n";
        let wrapped = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron";
        let rtl_mixed = "مرحبا Hello 123\nالشحنة world وصلت\nنهاية\n";
        let rtl_pure = "تمام يا أستاذ هذا نص عربي طويل يلتف على أكثر من سطر بدون فواصل صريحة";
        // Independent pre-optimization reference walking `line.runs()` + `Cursor::from_byte_index`.
        fn reference_point_on_plain_line(
            layout: &Layout<Ink>,
            line_ix: usize,
            line: &parley::Line<'_, Ink>,
            x: f32,
        ) -> (usize, Affinity) {
            use parley::editing::Cursor;
            let rtl = layout.is_rtl();
            let (m, r) = (line.metrics(), line.text_range());
            if r.start == r.end
                && line_ix + 1 == layout.len()
                && line.runs().all(|run| run.visual_clusters().next().is_none())
            {
                let c = Cursor::from_point(layout, 0.0, f32::INFINITY);
                return (c.index(), c.affinity());
            }
            if line_has_mixed_dir(line, rtl) {
                let clusters = line_clusters(line);
                let stops = line_stops(&clusters, rtl, line);
                let chosen = if x <= stops[0].1 {
                    stops[0].0
                } else if x >= stops.last().unwrap().1 {
                    stops.last().unwrap().0
                } else {
                    stops
                        .windows(2)
                        .find_map(|w| {
                            (x <= w[1].1).then(|| {
                                if x - w[0].1 <= (w[1].1 - w[0].1) * 0.5 { w[0].0 } else { w[1].0 }
                            })
                        })
                        .unwrap_or_else(|| stops.last().unwrap().0)
                };
                let c = Cursor::from_byte_index(layout, chosen, trailing_affinity(layout, line, line_ix, chosen));
                return (c.index(), c.affinity());
            }
            let explicit_start = || {
                if line.break_reason() == BreakReason::Explicit && r.end > r.start {
                    parley::Cluster::from_byte_index(layout, r.end - 1).map(|c| c.text_range().start)
                } else {
                    None
                }
            };
            if x <= m.inline_min_coord + m.offset {
                let c = if rtl {
                    if let Some(s) = explicit_start() {
                        Cursor::from_byte_index(layout, s, Affinity::Downstream)
                    } else {
                        Cursor::from_byte_index(layout, r.end, Affinity::Upstream)
                    }
                } else {
                    Cursor::from_byte_index(layout, r.start, Affinity::Downstream)
                };
                return (c.index(), c.affinity());
            }
            for run in line.runs() {
                let mut cx = run_start_x(m, &run);
                for cl in run.visual_clusters() {
                    let adv = cl.advance();
                    if x <= cx + adv {
                        let leading = cluster_leading_half(x, cx, adv);
                        let (idx, aff) = if cl.is_rtl() {
                            if cl.is_hard_line_break() {
                                (cl.text_range().start, Affinity::Downstream)
                            } else if leading {
                                (cl.text_range().end, Affinity::Upstream)
                            } else {
                                (cl.text_range().start, Affinity::Downstream)
                            }
                        } else if leading || cl.is_hard_line_break() {
                            (cl.text_range().start, Affinity::Downstream)
                        } else {
                            (cl.text_range().end, Affinity::Upstream)
                        };
                        let c = Cursor::from_byte_index(layout, idx, aff);
                        return (c.index(), c.affinity());
                    }
                    cx += adv;
                }
            }
            let c = if rtl {
                Cursor::from_byte_index(layout, r.start, Affinity::Downstream)
            } else if let Some(s) = explicit_start() {
                Cursor::from_byte_index(layout, s, Affinity::Downstream)
            } else {
                Cursor::from_byte_index(layout, r.end, Affinity::Upstream)
            };
            (c.index(), c.affinity())
        }

        let emoji_lig = "fi fl 👨‍👩‍👧‍👦 café 👍🏽\nnext line\n";
        let empty = "";
        let neg_track_text = "tight tracking across multiple runs\nsecond line";
        let neg_track_style = TextStyle::new(14.0, 400.0).tracking(-6.0);

        let layouts: Vec<(&str, Rc<Layout<Ink>>, usize)> = vec![
            ("ltr_multi", ts.layout_rich(ltr_multi, &[], style, 2.0, Some(600.0)), ltr_multi.len()),
            ("wrapped", ts.layout_rich(wrapped, &[], style, 2.0, Some(150.0)), wrapped.len()),
            ("rtl_mixed", ts.layout_rich_with(rtl_mixed, &[], style, 2.0, Some(600.0), RichLayoutOptions::new().direction(Direction::Auto)), rtl_mixed.len()),
            ("rtl_pure", ts.layout_rich_with(rtl_pure, &[], style, 2.0, Some(220.0), RichLayoutOptions::new().direction(Direction::Auto)), rtl_pure.len()),
            ("emoji_lig", ts.layout_rich(emoji_lig, &[], style, 2.0, Some(600.0)), emoji_lig.len()),
            ("neg_track", ts.layout_rich(neg_track_text, &[], neg_track_style, 2.0, Some(600.0)), neg_track_text.len()),
            ("empty", ts.layout_rich(empty, &[], style, 2.0, Some(300.0)), empty.len()),
            (
                "inline_box_only_line",
                ts.layout_inline_with(
                    "top\n\nbottom",
                    &[],
                    &[InlineBoxRun { at: 4, slot: InlineBox::new(36.0, 16.0), child: 0 }],
                    style,
                    1.0,
                    Some(200.0),
                    RichLayoutOptions::default(),
                ),
                "top\n\nbottom".len(),
            ),
        ];

        for (label, l, text_len) in &layouts {
            // Verify binary-search `line_for_cursor` matches linear scan on every byte + past EOF.
            for byte in 0..=(text_len + 2) {
                for aff in [Affinity::Downstream, Affinity::Upstream] {
                    let got = line_for_cursor(l, byte, aff).map(|(i, _)| i);
                    let want = linear_line_for_cursor(l, byte, aff);
                    assert_eq!(got, want, "{label}: line_for_cursor mismatch at byte={byte} aff={aff:?}");
                }
            }

            // Verify `byte_and_affinity_from_point_on_line` matches the independent reference across all x.
            if l.inline_boxes().next().is_none() {
                let max_x = l.full_width().max(l.width()) + 40.0;
                for li in 0..l.len() {
                    let line = l.get(li).unwrap();
                    for step in 0..=32 {
                        let x = -20.0 + (max_x + 20.0) * (step as f32 / 32.0);
                        let direct = byte_and_affinity_from_point_on_line(l, li, &line, x);
                        let reference = reference_point_on_plain_line(l, li, &line, x);
                        assert_eq!(direct, reference, "{label}: line={li} x={x:.2} mismatch");
                    }
                }
            }
        }
    }
}
