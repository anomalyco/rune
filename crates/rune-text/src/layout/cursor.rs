//! Caret and selection geometry on a laid-out paragraph: cursor rects, hit testing, line
//! edges and moves, and selection boxes.

use crate::*;

#[derive(Clone, Copy)]
struct VisCluster {
    start: usize,
    end: usize,
    x0: f32,
    x1: f32,
    rtl: bool,
    word_boundary: bool,
    space: bool,
}

pub(crate) fn line_has_mixed_dir(line: &parley::Line<'_, Ink>, base_rtl: bool) -> bool {
    line.runs().any(|r| r.is_rtl() != base_rtl)
}

/// Visual line holding byte `at` with `affinity`, resolving line breaks by byte range rather than
/// Parley's `visual_clusters` / `is_end_of_line` (which misplaces RTL line-0 byte 0 before an
/// explicit break and wrapped pills).
pub(crate) fn line_for_cursor(
    layout: &Layout<Ink>,
    at: usize,
    affinity: parley::layout::Affinity,
) -> Option<(usize, parley::Line<'_, Ink>)> {
    use parley::{BreakReason, layout::Affinity};
    let n = layout.len();
    if n == 0 {
        return None;
    }
    for (li, line) in layout.lines().enumerate() {
        let lr = line.text_range();
        if lr.start > lr.end {
            continue;
        }
        if at < lr.end {
            if at == lr.start
                && li > 0
                && affinity == Affinity::Upstream
                && let Some(prev) = layout.get(li - 1)
                && prev.break_reason() != BreakReason::Explicit
            {
                return Some((li - 1, prev));
            }
            return Some((li, line));
        }
        if at == lr.end {
            if li + 1 < n {
                if line.break_reason() != BreakReason::Explicit && affinity == Affinity::Upstream {
                    return Some((li, line));
                }
                continue;
            }
            return Some((li, line));
        }
    }
    let last = n - 1;
    Some((last, layout.get(last)?))
}

