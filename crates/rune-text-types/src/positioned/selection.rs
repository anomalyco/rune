//! Hit testing, caret movement, and selection boxes in source coordinates.

use std::cmp::Ordering as Cmp;

use super::{PositionedText, is_visual, same_visual_row};

#[inline] fn horiz_dist(x0: f32, x1: f32, x: f32) -> f32 { (x0 - x).max(x - x1).max(0.0) }
#[inline] fn vert_dist(y0: f32, y1: f32, y: f32) -> f32 { (y0 - y).max(y - y1).max(0.0) }
#[inline] fn rect_contains(r: [f32; 4], x: f32, y: f32) -> bool { x >= r[0] && x <= r[0] + r[2] && y >= r[1] && y <= r[1] + r[3] }
#[inline] fn rect_dist_sq(r: [f32; 4], x: f32, y: f32) -> f32 {
    let (dx, dy) = (horiz_dist(r[0], r[0] + r[2], x), vert_dist(r[1], r[1] + r[3], y));
    dx * dx + dy * dy
}
#[inline] fn cmp2(a: (f32, f32), b: (f32, f32)) -> Cmp { a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)) }

/// Per-line highlight box buffer: zero heap allocation for the common 1-box-per-line case.
#[derive(Default)]
struct LineBoxes {
    first: Option<[f32; 4]>,
    extra: Vec<[f32; 4]>,
}

impl LineBoxes {
    #[inline] fn is_empty(&self) -> bool { self.first.is_none() }
    #[inline] fn clear(&mut self) { self.first = None; self.extra.clear(); }
    #[inline] fn push(&mut self, r: [f32; 4]) {
        if self.first.is_none() { self.first = Some(r); } else { self.extra.push(r); }
    }
    #[inline] fn for_each_mut(&mut self, mut f: impl FnMut(&mut [f32; 4])) {
        if let Some(r) = &mut self.first { f(r); }
        for r in &mut self.extra { f(r); }
    }
    #[inline] fn drain(&mut self, f: &mut (dyn FnMut([f32; 4]) + '_)) {
        if let Some(r) = self.first.take() && r[2] > 0.0 && r[3] > 0.0 { f(r); }
        for r in self.extra.drain(..) {
            if r[2] > 0.0 && r[3] > 0.0 { f(r); }
        }
    }
}

#[inline]
fn span_box(x0: f32, y0: f32, x1: f32, y1: f32) -> [f32; 4] {
    [
        x0,
        y0,
        (x1 as f64 - x0 as f64).clamp(0.0, f32::MAX as f64) as f32,
        (y1 as f64 - y0 as f64).clamp(0.0, f32::MAX as f64) as f32,
    ]
}

/// Clamps vertical overlap between boxes on consecutive positioned lines that share horizontal
/// extent, splitting at the overlap midpoint while leaving disjoint columns untouched.
fn clamp_line_boxes(prev: &mut LineBoxes, curr: &mut LineBoxes) {
    prev.for_each_mut(|p| {
        if p[2] <= 0.0 || p[3] <= 0.0 { return; }
        curr.for_each_mut(|c| {
            if p[3] <= 0.0 || c[2] <= 0.0 || c[3] <= 0.0 { return; }
            let (p_x0, p_y0, p_x1, p_y1) =
                (p[0] as f64, p[1] as f64, p[0] as f64 + p[2] as f64, p[1] as f64 + p[3] as f64);
            let (c_x0, c_y0, c_x1, c_y1) =
                (c[0] as f64, c[1] as f64, c[0] as f64 + c[2] as f64, c[1] as f64 + c[3] as f64);
            if !(p_x0 < c_x1 && p_x1 > c_x0) { return; }
            if p_y0 < c_y0 && p_y1 > c_y0 {
                let split = 0.5 * (p_y1.min(c_y1) + c_y0);
                p[3] = (split - p_y0).clamp(0.0, f32::MAX as f64) as f32;
                c[1] = split.clamp(f32::MIN as f64, f32::MAX as f64) as f32;
                c[3] = (c_y1 - split).clamp(0.0, f32::MAX as f64) as f32;
            } else if c_y0 < p_y0 && c_y1 > p_y0 {
                let split = 0.5 * (c_y1.min(p_y1) + p_y0);
                c[3] = (split - c_y0).clamp(0.0, f32::MAX as f64) as f32;
                p[1] = split.clamp(f32::MIN as f64, f32::MAX as f64) as f32;
                p[3] = (p_y1 - split).clamp(0.0, f32::MAX as f64) as f32;
            }
        });
    });
}

