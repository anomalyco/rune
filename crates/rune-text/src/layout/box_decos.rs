//! Backgrounds, borders and per-corner radii for padded [`SpanBox`] ranges.
use crate::*;

use super::cursor::RangeBoxCache;
use super::decorations::{IntervalIndex, Visit, count_visit};

#[cfg(test)]
thread_local! {
    static SPAN_BOX_CLUSTER_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
#[cfg(test)]
#[inline]
fn count_span_box_cluster_visit() { SPAN_BOX_CLUSTER_VISITS.with(|c| c.set(c.get() + 1)); }
#[cfg(not(test))]
#[inline]
fn count_span_box_cluster_visit() {}
#[cfg(test)]
pub(crate) fn take_span_box_cluster_visits() -> usize {
    SPAN_BOX_CLUSTER_VISITS.with(|c| c.replace(0))
}

struct SpanBoxCluster {
    start: usize,
    end: usize,
    max_end: usize,
    cx: f32,
    adv: f32,
    order: u32,
    is_ws: bool,
}

struct SpanBoxShapedRun {
    start: usize,
    end: usize,
    any_ry0: f32,
    any_ry1: f32,
    rtl: bool,
    clusters: Vec<SpanBoxCluster>,
}

struct SpanBoxGlyphRun {
    start: usize,
    end: usize,
    x0: f32,
    x1: f32,
    ry0: f32,
    ry1: f32,
    run_slot: u32,
}

struct SpanBoxLine {
    inline_boxes: FxHashMap<u64, (f32, f32)>,
    shaped_runs: Vec<SpanBoxShapedRun>,
    seen_gen: Vec<u32>,
    scan_gen: u32,
    glyph_runs: IntervalIndex<SpanBoxGlyphRun, f32>,
    zero_adv_runs: Vec<SpanBoxGlyphRun>,
}

struct FragmentScan {
    lead_box: Option<(f32, f32)>,
    trail_box: Option<(f32, f32)>,
    min_y: f32,
    max_y: f32,
    any_min_y: f32,
    any_max_y: f32,
    frag_start: usize,
    frag_end: usize,
    left_cl: Option<(f32, u32, usize, bool, bool)>,
    right_cl: Option<(f32, u32, usize, bool)>,
}

impl FragmentScan {
    fn empty() -> Self {
        Self {
            lead_box: None,
            trail_box: None,
            min_y: f32::INFINITY,
            max_y: f32::NEG_INFINITY,
            any_min_y: f32::INFINITY,
            any_max_y: f32::NEG_INFINITY,
            frag_start: usize::MAX,
            frag_end: 0,
            left_cl: None,
            right_cl: None,
        }
    }

    #[inline]
    fn record_cluster(
        &mut self,
        range: std::ops::Range<usize>,
        gx: (f32, f32),
        cr: std::ops::Range<usize>,
        pos: (f32, f32),
        meta: (u32, bool, bool),
    ) {
        let (a, b) = (range.start, range.end);
        let (gx0, gx1) = gx;
        let (cx, adv) = pos;
        let (order, run_rtl, is_ws) = meta;
        let hit = if adv > 0.0 {
            cx + adv > gx0 + 1e-3 && cx < gx1 - 1e-3
        } else {
            cx >= gx0 - 0.25 && cx <= gx1 + 0.25
        };
        if cr.start < b && a < cr.end && hit {
            let cs = cr.start.max(a);
            let ce = cr.end.min(b);
            self.frag_start = self.frag_start.min(cs);
            self.frag_end = self.frag_end.max(ce);
            if adv > 0.0 {
                let take_left = self.left_cl.is_none_or(|(lx, lo, _, _, l_ws)| {
                    (l_ws && !is_ws) || (l_ws == is_ws && (cx < lx || (cx == lx && order < lo)))
                });
                if take_left {
                    self.left_cl = Some((cx, order, cs, run_rtl, is_ws));
                }
                let cx1 = cx + adv;
                let take_right = self.right_cl.is_none_or(|(rx, ro, _, r_ws)| {
                    (r_ws && !is_ws) || (r_ws == is_ws && (cx1 > rx || (cx1 == rx && order >= ro)))
                });
                if take_right {
                    self.right_cl = Some((cx1, order, cs, is_ws));
                }
            }
        }
    }
}

impl SpanBoxLine {
    fn new(line: &LineView<'_>) -> Self {
        let mut inline_boxes = FxHashMap::default();
        let mut shaped_runs: Vec<SpanBoxShapedRun> = Vec::new();
        let mut glyph_runs = Vec::new();
        let mut zero_adv_runs = Vec::new();
        let (mut x_sorted, mut prev_x0) = (true, f32::NEG_INFINITY);
        let mut last_run: Option<(usize, crate::engine::BidiLevel, u32)> = None;
        let mut cl_order = 0u32;
        for item in line.items() {
            match item {
                PositionedItem::InlineBox(ib) if ib.id & SPAN_BOX != 0 => {
                    inline_boxes.insert(ib.id, (ib.x, ib.width));
                }
                PositionedItem::GlyphRun(gr) => {
                    count_visit(Visit::SpanBoxRun);
                    let run = gr.run();
                    let run_idx = run.index();
                    let r = run.text_range();
                    let fm = run.font_metrics();
                    let rb = gr.baseline();
                    let (ry0, ry1) = (rb - fm.ascent, rb + fm.descent.abs());
                    let run_level = run.bidi_level();
                    let run_slot = if let Some((prev_idx, prev_level, slot)) = last_run
                        && prev_idx == run_idx
                        && prev_level == run_level
                    {
                        let sr = &mut shaped_runs[slot as usize];
                        sr.any_ry0 = sr.any_ry0.min(ry0);
                        sr.any_ry1 = sr.any_ry1.max(ry1);
                        slot
                    } else {
                        let rtl = run.is_rtl();
                        let mut clusters = Vec::new();
                        if !is_hidden_size(run.font_size()) {
                            let (mut cl_sorted, mut prev_cs) = (true, 0usize);
                            let mut cx = gr.offset();
                            for cl in run.visual_clusters() {
                                count_span_box_cluster_visit();
                                let adv = cl.advance();
                                let cr = cl.text_range();
                                if cr.start < prev_cs { cl_sorted = false; }
                                prev_cs = cr.start;
                                clusters.push(SpanBoxCluster {
                                    start: cr.start,
                                    end: cr.end,
                                    max_end: cr.end,
                                    cx,
                                    adv,
                                    order: cl_order,
                                    is_ws: cl.is_whitespace(),
                                });
                                cl_order = cl_order.wrapping_add(1);
                                cx += adv;
                            }
                            if !cl_sorted {
                                rune_core::sort::small_sort_unstable_by(&mut clusters, |a, b| a.start < b.start);
                            }
                            let mut max_end = 0usize;
                            for c in &mut clusters {
                                max_end = max_end.max(c.end);
                                c.max_end = max_end;
                            }
                        }
                        let slot = shaped_runs.len() as u32;
                        shaped_runs.push(SpanBoxShapedRun {
                            start: r.start,
                            end: r.end,
                            any_ry0: ry0,
                            any_ry1: ry1,
                            rtl,
                            clusters,
                        });
                        last_run = Some((run_idx, run_level, slot));
                        slot
                    };
                    let x0 = gr.offset();
                    let adv = gr.advance();
                    let x1 = x0 + adv;
                    let entry = SpanBoxGlyphRun { start: r.start, end: r.end, x0, x1, ry0, ry1, run_slot };
                    if adv <= 0.0 {
                        zero_adv_runs.push(entry);
                    } else {
                        if x0 < prev_x0 { x_sorted = false; }
                        prev_x0 = x0;
                        glyph_runs.push((entry, x1));
                    }
                }
                _ => {}
            }
        }
        let seen_gen = vec![0u32; shaped_runs.len()];
        Self {
            inline_boxes,
            shaped_runs,
            seen_gen,
            scan_gen: 0,
            glyph_runs: IntervalIndex::new(
                glyph_runs,
                x_sorted,
                |a, b| a.x0.total_cmp(&b.x0),
                f32::NEG_INFINITY,
                f32::max,
            ),
            zero_adv_runs,
        }
    }

    fn scan(&mut self, ids: (u64, u64), range: std::ops::Range<usize>, gx: (f32, f32)) -> FragmentScan {
        let Self { inline_boxes, shaped_runs, seen_gen, scan_gen, glyph_runs, zero_adv_runs } = self;
        let (lead_id, trail_id) = ids;
        let (a, b) = (range.start, range.end);
        let (gx0, gx1) = gx;
        let mut s = FragmentScan::empty();
        s.lead_box = inline_boxes.get(&lead_id).copied();
        s.trail_box = inline_boxes.get(&trail_id).copied();
        if *scan_gen == u32::MAX {
            seen_gen.fill(0);
            *scan_gen = 1;
        } else {
            *scan_gen += 1;
        }
        let stamp_gen = *scan_gen;
        let mut scan_run_clusters = |s: &mut FragmentScan, slot: u32| {
            let stamp = &mut seen_gen[slot as usize];
            if *stamp == stamp_gen {
                return;
            }
            *stamp = stamp_gen;
            let sr = &shaped_runs[slot as usize];
            if sr.clusters.is_empty() { return; }
            let lo = sr.clusters.partition_point(|c| c.max_end <= a);
            for cl in &sr.clusters[lo..] {
                if cl.start >= b { break; }
                count_span_box_cluster_visit();
                if a >= cl.end { continue; }
                s.record_cluster(a..b, gx, cl.start..cl.end, (cl.cx, cl.adv), (cl.order, sr.rtl, cl.is_ws));
            }
        };
        for (gr, _) in glyph_runs.seek(Visit::SpanBoxRun, |max_x1| max_x1 <= gx0 + 1e-3) {
            if gr.x0 >= gx1 - 1e-3 { break; }
            count_visit(Visit::SpanBoxRun);
            if gr.start >= b || a >= gr.end || gr.x1 <= gx0 + 1e-3 { continue; }
            s.min_y = s.min_y.min(gr.ry0);
            s.max_y = s.max_y.max(gr.ry1);
            scan_run_clusters(&mut s, gr.run_slot);
        }
        for gr in zero_adv_runs.iter() {
            count_visit(Visit::SpanBoxRun);
            if gr.start >= b || a >= gr.end { continue; }
            s.min_y = s.min_y.min(gr.ry0);
            s.max_y = s.max_y.max(gr.ry1);
            scan_run_clusters(&mut s, gr.run_slot);
        }
        if s.min_y > s.max_y {
            for sr in shaped_runs.iter() {
                if sr.start < b && a < sr.end {
                    s.any_min_y = s.any_min_y.min(sr.any_ry0);
                    s.any_max_y = s.any_max_y.max(sr.any_ry1);
                }
            }
        }
        s
    }
}

fn scan_span_box_line(
    line: &LineView<'_>,
    ids: (u64, u64),
    range: std::ops::Range<usize>,
    gx: (f32, f32),
) -> FragmentScan {
    let (lead_id, trail_id) = ids;
    let (a, b) = (range.start, range.end);
    let (gx0, gx1) = gx;
    let mut s = FragmentScan::empty();
    let mut cl_order = 0u32;
    let mut last_run: Option<(usize, crate::engine::BidiLevel, f32, bool)> = None;
    for item in line.items() {
        match item {
            PositionedItem::InlineBox(ib) if ib.id == lead_id => s.lead_box = Some((ib.x, ib.width)),
            PositionedItem::InlineBox(ib) if ib.id == trail_id => s.trail_box = Some((ib.x, ib.width)),
            PositionedItem::GlyphRun(gr) => {
                count_visit(Visit::SpanBoxRun);
                let run = gr.run();
                let run_idx = run.index();
                let run_level = run.bidi_level();
                if last_run.is_none_or(|(prev_idx, prev_level, _, _)| prev_idx != run_idx || prev_level != run_level) {
                    last_run = Some((run_idx, run_level, gr.offset(), false));
                }
                let r = run.text_range();
                if r.start < b && a < r.end {
                    let fm = run.font_metrics();
                    let rb = gr.baseline();
                    let (ry0, ry1) = (rb - fm.ascent, rb + fm.descent.abs());
                    s.any_min_y = s.any_min_y.min(ry0);
                    s.any_max_y = s.any_max_y.max(ry1);
                    if gr.advance() <= 0.0
                        || (gr.offset() + gr.advance() > gx0 + 1e-3 && gr.offset() < gx1 - 1e-3)
                    {
                        s.min_y = s.min_y.min(ry0);
                        s.max_y = s.max_y.max(ry1);
                        if !is_hidden_size(run.font_size())
                            && let Some((_, _, run_x0, scanned)) = last_run.as_mut()
                            && !*scanned
                        {
                            *scanned = true;
                            let run_rtl = run.is_rtl();
                            let mut cx = *run_x0;
                            for cl in run.visual_clusters() {
                                count_span_box_cluster_visit();
                                let adv = cl.advance();
                                let cr = cl.text_range();
                                s.record_cluster(a..b, gx, cr, (cx, adv), (cl_order, run_rtl, cl.is_whitespace()));
                                cl_order = cl_order.wrapping_add(1);
                                cx += adv;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    s
}

/// Emits one [`PaintedDeco`] per line fragment of each painted [`SpanBoxRun`] in `layout`
/// (device px, layout top-left at `origin`). Distinct boxes are never merged across adjacent
/// ranges, and horizontal edges snap cleanly so adjacent chips (such as `from:` + `ada`) meet
/// without overlapping or leaving a gap.
#[doc(hidden)]
pub fn span_box_decorations(
    layout: &BrokenParagraph,
    span_boxes: &[SpanBoxRun],
    size: f32,
    scale: f32,
    origin: [f32; 2],
    out: &mut Vec<PaintedDeco>,
) {
    span_box_decorations_in_lines(layout, 0..layout.len(), span_boxes, size, scale, origin, out);
}

/// Like [`span_box_decorations`], restricted to visual lines inside `lines`.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
pub fn span_box_decorations_in_lines(
    layout: &BrokenParagraph,
    lines: std::ops::Range<usize>,
    span_boxes: &[SpanBoxRun],
    size: f32,
    scale: f32,
    origin: [f32; 2],
    out: &mut Vec<PaintedDeco>,
) {
    if span_boxes.is_empty() || lines.is_empty() {
        return;
    }
    let multi = span_boxes.len() > 1;
    let mut box_cache = multi.then(RangeBoxCache::default);
    let mut line_cache: FxHashMap<usize, SpanBoxLine> = FxHashMap::default();
    for (i, sb) in span_boxes.iter().enumerate() {
        if !sb.style.is_painted() {
            continue;
        }
        let (a, b) = (sb.start as usize, sb.end as usize);
        if a >= b {
            continue;
        }
        let boxes = match box_cache.as_mut() {
            Some(bc) => bc.range_boxes(layout, 0, a, b),
            None => range_boxes(layout, a, b, false),
        };
        if boxes.is_empty() {
            continue;
        }
        let use_cache = multi || boxes.len() > 1;
        let lead_id = SPAN_BOX | (i as u64) << 1;
        let trail_id = lead_id | 1;
        let fill = sb.style.bg_color().unwrap_or(Color::TRANSPARENT);
        let ring = sb.style.border_ring().map(|(c, w)| (c, w * scale));
        let raw_corners = sb.style.corner_radii().map(|r| r * scale);
        for (bi, &(bb, line_idx)) in boxes.iter().enumerate() {
            if !lines.contains(&line_idx) {
                continue;
            }
            let Some(line) = layout.get(line_idx) else { continue };
            let (gx0, gx1) = (bb.x0, bb.x1);
            if gx1 <= gx0 {
                continue;
            }
            let multi_frag_on_line = (bi > 0 && boxes[bi - 1].1 == line_idx)
                || (bi + 1 < boxes.len() && boxes[bi + 1].1 == line_idx);
            let (mut x0, mut x1) = (gx0, gx1);
            let scan = if use_cache {
                line_cache
                    .entry(line_idx)
                    .or_insert_with(|| SpanBoxLine::new(&line))
                    .scan((lead_id, trail_id), a..b, (gx0, gx1))
            } else {
                scan_span_box_line(&line, (lead_id, trail_id), a..b, (gx0, gx1))
            };
            if let Some((lx, lw)) = scan.lead_box {
                if (lx + lw - gx0).abs() < 1.5 {
                    x0 = x0.min(lx);
                } else if (lx - gx1).abs() < 1.5 {
                    x1 = x1.max(lx + lw);
                }
            }
            if let Some((tx, tw)) = scan.trail_box {
                if (tx - gx1).abs() < 1.5 {
                    x1 = x1.max(tx + tw);
                } else if (tx + tw - gx0).abs() < 1.5 {
                    x0 = x0.min(tx);
                }
            }
            let (ry0, ry1) = if scan.min_y <= scan.max_y {
                (scan.min_y, scan.max_y)
            } else if scan.any_min_y <= scan.any_max_y {
                (scan.any_min_y, scan.any_max_y)
            } else {
                let m = line.metrics();
                (m.baseline - size * scale * 0.95, m.baseline + size * scale * 0.25)
            };
            let top = (origin[1] + ry0 - sb.style.pad_top() * scale).round();
            let bot = (origin[1] + ry1 + sb.style.pad_bottom() * scale).round();
            let l = (origin[0] + x0).round();
            let r = (origin[0] + x1).round();
            let rect = [l, top, (r - l).max(0.0), (bot - top).max(0.0)];
            if rect[2] <= 0.0 || rect[3] <= 0.0 {
                continue;
            }
            let lr = line.text_range();
            let (fs, fe) = if multi_frag_on_line && scan.frag_start < scan.frag_end {
                (scan.frag_start, scan.frag_end)
            } else {
                (lr.start.max(a), lr.end.min(b))
            };
            let has_start = !sb.style.is_open_start() && fs <= a && a < fe;
            let has_end = !sb.style.is_open_end() && fs < b && b <= fe;
            let frag_rtl = match (scan.left_cl, scan.right_cl) {
                (Some((_, _, lb, l_rtl, _)), Some((_, _, rb, _))) => match lb.cmp(&rb) {
                    std::cmp::Ordering::Greater => true,
                    std::cmp::Ordering::Less => false,
                    std::cmp::Ordering::Equal => l_rtl,
                },
                _ => layout.is_rtl(),
            };
            let (keep_left, keep_right) = if has_start && has_end {
                (true, true)
            } else if frag_rtl {
                (has_end, has_start)
            } else {
                (has_start, has_end)
            };
            let half = rect[2].min(rect[3]) * 0.5;
            let corners = [
                if keep_left { raw_corners[0].min(half) } else { 0.0 },
                if keep_right { raw_corners[1].min(half) } else { 0.0 },
                if keep_right { raw_corners[2].min(half) } else { 0.0 },
                if keep_left { raw_corners[3].min(half) } else { 0.0 },
            ];
            let ring_sides = ring.and_then(|(_, w)| {
                (!keep_left || !keep_right).then_some([
                    w,
                    if keep_right { w } else { 0.0 },
                    w,
                    if keep_left { w } else { 0.0 },
                ])
            });
            let byte = fe.saturating_sub(1) as u32;
            let mut deco = PaintedDeco::with_corners(
                Deco { rect, color: fill, radius: 0.0 },
                ring,
                corners,
                byte,
            )
            .with_text_range(fs as u32, fe as u32)
            .with_line(line_idx as u32);
            if let Some(sides) = ring_sides {
                deco = deco.with_ring_sides(sides);
            }
            out.push(deco);
        }
    }
}

#[cfg(test)]
#[path = "box_decos_tests.rs"]
mod tests;