fn line_clusters(line: &parley::Line<'_, Ink>) -> Vec<VisCluster> {
    let m = line.metrics();
    let mut out = Vec::new();
    for run in line.runs() {
        let mut cx = m.inline_min_coord
            + run.visual_clusters().next().and_then(|c| c.visual_offset()).unwrap_or(m.offset);
        for cl in run.visual_clusters() {
            let adv = cl.advance();
            if !cl.is_hard_line_break() {
                let r = cl.text_range();
                out.push(VisCluster {
                    start: r.start,
                    end: r.end,
                    x0: cx,
                    x1: cx + adv,
                    rtl: cl.is_rtl(),
                    word_boundary: cl.is_word_boundary(),
                    space: cl.is_space_or_nbsp(),
                });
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
fn primary_x_on_line(
    clusters: &[VisCluster],
    base_rtl: bool,
    line: &parley::Line<'_, Ink>,
    at: usize,
) -> f32 {
    let m = line.metrics();
    if clusters.is_empty() {
        return m.inline_min_coord + m.offset;
    }
    let at = clusters.iter().find(|c| c.start < at && at < c.end).map_or(at, |c| c.start);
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
            if p.rtl == base_rtl {
                trailing(p)
            } else if base_rtl {
                clusters.first().unwrap().x0
            } else {
                clusters.last().unwrap().x1
            }
        }
        (None, Some((_, n))) => {
            if n.rtl == base_rtl {
                leading(n)
            } else if base_rtl {
                clusters.last().unwrap().x1
            } else {
                clusters.first().unwrap().x0
            }
        }
        (None, None) => m.inline_min_coord + m.offset,
    }
}

fn line_stops(
    clusters: &[VisCluster],
    base_rtl: bool,
    line: &parley::Line<'_, Ink>,
) -> Vec<(usize, f32)> {
    if clusters.is_empty() {
        let m = line.metrics();
        return vec![(line.text_range().start, m.inline_min_coord + m.offset)];
    }
    let mut bytes = Vec::with_capacity(clusters.len() + 1);
    for c in clusters {
        bytes.push(c.start);
        bytes.push(c.end);
    }
    bytes.sort_unstable();
    bytes.dedup();
    let mut stops: Vec<(usize, f32)> = bytes
        .into_iter()
        .map(|b| (b, primary_x_on_line(clusters, base_rtl, line, b)))
        .collect();
    stops.sort_by(|a, b| {
        a.1.total_cmp(&b.1)
            .then_with(|| if base_rtl { b.0.cmp(&a.0) } else { a.0.cmp(&b.0) })
    });
    stops
}

/// Vertical line-box extent `(block_min_coord, block_max_coord)` in layout device px of the visual
/// line holding `cursor`, matching `TextFlow::line_span` and `TextFlow::block_lines`.
pub(crate) fn line_block_bounds(
    cursor: &parley::editing::Cursor,
    layout: &Layout<Ink>,
) -> Option<(f32, f32)> {
    let (_, line) = line_for_cursor(layout, cursor.index(), cursor.affinity())?;
    let m = line.metrics();
    Some((m.block_min_coord, m.block_max_coord))
}

/// Caret rectangle in layout device px, resolving the line by byte range and affinity and placing
/// bidi boundaries at their primary (enclosing-direction) visual edge. Also adds
/// `line.metrics().inline_min_coord` for indented blocks and moves carets outside pill chips.
#[doc(hidden)]
pub fn cursor_geometry(
    cursor: &parley::editing::Cursor,
    layout: &Layout<Ink>,
    size: f32,
) -> parley::BoundingBox {
    let at = cursor.index();
    let Some((_, line)) = line_for_cursor(layout, at, cursor.affinity()) else {
        return parley::BoundingBox::default();
    };
    let m = line.metrics();
    let clusters = line_clusters(&line);
    let x = primary_x_on_line(&clusters, layout.is_rtl(), &line, at);
    let mut bb = parley::BoundingBox::new(
        x as f64,
        m.block_min_coord.min(m.content_block_min_coord) as f64,
        (x + size) as f64,
        m.block_max_coord.max(m.content_block_max_coord) as f64,
    );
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
    let ids: Vec<u64> = layout.inline_boxes().filter(|b| b.index == at && b.id & PILL_BOX != 0).map(|b| b.id).collect();
    if ids.is_empty() {
        return None;
    }
    let boxes: Vec<parley::PositionedInlineBox> = line
        .items()
        .filter_map(|it| match it {
            PositionedLayoutItem::InlineBox(b) if ids.contains(&b.id) => Some(b),
            _ => None,
        })
        .collect();
    if let Some(t) = boxes.iter().find(|b| b.id & 1 == 1) {
        return Some(t.x + t.width);
    }
    let lead = boxes.first()?;
    // If bidi reordering moved `lead` away from the pill's glyph run, step left from the run.
    let start_byte = layout.inline_boxes().find(|b| b.id == lead.id)?.index;
    let gr_x0 = line.items().find_map(|it| match it {
        PositionedLayoutItem::GlyphRun(gr) if gr.run().text_range().contains(&start_byte) => Some(gr.offset()),
        _ => None,
    });
    if let Some(gx) = gr_x0.filter(|&gx| (lead.x + lead.width - gx).abs() >= 1.0) {
        return Some(gx - lead.width);
    }
    Some(lead.x)
}

pub(crate) fn line_for_offset(layout: &Layout<Ink>, offset: f32) -> Option<(usize, parley::Line<'_, Ink>)> {
    line_for_offset_in(layout, 0..layout.len(), offset)
}

pub(crate) fn line_for_offset_in(
    layout: &Layout<Ink>,
    lines: std::ops::Range<usize>,
    offset: f32,
) -> Option<(usize, parley::Line<'_, Ink>)> {
    let end = lines.end.min(layout.len());
    let start = lines.start.min(end);
    if start >= end {
        return None;
    }
    let first = layout.get(start)?;
    if offset < first.metrics().block_min_coord {
        return Some((start, first));
    }
    let mut prev: Option<(usize, f32)> = None;
    for i in start..end {
        let Some(line) = layout.get(i) else { break };
        let m = line.metrics();
        if offset < m.block_min_coord {
            let best = match prev {
                Some((pi, pmax)) if offset - pmax <= m.block_min_coord - offset => pi,
                _ => i,
            };
            return Some((best, layout.get(best)?));
        }
        if offset < m.block_max_coord {
            return Some((i, line));
        }
        prev = Some((i, m.block_max_coord));
    }
    None
}

/// Hit-tests `(x, y)` (layout device px) to a [`parley::editing::Cursor`], accounting for line
/// indentation and pill inline boxes (where Parley's `Cluster::from_point` falls through to the
/// end of the document when a line starts or ends with an inline box, or folds a trailing box's
/// width into the following cluster).
#[doc(hidden)]
pub fn cursor_from_point(layout: &Layout<Ink>, x: f32, y: f32) -> parley::editing::Cursor {
    let rtl = layout.is_rtl();
    let mixed = layout.lines().any(|l| line_has_mixed_dir(&l, rtl));
    if !mixed && layout.inline_boxes().next().is_none() && layout.lines().all(|l| l.metrics().inline_min_coord == 0.0) {
        return parley::editing::Cursor::from_point(layout, x, y);
    }
    cursor_from_point_in_lines(layout, 0..layout.len(), x, y)
}

/// Like [`cursor_from_point`], clamped strictly to visual lines inside `lines` (used by
/// multi-column hit-testing so clicks above or below a column never escape into a neighbour).
pub(crate) fn cursor_from_point_in_lines(
    layout: &Layout<Ink>,
    lines: std::ops::Range<usize>,
    x: f32,
    y: f32,
) -> parley::editing::Cursor {
    use parley::{BreakReason, editing::Cursor, layout::Affinity};
    let end = lines.end.min(layout.len());
    let start = lines.start.min(end);
    if start >= end {
        return Cursor::from_byte_index(layout, 0, Affinity::Downstream);
    }
    let rtl = layout.is_rtl();
    let first = layout.get(start).unwrap();
    let fm = first.metrics();
    let fr = first.text_range();
    if !rtl && fr.start <= fr.end && y <= fm.block_min_coord && x <= fm.inline_min_coord + fm.offset {
        return Cursor::from_byte_index(layout, fr.start, Affinity::Downstream);
    }
    let last_idx = end - 1;
    let last = layout.get(last_idx).unwrap();
    let lm = last.metrics();
    let lr_last = last.text_range();
    if !rtl && lr_last.start <= lr_last.end && y >= lm.block_max_coord && x >= lm.inline_min_coord + lm.offset + lm.advance {
        if last.break_reason() == BreakReason::Explicit
            && lr_last.end > lr_last.start
            && let Some(cl) = parley::Cluster::from_byte_index(layout, lr_last.end - 1)
        {
            return Cursor::from_byte_index(layout, cl.text_range().start, Affinity::Downstream);
        }
        return Cursor::from_byte_index(layout, lr_last.end, Affinity::Upstream);
    }
    let (line_ix, line) = if y <= fm.block_min_coord {
        (start, first)
    } else if y >= lm.block_max_coord {
        (last_idx, last)
    } else {
        line_for_offset_in(layout, start..end, y).unwrap_or((last_idx, last))
    };
    let m = line.metrics();
    let r = line.text_range();
    for item in line.items() {
        if let PositionedLayoutItem::InlineBox(b) = item
            && x >= b.x
            && x <= b.x + b.width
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
                    if trailing_half
                        && let Some(trail) = layout.inline_boxes().find(|t| t.id == (b.id | 1))
                    {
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
                    if trailing {
                        return Cursor::from_byte_index(layout, cl.text_range().end, Affinity::Upstream);
                    }
                }
                let aff = if r.start <= r.end
                    && ib.index == r.end
                    && line.break_reason() != BreakReason::Explicit
                    && line_ix + 1 < layout.len()
                {
                    Affinity::Upstream
                } else {
                    Affinity::Downstream
                };
                return Cursor::from_byte_index(layout, ib.index, aff);
            }
        }
    }
    // A line holding only inline boxes (no glyph runs) reports `usize::MAX..0`; snap to the
    // nearest inline box's byte offset so clicks left or right of it stay in bounds.
    if r.start > r.end {
        let edge_box = if x <= m.inline_min_coord + m.offset {
            line.items().find_map(|it| match it {
                PositionedLayoutItem::InlineBox(b) => Some(b.id),
                _ => None,
            })
        } else {
            line.items().filter_map(|it| match it {
                PositionedLayoutItem::InlineBox(b) => Some(b.id),
                _ => None,
            }).last()
        };
        let idx = edge_box
            .and_then(|id| layout.inline_boxes().find(|ib| ib.id == id))
            .map_or(0, |ib| ib.index);
        return Cursor::from_byte_index(layout, idx, Affinity::Downstream);
    }
    if line_has_mixed_dir(&line, rtl) {
        let clusters = line_clusters(&line);
        let stops = line_stops(&clusters, rtl, &line);
        let chosen = if x <= stops[0].1 {
            stops[0].0
        } else if x >= stops.last().unwrap().1 {
            stops.last().unwrap().0
        } else {
            stops
                .windows(2)
                .find_map(|w| {
                    (x <= w[1].1).then(|| if x - w[0].1 <= (w[1].1 - w[0].1) * 0.5 { w[0].0 } else { w[1].0 })
                })
                .unwrap_or_else(|| stops.last().unwrap().0)
        };
        let aff = if chosen == r.end && line.break_reason() != BreakReason::Explicit && line_ix + 1 < layout.len() {
            Affinity::Upstream
        } else {
            Affinity::Downstream
        };
        return Cursor::from_byte_index(layout, chosen, aff);
    }
    // Left of a right-to-left line is its end, and right of it its start.
    if x <= m.inline_min_coord + m.offset {
        return if rtl { Cursor::from_byte_index(layout, r.end, Affinity::Upstream) } else { Cursor::from_byte_index(layout, r.start, Affinity::Downstream) };
    }
    for run in line.runs() {
        let mut cx = m.inline_min_coord + run.visual_clusters().next().and_then(|c| c.visual_offset()).unwrap_or(m.offset);
        for cl in run.visual_clusters() {
            let adv = cl.advance();
            if x <= cx + adv {
                let leading = x - cx <= adv * 0.5;
                let (idx, aff) = if cl.is_rtl() {
                    if leading {
                        (cl.text_range().end, Affinity::Upstream)
                    } else {
                        (cl.text_range().start, Affinity::Downstream)
                    }
                } else if leading || cl.is_hard_line_break() {
                    (cl.text_range().start, Affinity::Downstream)
                } else {
                    (cl.text_range().end, Affinity::Upstream)
                };
                return Cursor::from_byte_index(layout, idx, aff);
            }
            cx += adv;
        }
    }
    if line.break_reason() == BreakReason::Explicit
        && r.end > r.start
        && let Some(cl) = parley::Cluster::from_byte_index(layout, r.end - 1)
    {
        return Cursor::from_byte_index(layout, cl.text_range().start, Affinity::Downstream);
    }
    if rtl { Cursor::from_byte_index(layout, r.start, Affinity::Downstream) } else { Cursor::from_byte_index(layout, r.end, Affinity::Upstream) }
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
pub fn line_edge_with_affinity(
    layout: &Layout<Ink>,
    byte: usize,
    side: parley::layout::Affinity,
    end: bool,
) -> (usize, parley::layout::Affinity) {
    use parley::{BreakReason, layout::Affinity};
    let Some((line_ix, line)) = line_for_cursor(layout, byte, side) else {
        return (byte, Affinity::Downstream);
    };
    let r = line.text_range();
    if r.start > r.end {
        return (byte, Affinity::Downstream);
    }
    if !end {
        return (r.start, Affinity::Downstream);
    }
    if line.break_reason() == BreakReason::Explicit && r.end > r.start {
        let edge = parley::Cluster::from_byte_index(layout, r.end - 1).map_or(r.end - 1, |c| c.text_range().start);
        (edge, Affinity::Downstream)
    } else if line.break_reason() != BreakReason::Explicit && line_ix + 1 < layout.len() {
        (r.end, Affinity::Upstream)
    } else {
        (r.end, Affinity::Downstream)
    }
}

/// The caret a hit at `x` on line `idx` puts down, at that line's vertical middle: where a run of
/// Up and Down lands.
pub(crate) fn hit_line_middle(layout: &Layout<Ink>, idx: usize, x: f32) -> Option<parley::editing::Cursor> {
    let m = *layout.get(idx)?.metrics();
    Some(cursor_from_point(layout, x, (m.block_min_coord + m.block_max_coord) * 0.5))
}

/// The column a vertical step keeps: `goal`'s x when the run already has one, else the caret's
/// own, and the caret's line middle.
fn caret_column(layout: &Layout<Ink>, byte: usize, side: parley::layout::Affinity, goal: Option<f32>) -> (f32, f32) {
    let cur = parley::editing::Cursor::from_byte_index(layout, byte, side);
    let bb = cursor_geometry(&cur, layout, 0.0);
    (goal.unwrap_or(bb.x0 as f32), ((bb.y0 + bb.y1) * 0.5) as f32)
}

/// Byte index on the previous (`!down`) or next (`down`) visual line at `goal`'s x (the column
/// a run of Up and Down keeps), else `byte`'s, and that x; the start on the first line moving
/// up, `None` on the last moving down.
#[doc(hidden)]
pub fn move_line(layout: &Layout<Ink>, byte: usize, down: bool, goal: Option<f32>) -> Option<(usize, f32)> {
    use parley::layout::Affinity;
    if layout.is_empty() {
        return None;
    }
    let (x, y) = caret_column(layout, byte, Affinity::Downstream, goal);
    let limit = layout.len() - 1;
    let idx = line_for_offset(layout, y).map_or(limit, |(ix, _)| ix);
    if !down && idx == 0 {
        return Some((0, x));
    }
    if down && idx >= limit {
        return None;
    }
    Some((hit_line_middle(layout, if down { idx + 1 } else { idx - 1 }, x)?.index(), x))
}

/// Like [`move_line`], but respects `side` affinity on wrapped lines and returns `None` at both
/// the first line moving up and the last line moving down so multi-text callers can cross into
/// adjacent sibling texts.
#[doc(hidden)]
pub fn move_line_strict(
    layout: &Layout<Ink>,
    byte: usize,
    side: parley::layout::Affinity,
    down: bool,
    goal: Option<f32>,
) -> Option<(usize, parley::layout::Affinity, f32)> {
    if layout.is_empty() {
        return None;
    }
    let (x, _) = caret_column(layout, byte, side, goal);
    let (idx, _) = line_for_cursor(layout, byte, side)?;
    if (!down && idx == 0) || (down && idx + 1 >= layout.len()) {
        return None;
    }
    let hit = hit_line_middle(layout, if down { idx + 1 } else { idx - 1 }, x)?;
    Some((hit.index(), hit.affinity(), x))
}

/// Horizontal width of a selected/highlighted line break from font metrics (or line's last run).
pub(crate) fn font_newline_width(fm: &parley::FontMetrics) -> f64 { (fm.ascent as f64 + fm.descent as f64) * 0.25 }
pub(crate) fn newline_width(line: &parley::Line<'_, Ink>, fallback: f32) -> f64 {
    line.runs().last().map_or(fallback as f64, |r| font_newline_width(r.font_metrics()))
}

#[cfg(test)]
thread_local! { static RANGE_BOX_LINE_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
#[cfg(test)]
#[inline]
fn count_range_box_line_visit() { RANGE_BOX_LINE_VISITS.with(|c| c.set(c.get() + 1)); }
#[cfg(not(test))]
#[inline]
fn count_range_box_line_visit() {}
#[cfg(test)]
pub(crate) fn take_range_box_line_visits() -> usize { RANGE_BOX_LINE_VISITS.with(|c| c.replace(0)) }

pub(crate) type PillBoxLookup = FxHashMap<u64, (usize, bool)>;

/// Visits positive-width [`PILL_BOX`] inline boxes on `line` as `(ib, start, replaced_end)`.
/// When `replaced_only`, skips non-replaced boxes without scanning `layout.inline_boxes()`.
pub(crate) fn for_each_pill_box(layout: &Layout<Ink>, line: &parley::Line<'_, Ink>, replaced_only: bool, f: impl FnMut(parley::PositionedInlineBox, usize, Option<usize>)) {
    let mut lookup = None;
    for_each_pill_box_with_lookup(layout, line, replaced_only, &mut lookup, f);
}

pub(crate) fn for_each_pill_box_with_lookup(layout: &Layout<Ink>, line: &parley::Line<'_, Ink>, replaced_only: bool, lookup: &mut Option<PillBoxLookup>, mut f: impl FnMut(parley::PositionedInlineBox, usize, Option<usize>)) {
    if layout.inline_boxes().next().is_none() { return; }
    for item in line.items() {
        if let PositionedLayoutItem::InlineBox(ib) = item && ib.id & PILL_BOX != 0 && (!replaced_only || ib.id & 1 == 0) && ib.width > 0.0 {
            let map = lookup.get_or_insert_with(|| {
                let mut m = FxHashMap::default();
                for b in layout.inline_boxes().filter(|b| b.id & PILL_BOX != 0) {
                    m.entry(b.id).or_insert((b.index, b.baseline.is_some()));
                }
                m
            });
            let Some(&(index, has_baseline)) = map.get(&ib.id) else { continue };
            if replaced_only && !has_baseline { continue; }
            let replaced_end = (ib.id & 1 == 0 && has_baseline).then(|| map.get(&(ib.id | 1)).map_or(index + 1, |&(ti, _)| ti));
            f(ib, index, replaced_end);
        }
    }
}

/// Returns the zero-advance placeholder cluster (e.g. `U+2060`) anchored at `index` when an
/// `INLINE_BOX` replaces an authored text run.
#[inline]
fn replaced_inline_cluster<'a>(layout: &'a Layout<Ink>, index: usize) -> Option<parley::Cluster<'a, Ink>> {
    let cl = parley::Cluster::from_byte_index(layout, index)?;
    (cl.advance() == 0.0 && cl.text_range().start == index && cl.text_range().end > index).then_some(cl)
}