#[derive(Clone, Copy)]
struct RowSpan { rs: usize, re: usize, x0: f32, y0: f32, x1: f32, y1: f32 }

#[inline(never)]
fn for_each_visual_row(rects: &[[f32; 4]], first: usize, last: usize, f: &mut dyn FnMut(RowSpan)) {
    let mut i = first;
    while i <= last {
        if !is_visual(rects[i]) { i += 1; continue; }
        let ar = rects[i];
        let (rs, mut re) = (i, i);
        let (mut x0, mut y0, mut x1, mut y1) = (ar[0], ar[1], ar[0] + ar[2], ar[1] + ar[3]);
        let mut j = i + 1;
        while j <= last {
            let r = rects[j];
            if is_visual(r) {
                if !same_visual_row(ar, r) { break; }
                re = j;
                x0 = x0.min(r[0]); y0 = y0.min(r[1]);
                x1 = x1.max(r[0] + r[2]); y1 = y1.max(r[1] + r[3]);
            }
            j += 1;
        }
        f(RowSpan { rs, re, x0, y0, x1, y1 });
        i = j;
    }
}

impl PositionedText {
    /// Hit-tests source point `(x, y)` to `(caret_byte, cluster_byte)`.
    ///
    /// Checks exact character containment first, then line-box containment, then y-band matching
    /// (preferring a vertically nearby column-aligned line horizontally disjoint from the y-band
    /// line in a two-column paragraph gap, while staying on the short line when clicking right of
    /// a short line in the same column), and finally branch-and-bound nearest visual line.
    #[doc(hidden)]
    pub fn hit(&self, x: f32, y: f32) -> (usize, Option<usize>) {
        let y_order = &self.inner.y_order;
        if y_order.is_empty() || !x.is_finite() || !y.is_finite() { return (0, None); }
        let (lines, rects, char_bytes) = (&self.inner.lines, &self.inner.rects, &self.inner.char_bytes);

        // Stab y in O(log L + k) using sorted y0 and monotonic running prefix max_y1.
        let hi = y_order.partition_point(|e| e.y0 <= y);
        let lo = y_order[..hi].partition_point(|e| e.max_y1 < y);

        // 1. Exact character rect containment.
        let mut exact_char: Option<(f32, f32, usize, usize)> = None;
        for e in &y_order[lo..hi] {
            if e.y1 < y { continue; }
            let li = e.line_idx as usize;
            let l = &lines[li];
            if x < l.x0 || x > l.x1 { continue; }
            for ci in l.first_visual as usize..=l.last_visual as usize {
                let r = rects[ci];
                if !is_visual(r) || !rect_contains(r, x, y) { continue; }
                let cand = ((y - (r[1] + r[3] * 0.5)).abs(), (x - (r[0] + r[2] * 0.5)).abs(), li, ci);
                if exact_char.is_none_or(|b| cmp2((cand.0, cand.1), (b.0, b.1)).then((li, ci).cmp(&(b.2, b.3))).is_lt()) {
                    exact_char = Some(cand);
                }
            }
        }
        if let Some((_, _, li, ci)) = exact_char {
            let r = rects[ci];
            let (start, end) = (char_bytes[ci] as usize, char_bytes[ci + 1] as usize);
            let leading = if self.char_is_rtl(li, ci) { x >= r[0] + r[2] * 0.5 } else { x <= r[0] + r[2] * 0.5 };
            return (if leading { start } else { end }, Some(start));
        }

        // 2. Exact line bounding-box containment, while tracking closest horizontal y-band line.
        let mut exact_line: Option<(f32, usize)> = None;
        let mut best_band: Option<(f32, f32, usize)> = None;
        for e in &y_order[lo..hi] {
            if e.y1 < y { continue; }
            let li = e.line_idx as usize;
            let l = &lines[li];
            if x >= l.x0 && x <= l.x1 {
                let d2 = self.min_char_dist_sq(li, x, y);
                if exact_line.is_none_or(|b| d2.total_cmp(&b.0).then(li.cmp(&b.1)).is_lt()) {
                    exact_line = Some((d2, li));
                }
            } else {
                let cand = (horiz_dist(l.x0, l.x1, x), (y - (l.y0 + l.y1) * 0.5).abs(), li);
                if best_band.is_none_or(|b| cmp2((cand.0, cand.1), (b.0, b.1)).then(li.cmp(&b.2)).is_lt()) {
                    best_band = Some(cand);
                }
            }
        }
        if let Some((_, li)) = exact_line { return self.hit_on_line(li, x, y); }

        // 3. Y-band match: distinguish a two-column paragraph gap from clicking right of a short
        // line in the same column.
        if let Some((band_dx, _, band_li)) = best_band {
            let band = &lines[band_li];
            let ref_h = (band.y1 - band.y0).clamp(10.0, 32.0);
            let search_y = (ref_h * 4.0).max(48.0);
            let s_hi = y_order.partition_point(|e| e.y0 <= y + search_y);
            let s_lo = y_order[..s_hi].partition_point(|e| e.max_y1 < y - search_y);

            let mut col_cand: Option<(f32, f32, usize)> = None;
            for e in &y_order[s_lo..s_hi] {
                if e.y1 < y - search_y { continue; }
                let ci = e.line_idx as usize;
                let c = &lines[ci];
                if x < c.x0 || x > c.x1 || (c.x0 < band.x1 && band.x0 < c.x1) { continue; }
                let dy = vert_dist(c.y0, c.y1, y);
                if dy > search_y || (dy > band_dx && dy > ref_h * 2.5) { continue; }
                let cand = (dy, (x - (c.x0 + c.x1) * 0.5).abs(), ci);
                if col_cand.is_none_or(|b| cmp2((cand.0, cand.1), (b.0, b.1)).then(ci.cmp(&b.2)).is_lt()) {
                    col_cand = Some(cand);
                }
            }
            if let Some((_, _, col_li)) = col_cand {
                let col = &lines[col_li];
                // Stay on a same-column y-band line if one already exists (e.g. far right of a
                // very short line in column 1 beside column 2).
                let mut same_col: Option<(f32, usize)> = None;
                for e in &y_order[lo..hi] {
                    if e.y1 < y { continue; }
                    let bi = e.line_idx as usize;
                    let b = &lines[bi];
                    if b.x0 < col.x1 && col.x0 < b.x1 {
                        let dx = horiz_dist(b.x0, b.x1, x);
                        if same_col.is_none_or(|p| dx.total_cmp(&p.0).then(bi.cmp(&p.1)).is_lt()) {
                            same_col = Some((dx, bi));
                        }
                    }
                }
                return self.hit_on_line(same_col.map_or(col_li, |(_, bi)| bi), x, y);
            }
            return self.hit_on_line(band_li, x, y);
        }

        // 4. Nearest visual line fallback via exact branch-and-bound on `y_order`.
        let mut best = (f32::INFINITY, f32::INFINITY, f32::INFINITY, y_order[0].line_idx as usize);
        let consider = |best: &mut (f32, f32, f32, usize), li: usize, dy: f32| {
            let l = &lines[li];
            let dx = horiz_dist(l.x0, l.x1, x);
            let d2 = dx * dx + dy * dy;
            let ord = d2.total_cmp(&best.0).then_with(|| cmp2((dy, dx), (best.1, best.2))).then(li.cmp(&best.3));
            if ord.is_lt() { *best = (d2, dy, dx, li); }
        };
        for e in &y_order[hi..] {
            let dy = (e.y0 - y).max(0.0);
            if dy * dy > best.0 { break; }
            consider(&mut best, e.line_idx as usize, dy);
        }
        for e in y_order[..hi].iter().rev() {
            let min_dy = (y - e.max_y1).max(0.0);
            if min_dy * min_dy > best.0 { break; }
            let dy = (y - e.y1).max(0.0);
            if dy * dy <= best.0 { consider(&mut best, e.line_idx as usize, dy); }
        }
        self.hit_on_line(best.3, x, y)
    }

