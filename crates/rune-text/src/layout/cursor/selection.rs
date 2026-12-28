//! Selection range boxes, pill inline-box iteration, and visual caret stepping.

use crate::*;
use rune_core::SmallVec;

pub(super) const INLINE_INTERVALS: usize = 16;
pub(super) const INLINE_STOPS: usize = 32;

use super::{
    font_newline_width, line_for_cursor, line_is_rtl, line_vertical_bounds,
    primary_x_on_line, replaced_inline_cluster, snap_to_line_cluster, trailing_affinity,
};

#[cfg(test)]
thread_local! {
    static RANGE_BOX_LINE_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static RANGE_BOX_CLUSTER_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
#[cfg(test)]
#[inline]
fn count_range_box_line_visit() { RANGE_BOX_LINE_VISITS.with(|c| c.set(c.get() + 1)); }
#[cfg(not(test))]
#[inline]
fn count_range_box_line_visit() {}
#[cfg(test)]
pub(crate) fn take_range_box_line_visits() -> usize { RANGE_BOX_LINE_VISITS.with(|c| c.replace(0)) }
#[cfg(test)]
#[inline]
fn count_range_box_cluster_visit() { RANGE_BOX_CLUSTER_VISITS.with(|c| c.set(c.get() + 1)); }
#[cfg(not(test))]
#[inline]
fn count_range_box_cluster_visit() {}
#[cfg(test)]
pub(crate) fn take_range_box_cluster_visits() -> usize { RANGE_BOX_CLUSTER_VISITS.with(|c| c.replace(0)) }

pub(crate) type PillBoxLookup = FxHashMap<u64, (usize, bool)>;

/// Visits positive-width [`PILL_BOX`] inline boxes on `line` as `(ib, start, replaced_end)`.
/// When `replaced_only`, skips non-replaced boxes without scanning `layout.inline_boxes()`.
pub(crate) fn for_each_pill_box(layout: &BrokenParagraph, line: &LineView<'_>, replaced_only: bool, f: impl FnMut(InlineBoxView<'_>, usize, Option<usize>)) {
    let mut lookup = None;
    for_each_pill_box_with_lookup(layout, line, replaced_only, &mut lookup, f);
}