/// Line boxes (`(BoundingBox, line_idx)`) covering bytes `a..b` of `layout`. When `pill_boxes`
/// is true, a selected pill's leading and trailing chip boxes and replaced zero-advance
/// `INLINE_BOX` items are included in the highlight; when false (highlights, underlines,
/// strikethroughs, link hit boxes), regular chip/icon and `INLINE_BOX` items are excluded while
/// replaced inline-image boxes (`InlineImage`) are included with their own vertical extent so
/// highlights and links cover the image instead of leaving a gap.
#[doc(hidden)]
pub fn range_boxes(
    layout: &Layout<Ink>,
    a: usize,
    b: usize,
    pill_boxes: bool,
) -> Vec<(parley::BoundingBox, usize)> {
    use parley::BreakReason;
    let n = layout.len();
    if a >= b || n == 0 { return Vec::new(); }
    let (range, plain, justified) = (a..b, layout.inline_boxes().next().is_none(), layout.alignment() == Some(Alignment::Justify));
    let (mut pill_lookup, mut inline_lookup, mut rects) = (None, None, Vec::new());

    // Binary-search the first line with `line.text_range().end > a` (probing past `usize::MAX..0` inline-only lines).
    let (mut lo, mut hi) = (0usize, n);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        count_range_box_line_visit();
        let Some(line) = layout.get(mid) else { break };
        let lr = line.text_range();
        if lr.start <= lr.end {
            if lr.end <= a { lo = mid + 1; } else { hi = mid; }
        } else {
            let found = ((mid + 1)..hi).find_map(|p| {
                count_range_box_line_visit();
                let pr = layout.get(p)?.text_range();
                (pr.start <= pr.end).then_some((p, pr))
            });
            match found {
                Some((p, pr)) if pr.end <= a => lo = p + 1,
                Some((p, pr)) if pr.start <= a => (lo, hi) = (p, p),
                _ => hi = mid,
            }
        }
    }

    for line_ix in lo..n {
        count_range_box_line_visit();
        let Some(line) = layout.get(line_ix) else { break };
        let lr = line.text_range();
        if lr.start > lr.end { continue; }
        if lr.start >= b { break; }
        if lr.end <= a { continue; }
        let m = line.metrics();
        let line_min = m.block_min_coord.min(m.content_block_min_coord) as f64;
        let line_max = m.block_max_coord.max(m.content_block_max_coord) as f64;
        let (newline_ws, newline_rtl) = if line.break_reason() == BreakReason::Explicit
            && lr.end > lr.start
            && range.contains(&(lr.end - 1))
        {
            parley::Cluster::from_byte_index(layout, lr.end - 1).map_or((0.0, false), |c| {
                let run = c.run();
                (font_newline_width(run.font_metrics()), c.is_rtl())
            })
        } else {
            (0.0, false)
        };
        let start = (m.inline_min_coord + m.offset) as f64;
        let end = if justified && plain {
            start + line.runs().map(|r| r.advance() as f64).sum::<f64>()
        } else {
            start + m.advance as f64
        };
        let mut intervals: Vec<(f64, f64, f64, f64)> = Vec::new();
        if plain && a <= lr.start && lr.end <= b {
            intervals.push((start, end, line_min, line_max));
        } else {
            for run in line.runs() {
                if is_hidden_size(run.font_size()) {
                    continue;
                }
                let mut cx = (m.inline_min_coord + run.visual_clusters().next().and_then(|c| c.visual_offset()).unwrap_or(m.offset)) as f64;
                for cl in run.visual_clusters() {
                    let adv = cl.advance() as f64;
                    if range.contains(&cl.text_range().start) && adv > 0.0 {
                        intervals.push((cx, cx + adv, line_min, line_max));
                    }
                    cx += adv;
                }
            }
            for_each_pill_box_with_lookup(layout, &line, !pill_boxes, &mut pill_lookup, |ib, index, replaced_end| {
                if let Some(end_idx) = replaced_end {
                    if index < b && a < end_idx {
                        let (y0, y1) = if pill_boxes {
                            (line_min.min(ib.y as f64), line_max.max((ib.y + ib.height) as f64))
                        } else {
                            (ib.y as f64, (ib.y + ib.height) as f64)
                        };
                        intervals.push((ib.x as f64, (ib.x + ib.width) as f64, y0, y1));
                    }
                } else if pill_boxes && if ib.id & 1 == 0 { range.contains(&index) } else { index > 0 && range.contains(&(index - 1)) } {
                    intervals.push((ib.x as f64, (ib.x + ib.width) as f64, line_min, line_max));
                }
            });
            if pill_boxes {
                for item in line.items() {
                    if let PositionedLayoutItem::InlineBox(ib) = item && ib.id & INLINE_BOX != 0 && ib.width > 0.0 {
                        let map = inline_lookup.get_or_insert_with(|| {
                            layout.inline_boxes().filter(|b| b.id & INLINE_BOX != 0).map(|b| (b.id, b.index)).collect::<FxHashMap<_, _>>()
                        });
                        if let Some(&index) = map.get(&ib.id)
                            && let Some(cl) = replaced_inline_cluster(layout, index)
                            && index < b
                            && a < cl.text_range().end
                        {
                            intervals.push((
                                ib.x as f64,
                                (ib.x + ib.width) as f64,
                                line_min.min(ib.y as f64),
                                line_max.max((ib.y + ib.height) as f64),
                            ));
                        }
                    }
                }
            }
        }
        if newline_ws > 0.0 {
            intervals.push(if newline_rtl {
                (start - newline_ws, start, line_min, line_max)
            } else {
                (end, end + newline_ws, line_min, line_max)
            });
        }
        intervals.sort_by(|p, q| p.0.total_cmp(&q.0));
        let mut merged: Vec<(f64, f64, f64, f64)> = Vec::new();
        for (x0, x1, y0, y1) in intervals {
            match merged.last_mut() {
                Some(last) if x0 <= last.1 + 0.5 => {
                    last.1 = last.1.max(x1);
                    last.2 = last.2.min(y0);
                    last.3 = last.3.max(y1);
                }
                _ => merged.push((x0, x1, y0, y1)),
            }
        }
        for (x0, x1, y0, y1) in merged {
            if x1 > x0 {
                rects.push((parley::BoundingBox::new(x0, y0, x1, y1), line_ix));
            }
        }
    }
    rects
}