    /// Merged highlight rectangles `[x, y, w, h]` in source coordinates covering byte range `a..b`.
    ///
    /// Contiguous same-line visual characters merge into crisp gap-free highlight rectangles per
    /// line (skipping empty rects), never bridging across line breaks or large column/tab gaps.
    #[doc(hidden)]
    pub fn range_boxes(&self, a: usize, b: usize) -> Vec<[f32; 4]> {
        let mut out = Vec::new();
        self.for_each_range_box_inner(a, b, &mut |r: [f32; 4]| out.push(r));
        out
    }

    /// Allocation-free (for single-box lines) visitor for [`Self::range_boxes`], used on hot
    /// paint and hit paths. Clamps vertical overlap between consecutive lines that horizontally
    /// overlap so stacked PDF/positioned lines never double-blend at their shared seam.
    #[doc(hidden)]
    #[inline]
    pub fn for_each_range_box(&self, a: usize, b: usize, mut f: impl FnMut([f32; 4])) {
        self.for_each_range_box_inner(a, b, &mut f);
    }

    #[inline(never)]
    fn for_each_range_box_inner(&self, a: usize, b: usize, f: &mut dyn FnMut([f32; 4])) {
        let len = self.inner.text.len();
        let a = self.inner.text.floor_char_boundary(a.min(len));
        let b = self.inner.text.ceil_char_boundary(b.min(len));
        if a >= b || self.inner.lines.is_empty() { return; }
        let (lines, rects, char_bytes) = (&self.inner.lines, &self.inner.rects, &self.inner.char_bytes);
        let first_line = lines.partition_point(|l| (l.byte_end as usize) <= a);

        let mut prev = LineBoxes::default();
        let mut curr = LineBoxes::default();

        for line in &lines[first_line..] {
            if (line.byte_start as usize) >= b { break; }
            let (ls, lve) = (line.byte_start as usize, line.vis_byte_end as usize);
            if line.visual_count == 0 || a >= lve || b <= ls { continue; }
            let c_start = if a <= ls { line.first_visual as usize } else { self.char_at_byte(a).clamp(line.first_visual as usize, line.last_visual as usize + 1) };
            let c_end = if b >= lve { line.last_visual as usize + 1 } else { self.char_at_byte(b).min(line.last_visual as usize + 1) };
            curr.clear();
            let mut cur: Option<[f32; 4]> = None;
            for ci in c_start..c_end {
                let (cs, ce) = (char_bytes[ci] as usize, char_bytes[ci + 1] as usize);
                let r = rects[ci];
                if ce <= a || cs >= b || !is_visual(r) { continue; }
                let (rx0, ry0, rx1, ry1) = (r[0], r[1], r[0] + r[2], r[1] + r[3]);
                match cur {
                    None => cur = Some([rx0, ry0, rx1, ry1]),
                    Some([cx0, cy0, cx1, cy1]) => {
                        let v_overlap = cy1.min(ry1) > cy0.max(ry0);
                        let h_gap = (rx0 as f64 - cx1 as f64).max(cx0 as f64 - rx1 as f64);
                        let max_h = (cy1 as f64 - cy0 as f64).max(ry1 as f64 - ry0 as f64);
                        if v_overlap && h_gap <= max_h * 2.0 {
                            cur = Some([cx0.min(rx0), cy0.min(ry0), cx1.max(rx1), cy1.max(ry1)]);
                        } else {
                            curr.push(span_box(cx0, cy0, cx1, cy1));
                            cur = Some([rx0, ry0, rx1, ry1]);
                        }
                    }
                }
            }
            if let Some([cx0, cy0, cx1, cy1]) = cur {
                curr.push(span_box(cx0, cy0, cx1, cy1));
            }
            if curr.is_empty() { continue; }
            if !prev.is_empty() {
                clamp_line_boxes(&mut prev, &mut curr);
                prev.drain(f);
            }
            std::mem::swap(&mut prev, &mut curr);
        }
        prev.drain(f);
    }

