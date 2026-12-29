//! Backgrounds, borders and per-corner radii for padded [`SpanBox`] ranges.
use crate::*;
use rune_core::SmallVec;

#[cfg(test)]
use super::cursor::RangeBoxCache;
use super::cursor::range_boxes_into;
use super::decorations::{IntervalIndex, Visit, count_visit};

mod scratch;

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

const INLINE_BOX_SORT_THRESHOLD: usize = 16;
const DENSE_LINE_CACHE_LIMIT: usize = 64;

struct SpanBoxInlineBoxes(SmallVec<(u64, f32, f32), 4>);

impl SpanBoxInlineBoxes {
    fn from_entries(mut entries: SmallVec<(u64, f32, f32), 4>) -> Self {
        if entries.len() > INLINE_BOX_SORT_THRESHOLD {
            rune_core::sort::sort_by_u64_key_stable(entries.as_mut_slice(), |e| e.0);
        }
        Self(entries)
    }

    #[inline]
    fn get(&self, id: u64) -> Option<(f32, f32)> {
        let entries = self.0.as_slice();
        if entries.len() <= INLINE_BOX_SORT_THRESHOLD {
            return entries.iter().rev().find_map(|&(k, x, w)| (k == id).then_some((x, w)));
        }
        let idx = entries.partition_point(|&(k, _, _)| k <= id);
        if idx == 0 {
            return None;
        }
        let (k, x, w) = entries[idx - 1];
        (k == id).then_some((x, w))
    }
}

struct SpanBoxShapedRun {
    start: usize,
    end: usize,
    any_ry0: f32,
    any_ry1: f32,
    cluster_range: core::ops::Range<u32>,
    seen_gen: u32,
    rtl: bool,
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
    inline_boxes: SpanBoxInlineBoxes,
    shaped_runs: Vec<SpanBoxShapedRun>,
    clusters: Vec<SpanBoxCluster>,
    scan_gen: u32,
    glyph_runs: IntervalIndex<SpanBoxGlyphRun, f32>,
    zero_adv_runs: Vec<SpanBoxGlyphRun>,
}

#[cfg(test)]
enum SpanBoxLineCache {
    Dense { min_line: usize, span: usize, slots: Vec<Option<SpanBoxLine>> },
    Sparse(FxHashMap<usize, SpanBoxLine>),
}

#[cfg(test)]
impl SpanBoxLineCache {
    fn new(vis: std::ops::Range<usize>) -> Self {
        let span = vis.end.saturating_sub(vis.start);
        if (1..=DENSE_LINE_CACHE_LIMIT).contains(&span) {
            Self::Dense { min_line: vis.start, span, slots: Vec::new() }
        } else {
            Self::Sparse(FxHashMap::default())
        }
    }

    #[cold]
    fn promote_to_sparse(&mut self) {
        let mut map = FxHashMap::default();
        if let Self::Dense { min_line, slots, .. } = self {
            for (i, slot) in slots.drain(..).enumerate() {
                if let Some(line) = slot {
                    map.insert(*min_line + i, line);
                }
            }
        }
        *self = Self::Sparse(map);
    }

    #[inline]
    fn get_or_insert_with(
        &mut self,
        line_idx: usize,
        build: impl FnOnce() -> SpanBoxLine,
    ) -> &mut SpanBoxLine {
        let out_of_range = matches!(
            self,
            Self::Dense { min_line, span, .. }
                if line_idx.checked_sub(*min_line).is_none_or(|o| o >= *span)
        );
        if out_of_range {
            self.promote_to_sparse();
        }
        match self {
            Self::Dense { min_line, span, slots } => {
                let offset = line_idx - *min_line;
                if slots.is_empty() {
                    slots.reserve_exact(*span);
                    slots.resize_with(*span, || None);
                }
                slots[offset].get_or_insert_with(build)
            }
            Self::Sparse(map) => map.entry(line_idx).or_insert_with(build),
        }
    }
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
    #[cfg(test)]
    fn new(line: &LineView<'_>) -> Self {
        Self::new_from_pool(line, &mut scratch::SpanBoxLinePool::default())
    }