/// Starting byte of the visual cluster directly under `(x, y)` on a mixed-direction line,
/// used by [`TextFlow::hit`] so double-click word selection picks the clicked cluster even
/// when primary-caret hit-testing maps the boundary to the opposite side of an embedded run.
pub(crate) fn cluster_start_at_point(layout: &Layout<Ink>, x: f32, y: f32) -> Option<usize> {
    cluster_start_at_point_in_lines(layout, 0..layout.len(), x, y)
}

pub(crate) fn cluster_start_at_point_in_lines(
    layout: &Layout<Ink>,
    lines: std::ops::Range<usize>,
    x: f32,
    y: f32,
) -> Option<usize> {
    let end = lines.end.min(layout.len());
    let start = lines.start.min(end);
    if start >= end {
        return None;
    }
    let first = layout.get(start)?;
    let last = layout.get(end - 1)?;
    let line = if y <= first.metrics().block_min_coord {
        first
    } else if y >= last.metrics().block_max_coord {
        last
    } else {
        line_for_offset_in(layout, start..end, y).map_or(last, |(_, l)| l)
    };
    if !line_has_mixed_dir(&line, layout.is_rtl()) {
        return None;
    }
    line_clusters(&line)
        .into_iter()
        .find(|c| x >= c.x0 && x <= c.x1)
        .map(|c| c.start)
}