pub(crate) fn for_each_pill_box_with_lookup(layout: &BrokenParagraph, line: &LineView<'_>, replaced_only: bool, lookup: &mut Option<PillBoxLookup>, mut f: impl FnMut(InlineBoxView<'_>, usize, Option<usize>)) {
    if layout.inline_boxes().next().is_none() { return; }
    for item in line.items() {
        if let PositionedItem::InlineBox(ib) = item && ib.id & PILL_BOX != 0 && (!replaced_only || ib.id & 1 == 0) && ib.width > 0.0 {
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

/// Clamps vertical overlap between consecutive distinct visual line groups in `rects`.
///
/// Parley's `quantize = true` rounds `block_max_coord = (top + lh).round()` while advancing
/// `line_y += lh` unrounded, so fractional line heights (`>= 0.5` fractional part, e.g. 34.5 px
/// or 33.6 px) cause line `N`'s `block_max_coord` to overshoot line `N + 1`'s `block_min_coord`
/// by 1 px. Negative half-leading or tall inline boxes can likewise push a line's highlight into
/// its neighbour. Single-line selections and already-non-overlapping lines stay bit-identical.
pub(crate) fn clamp_adjacent_line_overlaps_by(
    rects: &mut [(BoundingBox, usize)],
    mut same_band: impl FnMut(usize, usize) -> bool,
    mut seam: impl FnMut(usize, usize) -> Option<f64>,
) {
    if rects.len() < 2 {
        return;
    }
    let mut prev_start = 0usize;
    let mut prev_end = 1usize;
    while prev_end < rects.len() && rects[prev_end].1 == rects[prev_start].1 {
        prev_end += 1;
    }
    while prev_end < rects.len() {
        let curr_start = prev_end;
        let curr_li = rects[curr_start].1;
        let mut curr_end = curr_start + 1;
        while curr_end < rects.len() && rects[curr_end].1 == curr_li {
            curr_end += 1;
        }
        let prev_li = rects[prev_start].1;
        if curr_li > prev_li && same_band(prev_li, curr_li) {
            let (mut prev_min_y0, mut prev_max_y1) = (f64::INFINITY, f64::NEG_INFINITY);
            for (bb, _) in &rects[prev_start..prev_end] {
                prev_min_y0 = prev_min_y0.min(f64::from(bb.y0));
                prev_max_y1 = prev_max_y1.max(f64::from(bb.y1));
            }
            let (mut curr_min_y0, mut curr_max_y1) = (f64::INFINITY, f64::NEG_INFINITY);
            for (bb, _) in &rects[curr_start..curr_end] {
                curr_min_y0 = curr_min_y0.min(f64::from(bb.y0));
                curr_max_y1 = curr_max_y1.max(f64::from(bb.y1));
            }
            if prev_max_y1 > curr_min_y0 {
                let split = seam(prev_li, curr_li)
                    .filter(|&y| y.is_finite() && y > prev_min_y0 && y < curr_max_y1)
                    .unwrap_or(0.5 * (prev_max_y1 + curr_min_y0)) as f32;
                for (bb, _) in &mut rects[prev_start..prev_end] {
                    bb.y1 = bb.y1.min(split).max(bb.y0);
                }
                for (bb, _) in &mut rects[curr_start..curr_end] {
                    bb.y0 = bb.y0.max(split).min(bb.y1);
                }
            }
        }
        prev_start = curr_start;
        prev_end = curr_end;
    }
}

/// Clamps vertical overlap between consecutive distinct lines of a single `layout`, preferring
/// `curr_line.metrics().block_min_coord` as the seam.
pub(crate) fn clamp_adjacent_line_overlaps(
    layout: &BrokenParagraph,
    rects: &mut [(BoundingBox, usize)],
) {
    clamp_adjacent_line_overlaps_by(
        rects,
        |_, _| true,
        |_, curr_li| layout.get(curr_li).map(|l| l.metrics().block_min_coord as f64),
    );
}

/// Line boxes (`(BoundingBox, line_idx)`) covering bytes `a..b` of `layout`. When `pill_boxes`
/// is true, a selected pill's leading and trailing chip boxes and replaced zero-advance
/// `INLINE_BOX` items are included in the highlight; when false (highlights, underlines,
/// strikethroughs, link hit boxes), regular chip/icon and `INLINE_BOX` items are excluded while
/// replaced inline-image boxes (`InlineImage`) are included with their own vertical extent so
/// highlights and links cover the image instead of leaving a gap.
#[doc(hidden)]
pub fn range_boxes(layout: &BrokenParagraph, a: usize, b: usize, pill_boxes: bool) -> Vec<(BoundingBox, usize)> {
    let mut rects = range_boxes_unclamped(layout, a, b, pill_boxes);
    clamp_adjacent_line_overlaps(layout, &mut rects);
    rects
}

/// Like [`range_boxes`], writing into caller-owned `rects` and reusing `intervals` scratch.
pub(crate) fn range_boxes_into(
    layout: &BrokenParagraph,
    a: usize,
    b: usize,
    pill_boxes: bool,
    rects: &mut Vec<(BoundingBox, usize)>,
    intervals: &mut Vec<(f64, f64, f64, f64)>,
) {
    range_boxes_unclamped_into(layout, a, b, pill_boxes, rects, intervals);
    clamp_adjacent_line_overlaps(layout, rects);
}

/// Binary-searches the first line with `line.text_range().end > a` (probing past `usize::MAX..0`
/// inline-only lines).
fn first_line_after(layout: &BrokenParagraph, a: usize) -> usize {
    let (mut lo, mut hi) = (0usize, layout.len());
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
    lo
}

/// Visits every `Run` on `line` in item order together with its exact `run_start_x` (`f32`),
/// tracking running `offset` in a single `O(R + I)` pass instead of calling Parley's `O(R)`
/// `Cluster::visual_offset()` per run.
fn for_each_line_run_with_x<'a>(
    line: &LineView<'a>,
    _plain: bool,
    mut f: impl FnMut(crate::RunView<'a>, f32),
) {
    for run in line.runs() {
        f(run, run.offset());
    }
}

enum IntervalScratch<'a> { Inline(SmallVec<(f64, f64, f64, f64), INLINE_INTERVALS>), Borrowed(&'a mut Vec<(f64, f64, f64, f64)>) }
impl IntervalScratch<'_> {
    #[inline] fn clear(&mut self) { match self { Self::Inline(v) => v.clear(), Self::Borrowed(v) => v.clear() } }
    #[inline] fn push(&mut self, item: (f64, f64, f64, f64)) { match self { Self::Inline(v) => v.push(item), Self::Borrowed(v) => v.push(item) } }
    #[inline] fn as_mut_slice(&mut self) -> &mut [(f64, f64, f64, f64)] { match self { Self::Inline(v) => v.as_mut_slice(), Self::Borrowed(v) => v.as_mut_slice() } }
}