    /// Caret vertical bar `[x, y, 0.0, h]` in source coordinates at UTF-8 byte offset `byte`,
    /// or `None` when the page contains no visual rectangles.
    #[doc(hidden)]
    pub fn caret(&self, byte: usize) -> Option<[f32; 4]> {
        if self.inner.y_order.is_empty() || self.inner.lines.is_empty() { return None; }
        let byte = self.inner.text.floor_char_boundary(byte.min(self.inner.text.len()));
        let li = self.line_index_for_byte(byte);
        let line = &self.inner.lines[li];
        if line.visual_count == 0 { return self.blank_line_rect(li); }
        let (ci, first, last, rects) = (self.char_at_byte(byte), line.first_visual as usize, line.last_visual as usize, &self.inner.rects);
        let lead = |idx: usize| {
            let r = rects[idx];
            [if self.char_is_rtl(li, idx) { r[0] + r[2] } else { r[0] }, r[1], 0.0, r[3]]
        };
        let trail = |idx: usize| {
            let r = rects[idx];
            [if self.char_is_rtl(li, idx) { r[0] } else { r[0] + r[2] }, r[1], 0.0, r[3]]
        };
        if ci <= first { return Some(lead(first)); }
        if ci > last { return Some(trail(last)); }
        if is_visual(rects[ci]) { return Some(lead(ci)); }
        for k in (first..ci).rev() {
            if is_visual(rects[k]) { return Some(trail(k)); }
        }
        Some(lead(first))
    }