/// One visual step left (`!right`) or right (`right`), by cluster or `word`, across the line
/// holding `(at, side)`. Returns `None` at the line's visual edge that way.
#[doc(hidden)]
pub fn visual_step(
    layout: &Layout<Ink>,
    at: usize,
    side: parley::layout::Affinity,
    right: bool,
    word: bool,
) -> Option<(usize, parley::layout::Affinity)> {
    use parley::{BreakReason, layout::Affinity};
    let (line_ix, line) = line_for_cursor(layout, at, side)?;
    let rtl = layout.is_rtl();
    let clusters = line_clusters(&line);
    let stops = line_stops(&clusters, rtl, &line);
    let snapped = clusters.iter().find(|c| c.start < at && at < c.end).map_or(at, |c| c.start);
    let mut pos = stops.iter().position(|&(b, _)| b == snapped).unwrap_or_else(|| {
        let x = primary_x_on_line(&clusters, rtl, &line, snapped);
        stops.iter().enumerate().min_by(|(_, a), (_, b)| (a.1 - x).abs().total_cmp(&(b.1 - x).abs())).map_or(0, |(i, _)| i)
    });
    let r = line.text_range();
    let stop_aff = |byte: usize| {
        if byte == r.end && line.break_reason() != BreakReason::Explicit && line_ix + 1 < layout.len() {
            Affinity::Upstream
        } else {
            Affinity::Downstream
        }
    };
    if !right {
        if pos == 0 {
            return None;
        }
        pos -= 1;
        if word && clusters.len() + 1 == stops.len() {
            while pos > 0 {
                let (left, right_cl) = (&clusters[pos - 1], &clusters[pos]);
                let hit = if left.rtl {
                    left.word_boundary && (left.space || (right_cl.word_boundary && !right_cl.space))
                } else {
                    right_cl.word_boundary && !right_cl.space
                };
                if hit {
                    break;
                }
                pos -= 1;
            }
        }
    } else {
        if pos + 1 >= stops.len() {
            return None;
        }
        pos += 1;
        if word && clusters.len() + 1 == stops.len() {
            while pos + 1 < stops.len() {
                let (left, right_cl) = (&clusters[pos - 1], &clusters[pos]);
                let hit = if left.rtl {
                    left.word_boundary && !left.space
                } else {
                    right_cl.word_boundary && !left.space
                };
                if hit {
                    break;
                }
                pos += 1;
            }
        }
    }
    let byte = stops[pos].0;
    Some((byte, stop_aff(byte)))
}