#[inline]
pub(super) fn finish_line_intervals(intervals: &mut [(f64, f64, f64, f64)], line_ix: usize, rects: &mut Vec<(BoundingBox, usize)>) {
    if intervals.is_empty() { return; }
    // `small_sort_unstable_by` uses stable insertion sort for `<= 20` and unstable heapsort above,
    // so require strictly increasing `x0` past 20 to preserve exact permutation on equal `x0` keys.
    let strict = intervals.len() > 20;
    if !intervals.is_sorted_by(|p, q| {
        let ord = p.0.total_cmp(&q.0);
        !p.0.is_nan() && !q.0.is_nan() && if strict { ord.is_lt() } else { ord.is_le() }
    }) {
        rune_core::sort::small_sort_unstable_by(intervals, |p, q| p.0.total_cmp(&q.0).is_lt());
    }
    let mut cur = intervals[0];
    let mut emit = |(x0, x1, y0, y1): (f64, f64, f64, f64)| {
        if x1 > x0 { rects.push((BoundingBox::new(x0 as f32, y0 as f32, x1 as f32, y1 as f32), line_ix)); }
    };
    for &(x0, x1, y0, y1) in &intervals[1..] {
        if x0 <= cur.1 + 0.5 {
            cur.1 = cur.1.max(x1); cur.2 = cur.2.min(y0); cur.3 = cur.3.max(y1);
        } else {
            emit(cur);
            cur = (x0, x1, y0, y1);
        }
    }
    emit(cur);
}

pub(crate) fn range_boxes_unclamped(layout: &BrokenParagraph, a: usize, b: usize, pill_boxes: bool) -> Vec<(BoundingBox, usize)> {
    if a >= b || layout.is_empty() { return Vec::new(); }
    let (mut rects, mut intervals) = (Vec::new(), IntervalScratch::Inline(SmallVec::new()));
    range_boxes_unclamped_with(layout, a, b, pill_boxes, &mut rects, &mut intervals);
    rects
}

/// Like [`range_boxes_unclamped`], writing into caller-owned `rects` and reusing `intervals` scratch.
pub(crate) fn range_boxes_unclamped_into(layout: &BrokenParagraph, a: usize, b: usize, pill_boxes: bool, rects: &mut Vec<(BoundingBox, usize)>, intervals: &mut Vec<(f64, f64, f64, f64)>) {
    range_boxes_unclamped_with(layout, a, b, pill_boxes, rects, &mut IntervalScratch::Borrowed(intervals));
}