    /// First (`!end`) or last visual (`end`) byte offset on the `'\n'`-delimited line holding `byte`.
    #[doc(hidden)]
    pub fn line_edge(&self, byte: usize, end: bool) -> usize {
        if self.inner.lines.is_empty() { return 0; }
        let byte = self.inner.text.floor_char_boundary(byte.min(self.inner.text.len()));
        let line = &self.inner.lines[self.line_index_for_byte(byte)];
        if end { line.vis_byte_end as usize } else { line.byte_start as usize }
    }

    /// Moves one `'\n'`-delimited line down (`down`) or up (`!down`) in reading order, preserving
    /// `goal_x` (in source coordinates). Returns `None` past the first or last line.
    #[doc(hidden)]
    pub fn move_line_strict(&self, byte: usize, down: bool, goal_x: Option<f32>) -> Option<(usize, f32)> {
        let lines = &self.inner.lines;
        if lines.is_empty() { return None; }
        let byte = self.inner.text.floor_char_boundary(byte.min(self.inner.text.len()));
        let li = self.line_index_for_byte(byte);
        let target_li = if down { (li + 1 < lines.len()).then_some(li + 1)? } else { li.checked_sub(1)? };
        let x = goal_x.filter(|v| v.is_finite()).unwrap_or_else(|| self.caret(byte).map_or(0.0, |c| c[0]));
        let target = &lines[target_li];
        if target.visual_count == 0 { return Some((target.byte_start as usize, x)); }
        Some((self.hit_on_line(target_li, x, (target.y0 + target.y1) * 0.5).0, x))
    }

    /// Hit-tests source `x` on the first (`first`) or last (`!first`) line.
    #[doc(hidden)]
    pub fn edge_line_hit(&self, x: f32, first: bool) -> usize {
        let lines = &self.inner.lines;
        if lines.is_empty() { return 0; }
        let li = if first { 0 } else { lines.len() - 1 };
        let line = &lines[li];
        if line.visual_count == 0 || !x.is_finite() { return line.byte_start as usize; }
        let anchor = self.inner.rects[if first { line.first_visual } else { line.last_visual } as usize];
        let y = if is_visual(anchor) { anchor[1] + anchor[3] * 0.5 } else { (line.y0 + line.y1) * 0.5 };
        self.hit_on_line(li, x, y).0
    }

    fn char_at_byte(&self, byte: usize) -> usize {
        self.inner.char_bytes.partition_point(|&b| (b as usize) < byte)
    }

    fn line_index_for_byte(&self, byte: usize) -> usize {
        let lines = &self.inner.lines;
        lines.partition_point(|l| (l.byte_end as usize) <= byte).min(lines.len() - 1)
    }

    fn min_char_dist_sq(&self, line_idx: usize, x: f32, y: f32) -> f32 {
        let l = &self.inner.lines[line_idx];
        let mut best = f32::INFINITY;
        for &r in &self.inner.rects[l.first_visual as usize..=l.last_visual as usize] {
            if is_visual(r) { best = best.min(rect_dist_sq(r, x, y)); }
        }
        best
    }

