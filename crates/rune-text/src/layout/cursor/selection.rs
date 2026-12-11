//! Selection range boxes, pill inline-box iteration, and visual caret stepping.

use crate::*;

use super::{
    font_newline_width, line_clusters, line_for_cursor, line_stops, line_vertical_bounds,
    primary_x_on_line, replaced_inline_cluster, run_start_x, snap_to_cluster, trailing_affinity,
};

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

/// Line boxes (`(BoundingBox, line_idx)`) covering bytes `a..b` of `layout`. When `pill_boxes`
/// is true, a selected pill's leading and trailing chip boxes and replaced zero-advance
/// `INLINE_BOX` items are included in the highlight; when false (highlights, underlines,
/// strikethroughs, link hit boxes), regular chip/icon and `INLINE_BOX` items are excluded while
/// replaced inline-image boxes (`InlineImage`) are included with their own vertical extent so
/// highlights and links cover the image instead of leaving a gap.
#[doc(hidden)]
pub fn range_boxes(layout: &Layout<Ink>, a: usize, b: usize, pill_boxes: bool) -> Vec<(parley::BoundingBox, usize)> {
    use parley::BreakReason;
    let n = layout.len();
    if a >= b || n == 0 { return Vec::new(); }
    let (range, plain, justified) = (a..b, layout.inline_boxes().next().is_none(), layout.alignment() == Some(Alignment::Justify));
    let (mut pill_lookup, mut inline_lookup, mut rects) = (None, None, Vec::new());
    // One interval scratch for every line, merged in place, instead of two fresh `Vec`s per line.
    let mut intervals: Vec<(f64, f64, f64, f64)> = Vec::new();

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
        let (line_min, line_max) = line_vertical_bounds(m);
        let (newline_ws, newline_rtl) = if line.break_reason() == BreakReason::Explicit && lr.end > lr.start && range.contains(&(lr.end - 1)) {
            parley::Cluster::from_byte_index(layout, lr.end - 1).map_or((0.0, false), |c| {
                let run = c.run();
                (font_newline_width(run.font_metrics()), c.is_rtl())
            })
        } else { (0.0, false) };
        let start = (m.inline_min_coord + m.offset) as f64;
        let end = if justified && plain { start + line.runs().map(|r| r.advance() as f64).sum::<f64>() } else { start + m.advance as f64 };
        intervals.clear();
        if plain && a <= lr.start && lr.end <= b {
            intervals.push((start, end, line_min, line_max));
        } else {
            for run in line.runs() {
                if is_hidden_size(run.font_size()) { continue; }
                let mut cx = run_start_x(m, &run) as f64;
                for cl in run.visual_clusters() {
                    let adv = cl.advance() as f64;
                    if range.contains(&cl.text_range().start) && adv > 0.0 { intervals.push((cx, cx + adv, line_min, line_max)); }
                    cx += adv;
                }
            }
            for_each_pill_box_with_lookup(layout, &line, !pill_boxes, &mut pill_lookup, |ib, index, replaced_end| {
                if let Some(end_idx) = replaced_end {
                    if index < b && a < end_idx {
                        let (y0, y1) = if pill_boxes { (line_min.min(ib.y as f64), line_max.max((ib.y + ib.height) as f64)) } else { (ib.y as f64, (ib.y + ib.height) as f64) };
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
                            && index < b && a < cl.text_range().end
                        {
                            intervals.push((ib.x as f64, (ib.x + ib.width) as f64, line_min.min(ib.y as f64), line_max.max((ib.y + ib.height) as f64)));
                        }
                    }
                }
            }
        }
        if newline_ws > 0.0 {
            intervals.push(if newline_rtl { (start - newline_ws, start, line_min, line_max) } else { (end, end + newline_ws, line_min, line_max) });
        }
        // Unstable is exact here: intervals with bit-equal `x0` merge into one by commutative
        // max/min whichever comes first, so their relative order never changes the boxes.
        intervals.sort_unstable_by(|p, q| p.0.total_cmp(&q.0));
        // Merge in place: `dedup_by` hands each interval with the last one kept, which absorbs it.
        intervals.dedup_by(|&mut (x0, x1, y0, y1), last| {
            let touches = x0 <= last.1 + 0.5;
            if touches {
                last.1 = last.1.max(x1);
                last.2 = last.2.min(y0);
                last.3 = last.3.max(y1);
            }
            touches
        });
        for &(x0, x1, y0, y1) in &intervals {
            if x1 > x0 { rects.push((parley::BoundingBox::new(x0, y0, x1, y1), line_ix)); }
        }
    }
    rects
}

/// One visual step left (`!right`) or right (`right`), by cluster or `word`, across the line
/// holding `(at, side)`. Returns `None` at the line's visual edge that way.
#[doc(hidden)]
pub fn visual_step(layout: &Layout<Ink>, at: usize, side: parley::layout::Affinity, right: bool, word: bool) -> Option<(usize, parley::layout::Affinity)> {
    let (line_ix, line) = line_for_cursor(layout, at, side)?;
    let rtl = layout.is_rtl();
    let clusters = line_clusters(&line);
    let stops = line_stops(&clusters, rtl, &line);
    let snapped = snap_to_cluster(&clusters, at);
    let mut pos = stops.iter().position(|&(b, _)| b == snapped).unwrap_or_else(|| {
        let x = primary_x_on_line(&clusters, rtl, &line, snapped);
        stops.iter().enumerate().min_by(|(_, a), (_, b)| (a.1 - x).abs().total_cmp(&(b.1 - x).abs())).map_or(0, |(i, _)| i)
    });
    if !right {
        if pos == 0 { return None; }
        pos -= 1;
        if word && clusters.len() + 1 == stops.len() {
            while pos > 0 {
                let (left, right_cl) = (&clusters[pos - 1], &clusters[pos]);
                let hit = if left.rtl {
                    left.word_boundary && (left.space || (right_cl.word_boundary && !right_cl.space))
                } else {
                    right_cl.word_boundary && !right_cl.space
                };
                if hit { break; }
                pos -= 1;
            }
        }
    } else {
        if pos + 1 >= stops.len() { return None; }
        pos += 1;
        if word && clusters.len() + 1 == stops.len() {
            while pos + 1 < stops.len() {
                let (left, right_cl) = (&clusters[pos - 1], &clusters[pos]);
                let hit = if left.rtl { left.word_boundary && !left.space } else { right_cl.word_boundary && !left.space };
                if hit { break; }
                pos += 1;
            }
        }
    }
    let byte = stops[pos].0;
    Some((byte, trailing_affinity(layout, &line, line_ix, byte)))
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
    let snapped = snap_to_cluster(&clusters, at);
    let Some(pos) = stops.iter().position(|&(b, _)| b == snapped) else { return false };
    let adj = if right { clusters.get(pos) } else { pos.checked_sub(1).and_then(|i| clusters.get(i)) };
    adj.is_some_and(|cl| cl.space && cl.rtl != right)
}