fn range_boxes_unclamped_with(layout: &BrokenParagraph, a: usize, b: usize, pill_boxes: bool, rects: &mut Vec<(BoundingBox, usize)>, intervals: &mut IntervalScratch<'_>) {
    rects.clear();
    intervals.clear();
    let n = layout.len();
    if a >= b || n == 0 { return; }
    let (range, plain, justified) = (a..b, layout.inline_boxes().next().is_none(), layout.alignment() == Alignment::Justify);
    let (mut pill_lookup, mut inline_lookup) = (None, None);
    let lo = first_line_after(layout, a);

    for line_ix in lo..n {
        count_range_box_line_visit();
        let Some(line) = layout.get(line_ix) else { break };
        let lr = line.text_range();
        if lr.start > lr.end { continue; }
        if lr.start >= b { break; }
        if lr.end <= a { continue; }
        let m = line.metrics();
        let (line_min, line_max) = line_vertical_bounds(&m);
        let (newline_ws, newline_rtl) = if line.break_reason() == BreakReason::Explicit && lr.end > lr.start && range.contains(&(lr.end - 1)) {
            layout.cluster_at_byte(lr.end - 1).map_or((0.0, false), |c| {
                let run = c.run();
                (font_newline_width(&run.metrics()), c.is_rtl())
            })
        } else { (0.0, false) };
        let start = (m.inline_min_coord + m.offset) as f64;
        let end = if justified && plain { start + line.runs().map(|r| r.advance() as f64).sum::<f64>() } else { start + m.advance as f64 };
        intervals.clear();
        if plain && a <= lr.start && lr.end <= b {
            intervals.push((start, end, line_min, line_max));
        } else {
            for_each_line_run_with_x(&line, plain, |run, run_x| {
                if is_hidden_size(run.font_size()) { return; }
                let rr = run.text_range();
                if (rr.start < rr.end && rr.end <= a) || b <= rr.start { return; }
                let mut cx = run_x as f64;
                for cl in run.visual_clusters() {
                    count_range_box_cluster_visit();
                    let adv = cl.advance() as f64;
                    if range.contains(&cl.text_range().start) && adv > 0.0 { intervals.push((cx, cx + adv, line_min, line_max)); }
                    cx += adv;
                }
            });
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
            if pill_boxes && !plain {
                for item in line.items() {
                    if let PositionedItem::InlineBox(ib) = item && ib.id & (INLINE_BOX | SPAN_BOX) != 0 && ib.width > 0.0 {
                        let map = inline_lookup.get_or_insert_with(|| {
                            layout.inline_boxes().filter(|b| b.id & (INLINE_BOX | SPAN_BOX) != 0).map(|b| (b.id, b.index)).collect::<FxHashMap<_, _>>()
                        });
                        let Some(&index) = map.get(&ib.id) else { continue };
                        if ib.id & SPAN_BOX != 0 {
                            // Bridge SpanBox padding only when the selection crosses that edge.
                            if a < index && index < b {
                                intervals.push((ib.x as f64, (ib.x + ib.width) as f64, line_min, line_max));
                            }
                        } else if let Some(cl) = replaced_inline_cluster(layout, index) && index < b && a < cl.text_range().end {
                            intervals.push((ib.x as f64, (ib.x + ib.width) as f64, line_min.min(ib.y as f64), line_max.max((ib.y + ib.height) as f64)));
                        }
                    }
                }
            }
        }
        if newline_ws > 0.0 {
            intervals.push(if newline_rtl { (start - newline_ws, start, line_min, line_max) } else { (end, end + newline_ws, line_min, line_max) });
        }
        finish_line_intervals(intervals.as_mut_slice(), line_ix, rects);
    }
}

struct CachedBoxLine {
    clusters: Vec<(usize, f64, f64)>,
    replaced_images: Vec<(usize, usize, usize, f64, f64, f64, f64)>,
    newline: Option<(usize, f64, f64)>,
    start: f64,
    end: f64,
    line_min: f64,
    line_max: f64,
}

impl CachedBoxLine {
    fn new(
        layout: &BrokenParagraph,
        line: &LineView<'_>,
        lr: &std::ops::Range<usize>,
        plain: bool,
        justified: bool,
        pill_lookup: &mut Option<PillBoxLookup>,
    ) -> Self {
        let m = line.metrics();
        let (line_min, line_max) = line_vertical_bounds(&m);
        let start = (m.inline_min_coord + m.offset) as f64;
        let end = if justified && plain {
            start + line.runs().map(|r| r.advance() as f64).sum::<f64>()
        } else {
            start + m.advance as f64
        };
        let newline = if line.break_reason() == BreakReason::Explicit && lr.end > lr.start {
            let nl_byte = lr.end - 1;
            layout.cluster_at_byte(nl_byte).and_then(|c| {
                let ws = font_newline_width(&c.run().metrics());
                (ws > 0.0).then(|| {
                    let (x0, x1) = if c.is_rtl() { (start - ws, start) } else { (end, end + ws) };
                    (nl_byte, x0, x1)
                })
            })
        } else {
            None
        };
        let mut clusters: Vec<(usize, f64, f64)> = Vec::new();
        let (mut sorted, mut prev_bs) = (true, 0usize);
        for_each_line_run_with_x(line, plain, |run, run_x| {
            if is_hidden_size(run.font_size()) { return; }
            let mut cx = run_x as f64;
            for cl in run.visual_clusters() {
                count_range_box_cluster_visit();
                let adv = cl.advance() as f64;
                if adv > 0.0 {
                    let bs = cl.text_range().start;
                    if bs < prev_bs { sorted = false; }
                    prev_bs = bs;
                    clusters.push((bs, cx, cx + adv));
                }
                cx += adv;
            }
        });
        if !sorted {
            rune_core::sort::small_sort_unstable_by(&mut clusters, |a, b| a.0 < b.0);
        }
        let mut replaced_images: Vec<(usize, usize, usize, f64, f64, f64, f64)> = Vec::new();
        for_each_pill_box_with_lookup(layout, line, true, pill_lookup, |ib, index, replaced_end| {
            if let Some(end_idx) = replaced_end {
                replaced_images.push((
                    index,
                    end_idx,
                    end_idx,
                    ib.x as f64,
                    (ib.x + ib.width) as f64,
                    ib.y as f64,
                    (ib.y + ib.height) as f64,
                ));
            }
        });
        if replaced_images.len() > 1 {
            if !replaced_images.is_sorted_by_key(|a| a.0) {
                rune_core::sort::small_sort_unstable_by(&mut replaced_images, |a, b| a.0 < b.0);
            }
            let mut max_end = 0usize;
            for img in &mut replaced_images {
                max_end = max_end.max(img.1);
                img.2 = max_end;
            }
        }
        Self { clusters, replaced_images, newline, start, end, line_min, line_max }
    }
}