/// Whether the cluster visually immediately `right` (else left) of `(at, side)` is a space
/// the text runs into that way (LTR going right, RTL going left).
#[doc(hidden)]
pub fn space_ahead(layout: &Layout<Ink>, at: usize, side: parley::layout::Affinity, right: bool) -> bool {
    let Some((_, line)) = line_for_cursor(layout, at, side) else { return false };
    let rtl = layout.is_rtl();
    let clusters = line_clusters(&line);
    let stops = line_stops(&clusters, rtl, &line);
    if clusters.len() + 1 != stops.len() {
        let c = parley::editing::Cursor::from_byte_index(layout, at, side);
        return c.visual_clusters(layout)[usize::from(right)].as_ref().is_some_and(|cl| cl.is_space_or_nbsp() && cl.is_rtl() != right);
    }
    let snapped = clusters.iter().find(|c| c.start < at && at < c.end).map_or(at, |c| c.start);
    let Some(pos) = stops.iter().position(|&(b, _)| b == snapped) else { return false };
    let adj = if right { clusters.get(pos) } else { pos.checked_sub(1).and_then(|i| clusters.get(i)) };
    adj.is_some_and(|cl| cl.space && cl.rtl != right)
}

#[cfg(test)]
#[path = "cursor_tests.rs"]
mod tests;