    fn new_from_pool(line: &LineView<'_>, free_vecs: &mut scratch::SpanBoxLinePool) -> Self {
        let mut inline_boxes = free_vecs.take_inline_boxes();
        let mut shaped_runs = free_vecs.shaped_runs.pop().unwrap_or_default();
        let mut clusters = free_vecs.clusters.pop().unwrap_or_default();
        let mut glyph_runs = free_vecs.glyph_runs.pop().unwrap_or_default();
        let mut zero_adv_runs = free_vecs.zero_adv_runs.pop().unwrap_or_default();
        shaped_runs.clear();
        clusters.clear();
        glyph_runs.clear();
        zero_adv_runs.clear();
        let (mut x_sorted, mut prev_x0) = (true, f32::NEG_INFINITY);
        let mut last_run: Option<(usize, crate::engine::BidiLevel, u32)> = None;
        let mut cl_order = 0u32;
        for item in line.items() {
            match item {
                PositionedItem::InlineBox(ib) if ib.id & SPAN_BOX != 0 => {
                    inline_boxes.push((ib.id, ib.x, ib.width));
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
                        let cluster_start = clusters.len();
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
                            let run_clusters = &mut clusters[cluster_start..];
                            if !cl_sorted {
                                rune_core::sort::small_sort_unstable_by(run_clusters, |a, b| a.start < b.start);
                            }
                            let mut max_end = 0usize;
                            for c in run_clusters {
                                max_end = max_end.max(c.end);
                                c.max_end = max_end;
                            }
                        }
                        let cluster_range = match (u32::try_from(cluster_start), u32::try_from(clusters.len())) {
                            (Ok(start), Ok(end)) => start..end,
                            _ => {
                                let end = u32::try_from(cluster_start).unwrap_or(u32::MAX);
                                clusters.truncate(end as usize);
                                end..end
                            }
                        };
                        let slot = shaped_runs.len() as u32;
                        shaped_runs.push(SpanBoxShapedRun {
                            start: r.start,
                            end: r.end,
                            any_ry0: ry0,
                            any_ry1: ry1,
                            cluster_range,
                            seen_gen: 0,
                            rtl,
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
        Self {
            inline_boxes: SpanBoxInlineBoxes::from_entries(inline_boxes),
            shaped_runs,
            clusters,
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
        let Self { inline_boxes, shaped_runs, clusters, scan_gen, glyph_runs, zero_adv_runs } = self;
        let (lead_id, trail_id) = ids;
        let (a, b) = (range.start, range.end);
        let (gx0, gx1) = gx;
        let mut s = FragmentScan::empty();
        s.lead_box = inline_boxes.get(lead_id);
        s.trail_box = inline_boxes.get(trail_id);
        if *scan_gen == u32::MAX {
            for sr in shaped_runs.iter_mut() {
                sr.seen_gen = 0;
            }
            *scan_gen = 1;
        } else {
            *scan_gen += 1;
        }
        let stamp_gen = *scan_gen;
        let clusters = clusters.as_slice();
        let mut scan_run_clusters = |s: &mut FragmentScan, slot: u32| {
            let sr = &mut shaped_runs[slot as usize];
            if sr.seen_gen == stamp_gen {
                return;
            }
            sr.seen_gen = stamp_gen;
            let run_clusters = &clusters[sr.cluster_range.start as usize..sr.cluster_range.end as usize];
            if run_clusters.is_empty() { return; }
            let lo = run_clusters.partition_point(|c| c.max_end <= a);
            for cl in &run_clusters[lo..] {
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

#[inline]
fn visible_byte_span(layout: &BrokenParagraph, lo: usize, hi: usize) -> Option<(usize, usize)> {
    let byte_lo = (lo..hi).find_map(|i| {
        let lr = layout.get(i)?.text_range();
        if lr.start <= lr.end { Some(lr.start) } else { None }
    })?;
    let byte_hi = (lo..hi)
        .rev()
        .find_map(|i| {
            let lr = layout.get(i)?.text_range();
            if lr.start <= lr.end { Some(lr.end) } else { None }
        })
        .unwrap_or(byte_lo);
    Some((byte_lo, byte_hi))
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
    let line_count = layout.len();
    let vis = lines.start.min(line_count)..lines.end.min(line_count);
    if span_boxes.is_empty() || vis.is_empty() {
        return;
    }
    let vis_bytes = if vis.start > 0 || vis.end < line_count {
        let Some(span) = visible_byte_span(layout, vis.start, vis.end) else {
            return;
        };
        Some(span)
    } else {
        None
    };
    let multi = span_boxes.len() > 1;
    scratch::with_box_deco_scratch(|scratch| {
        scratch.prepare(vis.clone());
        for (i, sb) in span_boxes.iter().enumerate() {
            if !sb.style.is_painted() {
                continue;
            }
            let (a, b) = (sb.start as usize, sb.end as usize);
            if a >= b {
                continue;
            }
            if let Some((vis_lo, vis_hi)) = vis_bytes
                && (b <= vis_lo || a >= vis_hi)
            {
                continue;
            }
            if multi {
                scratch.box_cache.range_boxes_into(layout, 0, a, b, &mut scratch.rects);
            } else {
                scratch.intervals.clear();
                range_boxes_into(layout, a, b, false, &mut scratch.rects, &mut scratch.intervals);
            }
            if scratch.rects.is_empty() {
                continue;
            }
            let lead_id = SPAN_BOX | (i as u64) << 1;
            let trail_id = lead_id | 1;
            let fill = sb.style.bg_color().unwrap_or(Color::TRANSPARENT);
            let ring = sb.style.border_ring().map(|(c, w)| (c, w * scale));
            let raw_corners = sb.style.corner_radii().map(|r| r * scale);
            for bi in 0..scratch.rects.len() {
                let (bb, line_idx) = scratch.rects[bi];
                if !vis.contains(&line_idx) {
                    continue;
                }
                let Some(line) = layout.get(line_idx) else { continue };
                let (gx0, gx1) = (bb.x0, bb.x1);
                if gx1 <= gx0 {
                    continue;
                }
                let multi_frag_on_line = (bi > 0 && scratch.rects[bi - 1].1 == line_idx)
                    || (bi + 1 < scratch.rects.len() && scratch.rects[bi + 1].1 == line_idx);
                let (mut x0, mut x1) = (gx0, gx1);
                let scan = if (multi || multi_frag_on_line)
                    && let Some(cached) = scratch.line_for_scan(line_idx, &line, multi_frag_on_line)
                {
                    cached.scan((lead_id, trail_id), a..b, (gx0, gx1))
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
    });
}

#[cfg(test)]
#[path = "box_decos_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "box_decos/box_decos_fast_tests.rs"]
mod fast_tests;

#[cfg(test)]
mod cull_tests {
    use super::*;
    use crate::Alignment;
    use crate::layout::cursor::{take_range_box_cluster_visits, take_range_box_line_visits};
    use crate::layout::rich::TextInput;

    #[derive(Debug, PartialEq, Eq)]
    struct DecoBits {
        rect: [u32; 4],
        color: [u32; 4],
        radius: u32,
        ring: Option<([u32; 4], u32)>,
        ring_sides: Option<[u32; 4]>,
        corners: Option<[u32; 4]>,
        pattern: Option<[u32; 5]>,
        byte: u32,
        start_byte: u32,
        end_byte: u32,
        line_index: u32,
        kind: PaintedDecoKind,
    }

    fn color_bits(c: Color) -> [u32; 4] {
        [c.r.to_bits(), c.g.to_bits(), c.b.to_bits(), c.a.to_bits()]
    }

    fn deco_bits(d: &PaintedDeco) -> DecoBits {
        DecoBits {
            rect: d.rect.map(f32::to_bits),
            color: color_bits(d.color),
            radius: d.radius.to_bits(),
            ring: d.ring.map(|(c, w)| (color_bits(c), w.to_bits())),
            ring_sides: d.ring_sides.map(|s| s.map(f32::to_bits)),
            corners: d.corners.map(|c| c.map(f32::to_bits)),
            pattern: d.pattern.map(|p| {
                [p.mode.to_bits(), p.thickness.to_bits(), p.period.to_bits(), p.aux.to_bits(), p.phase.to_bits()]
            }),
            byte: d.byte,
            start_byte: d.start_byte,
            end_byte: d.end_byte,
            line_index: d.line_index,
            kind: d.kind,
        }
    }

    fn layout_boxes(
        ts: &mut TextSystem,
        content: &str,
        span_boxes: &[SpanBoxRun],
        style: TextStyle,
        scale: f32,
        dir: TextDir,
    ) -> Rc<BrokenParagraph> {
        let input = TextInput {
            content,
            spans: &[],
            blocks: &[],
            code_block: crate::CodeBlockLayout::DEFAULT,
            pills: &[],
            span_boxes,
            inline_boxes: &[],
            line_widgets: &[],
            no_wrap_ranges: &[],
            span_styles: &[],
            element_features: &[],
            mono_tab_columns: crate::DEFAULT_MONO_TAB_COLUMNS,
            line_height_mode: crate::LineHeightMode::Relative,
            text_indent: 0.0,
            hanging_indent: crate::HangingIndent::None,
            line_layouts: &[],
            style,
            shape_key: None,
            wrap_anywhere: false,
            pretty: false,
            total_fit: false,
            redacted: false,
            masked_display: false, word_break: crate::WordBreak::Normal, wrap_trailing_spaces: false, text_box_trim: crate::TextBoxTrim::None, text_box_edge: crate::TextBoxEdge::TEXT, balance: false, word_spacing: 0.0, font_width: crate::FontWidth::NORMAL, font_synthesis: crate::FontSynthesis::ALL,
            by_line: false,
            by_paragraph: false,
            dir,
            language: None,
        };
        ts.layout_for_spec(&input, scale, None, Alignment::Start)
    }

    #[test]
    fn span_box_in_lines_matches_full_and_culls_offscreen() {
        let mut ts = TextSystem::default();
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let scale = 2.0;
        let origin = [4.0, 8.0];
        let bg = Color { r: 0.2, g: 0.25, b: 0.35, a: 1.0 };
        let ring = Color { r: 0.5, g: 0.7, b: 1.0, a: 1.0 };
        let chip = SpanBox::new().bg(bg).border(ring, 1.0).corners([4.0; 4]).pad_x(6.0, 6.0);
        let wrap = SpanBox::new().bg(bg).border(ring, 1.0).corners([2.0, 5.0, 6.0, 3.0]);
        let src = "first chip0 alpha\nsecond chip1 beta\nthird e\u{0301} مرحبا بالعالم gamma\nfourth chip3 delta\nfifth chip4 omega";
        let find = |needle: &str| {
            let a = src.find(needle).unwrap() as u32;
            (a, a + needle.len() as u32)
        };
        let (c0, c1, c3, c4) = (find("chip0"), find("chip1"), find("chip3"), find("chip4"));
        let e_at = src.find("e\u{0301}").unwrap() as u32;
        let l1 = src.find("second").unwrap() as u32;
        let l2 = src.find("third").unwrap() as u32;
        let bidi_end = (src.find("مرحبا").unwrap() + "مرحبا".len()) as u32;
        let l3_end = (src.find("delta").unwrap() + "delta".len()) as u32;
        // Unsorted, overlapping, straddling, and BiDi-splitting runs; padded `c1` stays at index 2.
        let runs = [
            SpanBoxRun { start: c4.0, end: c4.1, style: chip },
            SpanBoxRun { start: c0.0, end: c0.1, style: chip },
            SpanBoxRun { start: c1.0, end: c1.1, style: chip },
            SpanBoxRun { start: c0.0, end: c4.1, style: wrap },
            SpanBoxRun { start: l1, end: l3_end, style: wrap },
            SpanBoxRun { start: l2, end: bidi_end, style: wrap },
            SpanBoxRun { start: e_at, end: e_at + 1, style: wrap },
            SpanBoxRun { start: c3.0, end: c3.1, style: chip },
            SpanBoxRun { start: c1.0, end: c1.0, style: chip },
            SpanBoxRun { start: c1.0, end: c1.1, style: SpanBox::new() },
            SpanBoxRun { start: c1.1, end: c1.0, style: chip },
        ];
        for dir in [TextDir::Fixed(Flow::Ltr), TextDir::Fixed(Flow::Rtl)] {
            let layout = layout_boxes(&mut ts, src, &runs, style, scale, dir);
            let n = layout.len();
            assert_eq!(n, 5);
            let mut full = Vec::new();
            span_box_decorations(&layout, &runs, style.size, scale, origin, &mut full);
            assert!(!full.is_empty());
            for lo in 0..=n {
                for hi in lo..=(n + 2) {
                    let mut got = Vec::new();
                    span_box_decorations_in_lines(&layout, lo..hi, &runs, style.size, scale, origin, &mut got);
                    let got_bits: Vec<DecoBits> = got.iter().map(deco_bits).collect();
                    let want_bits: Vec<DecoBits> = full
                        .iter()
                        .filter(|d| (d.line_index as usize) >= lo && (d.line_index as usize) < hi)
                        .map(deco_bits)
                        .collect();
                    assert_eq!(got_bits, want_bits, "{dir:?} lines {lo}..{hi}");
                }
            }
            // Empty, reversed, out-of-bounds, and all-offscreen queries touch zero range-box lines.
            let offscreen = [
                SpanBoxRun { start: c0.0, end: c0.1, style: chip },
                SpanBoxRun { start: c4.0, end: c4.1, style: chip },
            ];
            let rev_hi = n - 1;
            for (slice, range) in [
                (&runs[..], 2..2),
                (&runs[..], rev_hi..1),
                (&runs[..], n..(n + 3)),
                (&offscreen[..], 2..3),
                (&offscreen[..1], 4..5),
                (&offscreen[1..], 0..1),
            ] {
                take_range_box_line_visits();
                take_range_box_cluster_visits();
                take_span_box_cluster_visits();
                let mut out = Vec::new();
                span_box_decorations_in_lines(&layout, range.clone(), slice, style.size, scale, origin, &mut out);
                assert!(out.is_empty(), "{dir:?} expected empty for {range:?}");
                assert_eq!(take_range_box_line_visits(), 0, "{dir:?} {range:?}");
                assert_eq!(take_range_box_cluster_visits(), 0, "{dir:?} {range:?}");
                assert_eq!(take_span_box_cluster_visits(), 0, "{dir:?} {range:?}");
            }
            // Single visible run exercises the uncached `range_boxes_into` path.
            let mut single_full = Vec::new();
            span_box_decorations(&layout, std::slice::from_ref(&runs[2]), style.size, scale, origin, &mut single_full);
            let mut single_sub = Vec::new();
            span_box_decorations_in_lines(&layout, 1..2, std::slice::from_ref(&runs[2]), style.size, scale, origin, &mut single_sub);
            assert!(!single_sub.is_empty());
            let sf: Vec<DecoBits> = single_full.iter().map(deco_bits).collect();
            let ss: Vec<DecoBits> = single_sub.iter().map(deco_bits).collect();
            assert_eq!(ss, sf);
        }
    }
}