/// Per-pass cache for repeated `range_boxes(..., false)` queries across decorations on the same
/// layout(s): builds each touched `(para_idx, line_ix)` once in `O(G)` and answers each `a..b`
/// query in `O(log G + k)` with 0-ULP bit-exact parity.
#[derive(Default)]
pub(crate) struct RangeBoxCache {
    lines: FxHashMap<(usize, usize), CachedBoxLine>,
    pill_lookups: FxHashMap<usize, Option<PillBoxLookup>>,
    intervals: SmallVec<(f64, f64, f64, f64), INLINE_INTERVALS>,
}

impl RangeBoxCache {
    /// Clears all cached lines, pill lookups, and interval scratch, shrinking or dropping
    /// backing allocations that exceed `max_entries`.
    pub(crate) fn clear_and_cap(&mut self, max_entries: usize) {
        let usable = crate::hash_usable_cap(max_entries);
        self.lines.clear();
        if self.lines.capacity() > usable {
            self.lines.shrink_to(max_entries);
        }
        self.pill_lookups.clear();
        if self.pill_lookups.capacity() > usable {
            self.pill_lookups.shrink_to(max_entries);
        }
        self.intervals.clear();
        if self.intervals.spilled() && self.intervals.capacity() > max_entries {
            self.intervals = SmallVec::new();
        }
    }

    #[cfg(test)]
    pub(crate) fn stats(&self) -> ([usize; 3], [usize; 3], bool) {
        (
            [self.lines.len(), self.pill_lookups.len(), self.intervals.len()],
            [self.lines.capacity(), self.pill_lookups.capacity(), self.intervals.capacity()],
            self.intervals.spilled(),
        )
    }

    pub(crate) fn range_boxes(
        &mut self,
        layout: &BrokenParagraph,
        para_idx: usize,
        a: usize,
        b: usize,
    ) -> Vec<(BoundingBox, usize)> {
        let mut rects = Vec::new();
        self.range_boxes_into(layout, para_idx, a, b, &mut rects);
        rects
    }

    pub(crate) fn range_boxes_into(
        &mut self,
        layout: &BrokenParagraph,
        para_idx: usize,
        a: usize,
        b: usize,
        rects: &mut Vec<(BoundingBox, usize)>,
    ) {
        self.range_boxes_unclamped_into(layout, para_idx, a, b, rects);
        clamp_adjacent_line_overlaps(layout, rects);
    }