    fn hit_on_line(&self, line_idx: usize, x: f32, y: f32) -> (usize, Option<usize>) {
        let l = &self.inner.lines[line_idx];
        if l.visual_count == 0 { return (l.byte_start as usize, None); }
        let (rects, char_bytes) = (&self.inner.rects, &self.inner.char_bytes);
        let (first, last) = (l.first_visual as usize, l.last_visual as usize);

        // 1. Anchor on the visual row closest vertically (then horizontally) to `(x, y)`.
        let mut seed: Option<(f32, f32, f32, usize)> = None;
        for ci in first..=last {
            let r = rects[ci];
            if !is_visual(r) { continue; }
            let cand = (vert_dist(r[1], r[1] + r[3], y), (y - (r[1] + r[3] * 0.5)).abs(), horiz_dist(r[0], r[0] + r[2], x), ci);
            if seed.is_none_or(|b| cmp2((cand.0, cand.1), (b.0, b.1)).then_with(|| cand.2.total_cmp(&b.2)).then(ci.cmp(&b.3)).is_lt()) {
                seed = Some(cand);
            }
        }
        let Some((_, _, _, seed_ci)) = seed else { return (l.byte_start as usize, None); };

        // 2. Locate the seed row; if `x` sits outside its span, switch to a nearby horizontally
        // disjoint column row whose span contains `x`, staying on any same-column y-band row at
        // `y` (exact two-column gap parity with `hit()`).
        let mut row = RowSpan {
            rs: seed_ci, re: seed_ci,
            x0: rects[seed_ci][0], y0: rects[seed_ci][1],
            x1: rects[seed_ci][0] + rects[seed_ci][2], y1: rects[seed_ci][1] + rects[seed_ci][3],
        };
        for_each_visual_row(rects, first, last, &mut |cand: RowSpan| if cand.rs <= seed_ci && seed_ci <= cand.re { row = cand; });
        if x < row.x0 || x > row.x1 {
            let band_dx = horiz_dist(row.x0, row.x1, x);
            let ref_h = (row.y1 - row.y0).clamp(10.0, 32.0);
            let search_y = (ref_h * 4.0).max(48.0);
            let mut col_cand: Option<(f32, f32, RowSpan)> = None;
            for_each_visual_row(rects, first, last, &mut |c: RowSpan| {
                if x < c.x0 || x > c.x1 || (c.x0 < row.x1 && row.x0 < c.x1) { return; }
                let dy = vert_dist(c.y0, c.y1, y);
                if dy > search_y || (dy > band_dx && dy > ref_h * 2.5) { return; }
                let cand = (dy, (x - (c.x0 + c.x1) * 0.5).abs(), c);
                if col_cand.is_none_or(|b| cmp2((cand.0, cand.1), (b.0, b.1)).then(c.rs.cmp(&b.2.rs)).is_lt()) {
                    col_cand = Some(cand);
                }
            });
            if let Some((_, _, col)) = col_cand {
                let mut same_col: Option<(f32, RowSpan)> = None;
                for_each_visual_row(rects, first, last, &mut |b: RowSpan| {
                    if y < b.y0 || y > b.y1 || !(b.x0 < col.x1 && col.x0 < b.x1) { return; }
                    let dx = horiz_dist(b.x0, b.x1, x);
                    if same_col.is_none_or(|p| dx.total_cmp(&p.0).then(b.rs.cmp(&p.1.rs)).is_lt()) {
                        same_col = Some((dx, b));
                    }
                });
                row = same_col.map_or(col, |(_, b)| b);
            }
        }
        let seed_r = rects[row.rs];

        // 3. Restrict outer-edge and inner scans strictly to visual rects on the selected row.
        if x <= row.x0 || x >= row.x1 {
            let left_side = x <= row.x0;
            let mut edge_ci = row.rs;
            let mut edge_x = if left_side { seed_r[0] } else { seed_r[0] + seed_r[2] };
            for ci in (row.rs + 1)..=row.re {
                let r = rects[ci];
                if !is_visual(r) || !same_visual_row(seed_r, r) { continue; }
                if left_side {
                    if r[0] < edge_x { edge_x = r[0]; edge_ci = ci; }
                } else {
                    let rx1 = r[0] + r[2];
                    if rx1 > edge_x { edge_x = rx1; edge_ci = ci; }
                }
            }
            let rtl = self.char_is_rtl(line_idx, edge_ci);
            let leading = if left_side { !rtl } else { rtl };
            let (start, end) = (char_bytes[edge_ci] as usize, char_bytes[edge_ci + 1] as usize);
            if leading {
                let byte = if edge_ci == first { l.byte_start as usize } else { start };
                return (byte, None);
            }
            let byte = if edge_ci == last { l.vis_byte_end as usize } else { end };
            return (byte, Some(start));
        }

        let mut best: Option<(f32, f32, f32, usize)> = None;
        for ci in row.rs..=row.re {
            let r = rects[ci];
            if !is_visual(r) || !same_visual_row(seed_r, r) { continue; }
            let cand = (horiz_dist(r[0], r[0] + r[2], x), vert_dist(r[1], r[1] + r[3], y), (x - (r[0] + r[2] * 0.5)).abs(), ci);
            if best.is_none_or(|b| cmp2((cand.0, cand.1), (b.0, b.1)).then_with(|| cand.2.total_cmp(&b.2)).then(ci.cmp(&b.3)).is_lt()) {
                best = Some(cand);
            }
        }
        let Some((_, _, _, ci)) = best else { return (l.byte_start as usize, None); };
        let r = rects[ci];
        let (start, end) = (char_bytes[ci] as usize, char_bytes[ci + 1] as usize);
        let leading = if self.char_is_rtl(line_idx, ci) { x >= r[0] + r[2] * 0.5 } else { x <= r[0] + r[2] * 0.5 };
        (if leading { start } else { end }, Some(start))
    }
}