    fn range_boxes_unclamped_into(
        &mut self,
        layout: &BrokenParagraph,
        para_idx: usize,
        a: usize,
        b: usize,
        rects: &mut Vec<(BoundingBox, usize)>,
    ) {
        rects.clear();
        self.intervals.clear();
        let n = layout.len();
        if a >= b || n == 0 { return; }
        let plain = layout.inline_boxes().next().is_none();
        let justified = layout.alignment() == Alignment::Justify;
        let lo = first_line_after(layout, a);

        for line_ix in lo..n {
            count_range_box_line_visit();
            let Some(line) = layout.get(line_ix) else { break };
            let lr = line.text_range();
            if lr.start > lr.end { continue; }
            if lr.start >= b { break; }
            if lr.end <= a { continue; }
            self.intervals.clear();
            if plain && a <= lr.start && lr.end <= b && !self.lines.contains_key(&(para_idx, line_ix)) {
                let m = line.metrics();
                let (line_min, line_max) = line_vertical_bounds(&m);
                let start = (m.inline_min_coord + m.offset) as f64;
                let end = if justified {
                    start + line.runs().map(|r| r.advance() as f64).sum::<f64>()
                } else {
                    start + m.advance as f64
                };
                self.intervals.push((start, end, line_min, line_max));
                if line.break_reason() == BreakReason::Explicit && lr.end > lr.start && a < lr.end && lr.end - 1 < b
                    && let Some(c) = layout.cluster_at_byte(lr.end - 1)
                {
                    let ws = font_newline_width(&c.run().metrics());
                    if ws > 0.0 {
                        self.intervals.push(if c.is_rtl() {
                            (start - ws, start, line_min, line_max)
                        } else {
                            (end, end + ws, line_min, line_max)
                        });
                    }
                }
            } else {
                let pill_lookup = self.pill_lookups.entry(para_idx).or_default();
                let cached = self.lines.entry((para_idx, line_ix)).or_insert_with(|| {
                    CachedBoxLine::new(layout, &line, &lr, plain, justified, pill_lookup)
                });
                if plain && a <= lr.start && lr.end <= b {
                    self.intervals.push((cached.start, cached.end, cached.line_min, cached.line_max));
                } else {
                    let lo_cl = cached.clusters.partition_point(|&(bs, _, _)| bs < a);
                    for &(bs, x0, x1) in &cached.clusters[lo_cl..] {
                        if bs >= b { break; }
                        count_range_box_cluster_visit();
                        self.intervals.push((x0, x1, cached.line_min, cached.line_max));
                    }
                    if !cached.replaced_images.is_empty() {
                        let lo_img = cached.replaced_images.partition_point(|img| img.2 <= a);
                        for &(start, end, _, x0, x1, y0, y1) in &cached.replaced_images[lo_img..] {
                            if start >= b { break; }
                            if a < end {
                                self.intervals.push((x0, x1, y0, y1));
                            }
                        }
                    }
                }
                if let Some((nl_byte, nx0, nx1)) = cached.newline && a <= nl_byte && nl_byte < b {
                    self.intervals.push((nx0, nx1, cached.line_min, cached.line_max));
                }
            }
            finish_line_intervals(&mut self.intervals, line_ix, rects);
        }
    }
}

/// One visual step left (`!right`) or right (`right`), by cluster or `word`, across the line
/// holding `(at, side)`. Returns `None` at the line's visual edge that way.
pub(super) fn line_stops(line: &LineView<'_>, base_rtl: bool) -> SmallVec<(usize, f32), INLINE_STOPS> {
    #[derive(Clone, Copy, Default)]
    struct ClusterStop {
        vis_idx: usize,
        start: usize,
        end: usize,
        leading: f32,
        trailing: f32,
        rtl: bool,
    }

    let mut clusters = SmallVec::<ClusterStop, INLINE_STOPS>::new();
    let mut first_x0: Option<f32> = None;
    let mut last_x1 = 0.0_f32;
    for vc in line.visual_clusters() {
        if vc.cluster.is_hard_line_break() {
            continue;
        }
        if first_x0.is_none() {
            first_x0 = Some(vc.x0);
        }
        last_x1 = vc.x1;
        let r = vc.cluster.text_range();
        let rtl = vc.cluster.is_rtl();
        let (leading, trailing) = if rtl { (vc.x1, vc.x0) } else { (vc.x0, vc.x1) };
        clusters.push(ClusterStop {
            vis_idx: clusters.len(),
            start: r.start,
            end: r.end,
            leading,
            trailing,
            rtl,
        });
    }
    let Some(first_x0) = first_x0 else {
        let mut out = SmallVec::new();
        out.push((line.text_range().start, line.metrics().inline_min_coord + line.metrics().offset));
        return out;
    };

    // One logical-order pass (`(start, vis_idx)`) — skipped when already sorted (LTR lines) —
    // avoids separate `bytes` and `by_end` allocations/sorts on non-overlapping lines.
    if !clusters.is_sorted_by_key(|c| (c.start, c.vis_idx)) {
        rune_core::sort::small_sort_unstable_by(&mut clusters, |a, b| (a.start, a.vis_idx) < (b.start, b.vis_idx));
    }
    let has_overlap = clusters.windows(2).any(|w| w[0].end > w[1].start);

    let mut stops: SmallVec<(usize, f32), INLINE_STOPS> = if has_overlap {
        let mut bytes: SmallVec<usize, { INLINE_STOPS * 2 }> = SmallVec::with_capacity(clusters.len() * 2);
        for c in &clusters { bytes.push(c.start); bytes.push(c.end); }
        rune_core::sort::sort_usize(&mut bytes);
        let (mut out, mut prev) = (SmallVec::with_capacity(clusters.len() + 1), None);
        for &b in &bytes {
            if prev != Some(b) { prev = Some(b); out.push((b, primary_x_on_line(line, base_rtl, b))); }
        }
        out
    } else {
        let fallback_x = line.metrics().inline_min_coord + line.metrics().offset;
        let (mut p_cur, mut n_cur) = (0usize, 0usize);
        let mut best_prev: Option<ClusterStop> = None;
        let mut last_byte: Option<usize> = None;
        let mut out = SmallVec::with_capacity(clusters.len() + 1);
        let mut emit_stop = |b: usize| {
            if last_byte == Some(b) {
                return;
            }
            last_byte = Some(b);
            while p_cur < clusters.len() && clusters[p_cur].end <= b {
                let c = clusters[p_cur];
                if best_prev.is_none_or(|bp| (c.end, c.vis_idx) >= (bp.end, bp.vis_idx)) {
                    best_prev = Some(c);
                }
                p_cur += 1;
            }
            while n_cur < clusters.len() && clusters[n_cur].start < b {
                n_cur += 1;
            }
            let next = clusters.get(n_cur).copied();
            let x = match (best_prev, next) {
                (Some(p), Some(n)) => {
                    if p.rtl == n.rtl {
                        p.trailing
                    } else {
                        let enclosing_rtl = p.vis_idx > n.vis_idx;
                        if p.rtl == enclosing_rtl { p.trailing } else { n.leading }
                    }
                }
                (Some(p), None) => {
                    if p.rtl == base_rtl { p.trailing } else if base_rtl { first_x0 } else { last_x1 }
                }
                (None, Some(n)) => {
                    if n.rtl == base_rtl { n.leading } else if base_rtl { last_x1 } else { first_x0 }
                }
                (None, None) => fallback_x,
            };
            out.push((b, x));
        };
        for c in &clusters {
            emit_stop(c.start);
            emit_stop(c.end);
        }
        out
    };
    let cmp_stop = |a: &(usize, f32), b: &(usize, f32)| {
        a.1.total_cmp(&b.1).then_with(|| if base_rtl { b.0.cmp(&a.0) } else { a.0.cmp(&b.0) })
    };
    if !stops.is_sorted_by(|a, b| cmp_stop(a, b) != std::cmp::Ordering::Greater) {
        rune_core::sort::small_sort_unstable_by(&mut stops, |a, b| cmp_stop(a, b).is_lt());
    }
    stops
}

#[doc(hidden)]
#[inline]
fn nth_visual_cluster<'a>(line: &LineView<'a>, idx: usize) -> Option<VisualClusterItem<'a>> {
    line.visual_clusters()
        .filter(|vc| !vc.cluster.is_hard_line_break())
        .nth(idx)
}

pub fn visual_step(layout: &BrokenParagraph, at: usize, side: crate::Affinity, right: bool, word: bool) -> Option<(usize, crate::Affinity)> {
    let (line_ix, line) = line_for_cursor(layout, at, side)?;
    let rtl = line_is_rtl(layout, &line);
    let stops = line_stops(&line, rtl);
    let snapped = snap_to_line_cluster(&line, at);
    let mut pos = stops.iter().position(|&(b, _)| b == snapped).unwrap_or_else(|| {
        let x = primary_x_on_line(&line, rtl, snapped);
        stops.iter().enumerate().min_by(|(_, a), (_, b)| (a.1 - x).abs().total_cmp(&(b.1 - x).abs())).map_or(0, |(i, _)| i)
    });
    let word_flags: SmallVec<(bool, bool, bool), INLINE_STOPS> = if word {
        line.visual_clusters()
            .filter(|vc| !vc.cluster.is_hard_line_break())
            .map(|vc| (vc.cluster.is_rtl(), vc.cluster.is_word_boundary(), vc.cluster.is_space_or_nbsp()))
            .collect()
    } else {
        SmallVec::new()
    };
    if !right {
        if pos == 0 { return None; }
        pos -= 1;
        if word && word_flags.len() + 1 == stops.len() {
            while pos > 0 {
                let (l_rtl, l_wb, l_sp) = word_flags[pos - 1];
                let (_, r_wb, r_sp) = word_flags[pos];
                let hit = if l_rtl {
                    l_wb && (l_sp || (r_wb && !r_sp))
                } else {
                    r_wb && !r_sp
                };
                if hit { break; }
                pos -= 1;
            }
        }
    } else {
        if pos + 1 >= stops.len() { return None; }
        pos += 1;
        if word && word_flags.len() + 1 == stops.len() {
            while pos + 1 < stops.len() {
                let (l_rtl, l_wb, l_sp) = word_flags[pos - 1];
                let (_, r_wb, _) = word_flags[pos];
                let hit = if l_rtl { l_wb && !l_sp } else { r_wb && !l_sp };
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
pub fn space_ahead(layout: &BrokenParagraph, at: usize, side: crate::Affinity, right: bool) -> bool {
    let Some((_, line)) = line_for_cursor(layout, at, side) else { return false };
    let rtl = line_is_rtl(layout, &line);
    let stops = line_stops(&line, rtl);
    let cluster_count = line.visual_clusters().filter(|vc| !vc.cluster.is_hard_line_break()).count();
    let snapped = snap_to_line_cluster(&line, at);
    if cluster_count + 1 != stops.len() {
        let x = primary_x_on_line(&line, rtl, snapped);
        let adj = if right {
            line.visual_clusters().find(|vc| !vc.cluster.is_hard_line_break() && vc.x0 >= x - 0.25)
        } else {
            line.visual_clusters().filter(|vc| !vc.cluster.is_hard_line_break() && vc.x1 <= x + 0.25).last()
        };
        return adj.is_some_and(|vc| vc.cluster.is_space_or_nbsp() && vc.cluster.is_rtl() != right);
    }
    let Some(pos) = stops.iter().position(|&(b, _)| b == snapped) else { return false };
    let adj = if right {
        nth_visual_cluster(&line, pos)
    } else {
        pos.checked_sub(1).and_then(|i| nth_visual_cluster(&line, i))
    };
    adj.is_some_and(|vc| vc.cluster.is_space_or_nbsp() && vc.cluster.is_rtl() != right)
}

/// Whether `at` sits at or after a non-bare `PILL_BOX` trailing edge on `line`, with only
/// whitespace between that pill's end and `at`.
fn is_after_pill_on_line(layout: &BrokenParagraph, line: &LineView<'_>, at: usize) -> bool {
    let Some(trail_idx) = line
        .items()
        .filter_map(|it| match it {
            PositionedItem::InlineBox(b)
                if b.id & PILL_BOX != 0 && b.id & PILL_BARE == 0 && b.id & 1 == 1 =>
            {
                layout.inline_boxes().find(|ib| ib.id == b.id).map(|ib| ib.index)
            }
            _ => None,
        })
        .max()
    else {
        return false;
    };
    if at < trail_idx {
        return false;
    }
    !line.runs().any(|run| {
        let r = run.text_range();
        r.start < at
            && trail_idx < r.end
            && run.clusters().any(|c| {
                let cr = c.text_range();
                cr.start >= trail_idx && cr.end <= at && c.advance() > 0.0 && !c.is_space_or_nbsp()
            })
    })
}

/// Clamps a post-pill caret (for example after the trailing space inserted following a wrapped
/// pill) back inside a bounded line box so `caret_rect_in_clip` (`rect[0] < clip[2]`) and
/// `finish_endpoint_rects` keep it visible even after integer pixel rounding. Leaves plain text
/// without pills (and lines whose non-hanging content itself overflows, or unbounded lines)
/// untouched so trailing-space caret positions in plain text stay distinct.
pub(super) fn clamp_post_pill_caret_x(
    layout: &BrokenParagraph,
    line: &LineView<'_>,
    at: usize,
    x: f32,
    caret_w: f32,
    m: &LineMetrics,
) -> f32 {
    if layout.max_width.is_none()
        || !m.inline_max_coord.is_finite()
        || m.inline_max_coord >= f32::MAX * 0.5
        || !is_after_pill_on_line(layout, line, at)
    {
        return x;
    }
    let wrap_anywhere = layout.shaped.span_overflow_wrap(0);
    if line_is_rtl(layout, line) {
        if (wrap_anywhere || m.min_coord + m.hanging_advance >= m.inline_min_coord - 0.5)
            && x < m.inline_min_coord
        {
            return m.inline_min_coord;
        }
    } else if wrap_anywhere || m.min_coord + m.advance - m.hanging_advance <= m.inline_max_coord + 0.5 {
        // Reserve at least 1 px (or `caret_w` when wider) so `caret_pixel_rect`'s `.round()` at
        // scale 1.0 stays strictly `< clip[2]`, satisfying `caret_rect_in_clip`.
        let max_x = (m.inline_max_coord - caret_w.max(1.0)).max(m.inline_min_coord);
        if x > max_x {
            return max_x;
        }
    }
    x
}
