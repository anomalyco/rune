//! Link hover, press and focus decorations: indexed background, ring, line-metric and
//! underline updates over the frame's `PaintedDeco` scratch buffer.
use super::*;
use crate::text::LinkPaint;

/// Line boxes of bytes `start..end` in layout device px, with each box's line index.
pub(super) fn boxes(layout: &Layout<Ink>, len: usize, start: u32, end: u32) -> Vec<(parley::BoundingBox, usize)> {
    let (a, b) = ((start as usize).min(len), (end as usize).min(len));
    crate::text::range_boxes(layout, a, b, false)
}

/// The link paints to draw this frame, by byte range, with the resting span's `bg_pad`.
pub(in crate::runtime) struct LinkFx(pub(super) Vec<(u32, u32, LinkPaint, f32, bool)>);

impl LinkFx {
    pub(in crate::runtime) fn is_empty(&self) -> bool { self.0.is_empty() }

    pub(in crate::runtime) fn glyph_color(&self, byte: u32) -> Option<Color> {
        self.0.iter().find(|(a, b, p, _, _)| byte >= *a && byte < *b && p.color.is_some()).and_then(|(_, _, p, _, _)| p.color)
    }

    pub(in crate::runtime) fn has_underline(&self, byte: u32) -> bool {
        self.0.iter().any(|(a, b, p, _, _)| byte >= *a && byte < *b && p.underline.is_some_and(|c| c.a > 0.0))
    }

    pub(in crate::runtime) fn decos_piece(&self, piece: &crate::text::Piece<'_>, len: usize, s: f32, origin: [f32; 2], out: &mut Vec<PaintedDeco>) {
        if self.is_empty() { return; }
        let lines = piece.line_range();
        if piece.is_whole() { return self.decos_in_lines(piece.layout, lines, len, s, origin, out); }
        let clipped: Vec<_> = self.0.iter().filter_map(|&(a, b, p, pad, rings)| {
            let (sa, sb) = piece.clip((a as usize).min(len), (b as usize).min(len))?;
            Some((sa as u32, sb as u32, p, pad, rings))
        }).collect();
        if !clipped.is_empty() { LinkFx(clipped).decos_in_lines(piece.layout, lines, piece.shaped(piece.end), s, origin, out); }
    }

    /// Backgrounds and underlines (device px, layout top-left at `origin`).
    #[allow(dead_code)]
    pub(in crate::runtime) fn decos(&self, layout: &Layout<Ink>, len: usize, s: f32, origin: [f32; 2], out: &mut Vec<PaintedDeco>) {
        self.decos_in_lines(layout, 0..layout.len(), len, s, origin, out);
    }

    fn decos_in_lines(&self, layout: &Layout<Ink>, lines: std::ops::Range<usize>, len: usize, s: f32, origin: [f32; 2], out: &mut Vec<PaintedDeco>) {
        if lines.is_empty() {
            return;
        }
        let mut total_bg = 0usize;
        let mut total_ul = 0usize;
        let link_boxes: Vec<_> = self.0.iter().filter_map(|&(a, b, p, bg_pad, has_rings)| {
            let has_bg = p.bg.is_some() || p.ring.is_some();
            if !has_bg && p.underline.is_none() {
                return None;
            }
            let bs: Vec<_> = boxes(layout, len, a, b).into_iter().filter(|&(_, li)| lines.contains(&li)).collect();
            if has_bg { total_bg += bs.len(); }
            if p.underline.is_some() { total_ul += bs.len(); }
            Some((a, b, p, bg_pad, has_rings, bs))
        }).collect();
        if total_bg == 0 && total_ul == 0 {
            return;
        }
        let mut line_ends: HashMap<usize, f32> = HashMap::default();
        let mut shifted_baselines: HashMap<usize, Vec<(f32, f32, f32)>> = HashMap::default();
        let mut line_metrics = (total_bg > 1).then(LineMetricsCache::default);
        let mut bg_index: Option<BgIndex> = None;
        let mut ul_index = (total_ul > 1).then(|| UnderlineIndex::build(out));

        for (a, b, p, bg_pad, has_rings, bs) in link_boxes {
            for (bb, line) in bs {
                let (bx0, bx1) = (bb.x0 as f32, bb.x1 as f32);
                let (x0, w) = (origin[0] + bx0, (bb.x1 - bb.x0) as f32);
                let l = layout.get(line);
                let byte = l.as_ref().map_or(b, |l| (l.text_range().end as u32).min(b)).saturating_sub(1);
                if p.bg.is_some() || p.ring.is_some() {
                    let (mut y0, mut y1) = ((origin[1] + bb.y0 as f32).round(), (origin[1] + bb.y1 as f32).round());
                    if let Some(l) = &l {
                        let span_y = match line_metrics.as_mut() {
                            Some(cache) => cache.metrics(l, line, a, b, (bx0, bx1)),
                            None => scan_line_metrics(l, a, b, (bx0, bx1)),
                        };
                        if let Some((ry0, ry1)) = span_y {
                            y0 = (origin[1] + ry0 - 1.0 * s).round();
                            y1 = (origin[1] + ry1 + 1.0 * s).round();
                        }
                    }
                    let ring = p.ring.map(|(c, rw)| (c, rw * s));
                    if bg_pad < 0.0 {
                        // Pill link: recolor its existing pill chip rect in place so its leading
                        // image/icon room and capsule radius stay intact.
                        if let Some(d) = out.iter_mut().find(|d| {
                            d.rect[0] <= x0 + 1.5
                                && d.rect[0] + d.rect[2] >= x0 + w - 1.5
                                && d.rect[1] < y1
                                && y0 < d.rect[1] + d.rect[3]
                                && d.rect[3] > 2.0 * s
                        }) {
                            if let Some(c) = p.bg { d.color = c; }
                            if ring.is_some() { d.ring = ring; }
                        }
                    } else {
                        let pad = bg_pad * s;
                        let rect = [x0 - pad, y0, w + 2.0 * pad, y1 - y0];
                        if total_bg > 1 {
                            let idx = bg_index.get_or_insert_with(|| BgIndex::build(out, (y1 - y0).max(24.0 * s)));
                            idx.apply(out, rect, p, ring, has_rings, s, byte, line as u32);
                        } else {
                            apply_bg_single(out, rect, p, ring, has_rings, s, byte, line as u32);
                        }
                    }
                }
                if let (Some(c), Some(l)) = (p.underline, &l) {
                    let line_base = l.metrics().baseline;
                    let shifted = shifted_baselines.entry(line).or_insert_with(|| collect_shifted_baselines(l, line_base));
                    let run_base = dominant_baseline(shifted, line_base, bx0, bx1);
                    let y = (origin[1] + run_base + 2.0 * s).round();
                    let end = *line_ends.entry(line).or_insert_with(|| {
                        #[cfg(test)]
                        count_link_line_end_visits(l);
                        crate::text::line_end(l)
                    });
                    let (x0, x1) = crate::text::underline_edges_with_end(end, origin[0], bb.x0 as f32, bb.x1 as f32);
                    let w = x1 - x0;
                    let found = match ul_index.as_ref() {
                        Some(index) => index.find(out, x0, y, w),
                        None => out.iter().position(|d| {
                            #[cfg(test)]
                            count_link_ul_out_visit();
                            d.radius == 0.0
                                && (d.rect[0] - x0).abs() < 1.5
                                && (d.rect[2] - w).abs() < 1.5
                                && (d.rect[1] - y).abs() < 1.5
                        }),
                    };
                    if let Some(idx) = found {
                        out[idx].color = c;
                    } else {
                        let idx = out.len();
                        out.push(PaintedDeco { deco: Deco { rect: [x0, y, w, s.max(1.0)], color: c, radius: 0.0 }, ring: None, corners: None, pattern: None, byte, line_index: line as u32 });
                        if let Some(index) = ul_index.as_mut() {
                            index.insert(idx, &out[idx]);
                        }
                    }
                }
            }
        }
    }
}

#[inline]
fn f32_order_key(v: f32) -> u32 {
    let bits = (if v == 0.0 { 0.0f32 } else { v }).to_bits();
    if bits & 0x8000_0000 != 0 { !bits } else { bits ^ 0x8000_0000 }
}

/// 4 px spatial cell index for exact `< 1.5` px neighbour lookups.
#[inline]
fn deco_cell(v: f32) -> Option<i64> {
    (v.is_finite() && v.abs() < 1e15).then(|| ((v as f64) * 0.25).floor() as i64)
}

/// The 1 or 2 cell indices (4 px wide) that can hold a coordinate within 1.5 px of `v`.
#[inline]
fn near_cells(v: f32) -> Option<(i64, Option<i64>)> {
    let c = deco_cell(v)?;
    let lo = (((v as f64) - 1.5) * 0.25).floor() as i64;
    let hi = (((v as f64) + 1.5) * 0.25).floor() as i64;
    Some((c, if lo < c { Some(lo) } else if hi > c { Some(hi) } else { None }))
}

fn collect_shifted_baselines(line: &parley::Line<'_, Ink>, line_base: f32) -> Vec<(f32, f32, f32)> {
    let mut out = Vec::new();
    for item in line.items() {
        let parley::PositionedLayoutItem::GlyphRun(gr) = item else { continue };
        if crate::text::is_hidden_size(gr.run().font_size()) { continue; }
        let base = gr.baseline();
        if base != line_base && gr.advance() > 0.0 {
            out.push((gr.offset(), gr.offset() + gr.advance(), base));
        }
    }
    out
}

fn dominant_baseline(shifted: &[(f32, f32, f32)], line_base: f32, bx0: f32, bx1: f32) -> f32 {
    if shifted.is_empty() || bx1 <= bx0 {
        return line_base;
    }
    let mut total_shifted = 0.0f32;
    let mut best: Option<(f32, f32)> = None;
    for &(rx0, rx1, base) in shifted {
        let ov = rx1.min(bx1) - rx0.max(bx0);
        if ov > 0.0 {
            total_shifted += ov;
            if best.is_none_or(|(prev, _)| ov > prev) {
                best = Some((ov, base));
            }
        }
    }
    let unshifted = (bx1 - bx0 - total_shifted).max(0.0);
    match best {
        Some((ov, base)) if ov > unshifted => base,
        _ => line_base,
    }
}

fn scan_line_metrics(line: &parley::Line<'_, Ink>, a: u32, b: u32, bx: (f32, f32)) -> Option<(f32, f32)> {
    let line_base = line.metrics().baseline;
    let mut has_shift = false;
    let (mut y0, mut y1) = (f32::INFINITY, f32::NEG_INFINITY);
    let (mut xy0, mut xy1) = (f32::INFINITY, f32::NEG_INFINITY);
    for item in line.items() {
        let parley::PositionedLayoutItem::GlyphRun(gr) = item else { continue };
        #[cfg(test)]
        count_link_bg_run_visit();
        let run = gr.run();
        if crate::text::is_hidden_size(run.font_size()) { continue; }
        let base = gr.baseline();
        if base != line_base { has_shift = true; }
        let r = run.text_range();
        if r.start < b as usize && (a as usize) < r.end {
            let fm = run.font_metrics();
            let (ry0, ry1) = (base - fm.ascent, base + fm.descent.abs());
            y0 = y0.min(ry0);
            y1 = y1.max(ry1);
            if bx.1 <= bx.0 || gr.advance() <= 0.0 || (gr.offset() + gr.advance() > bx.0 + 1e-3 && gr.offset() < bx.1 - 1e-3) {
                xy0 = xy0.min(ry0);
                xy1 = xy1.max(ry1);
            }
        }
    }
    if has_shift && xy0 <= xy1 {
        Some((xy0, xy1))
    } else {
        (y0 <= y1).then_some((y0, y1))
    }
}

struct LineRun {
    start: usize,
    end: usize,
    max_end: usize,
    x0: f32,
    x1: f32,
    y0: f32,
    y1: f32,
}

#[derive(Default)]
struct LineMetricsCache {
    lines: HashMap<usize, (Vec<LineRun>, bool)>,
    ranges: HashMap<(usize, u32, u32), Option<(f32, f32)>>,
}

impl LineMetricsCache {
    fn metrics(&mut self, l: &parley::Line<'_, Ink>, line: usize, a: u32, b: u32, bx: (f32, f32)) -> Option<(f32, f32)> {
        let (runs, has_shift) = self.lines.entry(line).or_insert_with(|| {
            let line_base = l.metrics().baseline;
            let mut shifted = false;
            let mut v: Vec<LineRun> = l.items().filter_map(|item| {
                let parley::PositionedLayoutItem::GlyphRun(gr) = item else { return None };
                #[cfg(test)]
                count_link_bg_run_visit();
                let run = gr.run();
                if crate::text::is_hidden_size(run.font_size()) { return None; }
                let base = gr.baseline();
                if base != line_base { shifted = true; }
                let r = run.text_range();
                let fm = run.font_metrics();
                Some(LineRun {
                    start: r.start,
                    end: r.end,
                    max_end: r.end,
                    x0: gr.offset(),
                    x1: gr.offset() + gr.advance(),
                    y0: base - fm.ascent,
                    y1: base + fm.descent.abs(),
                })
            }).collect();
            v.sort_unstable_by_key(|r| r.start);
            let mut max_end = 0;
            for r in &mut v {
                max_end = max_end.max(r.end);
                r.max_end = max_end;
            }
            (v, shifted)
        });
        if !*has_shift && let Some(&m) = self.ranges.get(&(line, a, b)) {
            return m;
        }
        let (a_us, b_us) = (a as usize, b as usize);
        let start = runs.partition_point(|r| r.max_end <= a_us);
        let (mut y0, mut y1) = (f32::INFINITY, f32::NEG_INFINITY);
        let (mut xy0, mut xy1) = (f32::INFINITY, f32::NEG_INFINITY);
        for r in &runs[start..] {
            if r.start >= b_us { break; }
            #[cfg(test)]
            count_link_bg_run_visit();
            if r.end > a_us {
                y0 = y0.min(r.y0);
                y1 = y1.max(r.y1);
                if *has_shift && (bx.1 <= bx.0 || r.x1 <= r.x0 || (r.x1 > bx.0 + 1e-3 && r.x0 < bx.1 - 1e-3)) {
                    xy0 = xy0.min(r.y0);
                    xy1 = xy1.max(r.y1);
                }
            }
        }
        let out = if *has_shift && xy0 <= xy1 {
            Some((xy0, xy1))
        } else {
            (y0 <= y1).then_some((y0, y1))
        };
        if !*has_shift {
            self.ranges.insert((line, a, b), out);
        }
        out
    }
}

struct UnderlineIndex {
    buckets: HashMap<(i64, i64), Vec<usize>>,
}

impl UnderlineIndex {
    fn build(out: &[PaintedDeco]) -> Self {
        let mut buckets: HashMap<(i64, i64), Vec<usize>> = HashMap::default();
        for (idx, d) in out.iter().enumerate() {
            #[cfg(test)]
            count_link_ul_out_visit();
            if d.radius == 0.0
                && let (Some(cy), Some(cx)) = (deco_cell(d.rect[1]), deco_cell(d.rect[0]))
            {
                buckets.entry((cy, cx)).or_default().push(idx);
            }
        }
        Self { buckets }
    }

    fn insert(&mut self, idx: usize, d: &PaintedDeco) {
        if let (Some(cy), Some(cx)) = (deco_cell(d.rect[1]), deco_cell(d.rect[0])) {
            self.buckets.entry((cy, cx)).or_default().push(idx);
        }
    }

    fn find(&self, out: &[PaintedDeco], x0: f32, y: f32, w: f32) -> Option<usize> {
        let ((cy0, cy1), (cx0, cx1)) = (near_cells(y)?, near_cells(x0)?);
        let mut best: Option<usize> = None;
        for cy in [Some(cy0), cy1].into_iter().flatten() {
            for cx in [Some(cx0), cx1].into_iter().flatten() {
                let Some(bucket) = self.buckets.get(&(cy, cx)) else { continue };
                for &idx in bucket {
                    if best.is_some_and(|b| idx >= b) { break; }
                    #[cfg(test)]
                    count_link_ul_out_visit();
                    let d = &out[idx];
                    if (d.rect[0] - x0).abs() < 1.5
                        && (d.rect[2] - w).abs() < 1.5
                        && (d.rect[1] - y).abs() < 1.5
                    {
                        best = Some(idx);
                        break;
                    }
                }
            }
        }
        best
    }
}

/// Applies link background/ring paint to matching decorations, or pushes a new one and returns its index.
#[allow(clippy::too_many_arguments)]
fn apply_bg_matches(
    out: &mut Vec<PaintedDeco>,
    candidates: &[usize],
    rect: [f32; 4],
    p: LinkPaint,
    ring: Option<(Color, f32)>,
    split: bool,
    s: f32,
    byte: u32,
    line_index: u32,
) -> Option<usize> {
    let mut matched = false;
    for &idx in candidates {
        let d = &mut out[idx];
        if split || ((d.rect[0] - rect[0]).abs() < 1.5 && (d.rect[2] - rect[2]).abs() < 1.5) {
            matched = true;
            if let Some(c) = p.bg { d.color = c; }
            if ring.is_some() { d.ring = ring; }
        }
    }
    if matched {
        return None;
    }
    let idx = out.len();
    out.push(PaintedDeco { deco: Deco { rect, color: p.bg.unwrap_or(Color::TRANSPARENT), radius: 4.0 * s }, ring, corners: None, pattern: None, byte, line_index });
    Some(idx)
}

#[allow(clippy::too_many_arguments)]
fn apply_bg_single(out: &mut Vec<PaintedDeco>, rect: [f32; 4], p: LinkPaint, ring: Option<(Color, f32)>, has_rings: bool, s: f32, byte: u32, line_index: u32) {
    let (rx0, y0, rw, y1) = (rect[0], rect[1], rect[2], rect[1] + rect[3]);
    let rx1 = rx0 + rw;
    let mut contained = Vec::new();
    let (mut has_ring, mut hits_left, mut hits_right) = (false, false, false);
    for (idx, d) in out.iter().enumerate() {
        #[cfg(test)]
        count_link_bg_out_visit();
        if d.radius > 0.0
            && d.rect[0] >= rx0 - 1.5
            && d.rect[0] + d.rect[2] <= rx1 + 1.5
            && d.rect[1] < y1
            && y0 < d.rect[1] + d.rect[3]
        {
            if has_rings {
                has_ring |= d.ring.is_some();
                hits_left |= (d.rect[0] - rx0).abs() < 1.5;
                hits_right |= (d.rect[0] + d.rect[2] - rx0 - rw).abs() < 1.5;
            }
            contained.push(idx);
        }
    }
    // A ring can split an otherwise uniform link background. Recolor those
    // pieces in place, but don't mistake an isolated inline-code background
    // for the whole link's hover background.
    let split = has_rings && has_ring && hits_left && hits_right;
    apply_bg_matches(out, &contained, rect, p, ring, split, s, byte, line_index);
}

struct BgIndex {
    band_h: f32,
    bands: std::collections::BTreeMap<i64, std::collections::BTreeSet<(u32, usize)>>,
    overflow: Vec<usize>,
    candidates: Vec<usize>,
}

impl BgIndex {
    fn build(out: &[PaintedDeco], band_h: f32) -> Self {
        let mut this = Self {
            band_h: band_h.max(16.0),
            bands: std::collections::BTreeMap::new(),
            overflow: Vec::new(),
            candidates: Vec::new(),
        };
        for (idx, d) in out.iter().enumerate() {
            #[cfg(test)]
            count_link_bg_out_visit();
            if d.radius > 0.0 {
                this.insert(idx, d);
            }
        }
        this
    }

    #[inline]
    fn band(&self, y: f32) -> Option<i64> {
        (y.is_finite() && y.abs() < 1e15).then(|| ((y as f64) / (self.band_h as f64)).floor() as i64)
    }

    fn insert(&mut self, idx: usize, d: &PaintedDeco) {
        if !(d.rect[0].is_finite() && d.rect[1].is_finite() && d.rect[2].is_finite() && d.rect[3].is_finite()) {
            return;
        }
        if d.rect[2] < 0.0 {
            self.overflow.push(idx);
            return;
        }
        let (y_lo, y_hi) = (d.rect[1].min(d.rect[1] + d.rect[3]), d.rect[1].max(d.rect[1] + d.rect[3]));
        let (Some(b_lo), Some(b_hi)) = (self.band(y_lo), self.band(y_hi)) else {
            self.overflow.push(idx);
            return;
        };
        if b_hi - b_lo > 8 {
            self.overflow.push(idx);
            return;
        }
        let key = (f32_order_key(d.rect[0]), idx);
        for b in b_lo..=b_hi {
            self.bands.entry(b).or_default().insert(key);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply(&mut self, out: &mut Vec<PaintedDeco>, rect: [f32; 4], p: LinkPaint, ring: Option<(Color, f32)>, has_rings: bool, s: f32, byte: u32, line_index: u32) {
        let (rx0, y0, rw, y1) = (rect[0], rect[1], rect[2], rect[1] + rect[3]);
        let rx1 = rx0 + rw;
        let bands_range = (rx0.is_finite() && rw.is_finite())
            .then(|| self.band(y0.min(y1)).zip(self.band(y0.max(y1))))
            .flatten();
        self.candidates.clear();
        let (mut has_ring, mut hits_left, mut hits_right) = (false, false, false);
        let candidates = &mut self.candidates;
        let mut visit = |idx: usize| {
            #[cfg(test)]
            count_link_bg_out_visit();
            let d = &out[idx];
            if d.rect[0] >= rx0 - 1.5
                && d.rect[0] + d.rect[2] <= rx1 + 1.5
                && d.rect[1] < y1
                && y0 < d.rect[1] + d.rect[3]
            {
                if has_rings {
                    has_ring |= d.ring.is_some();
                    hits_left |= (d.rect[0] - rx0).abs() < 1.5;
                    hits_right |= (d.rect[0] + d.rect[2] - rx0 - rw).abs() < 1.5;
                }
                candidates.push(idx);
            }
        };
        if let Some((b_lo, b_hi)) = bands_range {
            let x_lo = f32_order_key(rx0 - 2.0);
            let x_hi = f32_order_key(if has_rings { rx1 + 2.0 } else { rx0 + 2.0 });
            if x_lo <= x_hi {
                for (_, set) in self.bands.range(b_lo..=b_hi) {
                    for &(_, idx) in set.range((x_lo, 0)..=(x_hi, usize::MAX)) {
                        visit(idx);
                    }
                }
            }
            for &idx in &self.overflow {
                visit(idx);
            }
        }
        if self.candidates.len() > 1 {
            self.candidates.sort_unstable();
            self.candidates.dedup();
        }
        let split = has_rings && has_ring && hits_left && hits_right;
        if let Some(idx) = apply_bg_matches(out, &self.candidates, rect, p, ring, split, s, byte, line_index) {
            self.insert(idx, &out[idx]);
        }
    }
}

impl RuntimeCore {
    /// Like [`Self::span_boxes_indexed`], substituting the drawn pill chip rect(s) (including
    /// leading image/icon and horizontal padding, excluding outer margin) for any span whose
    /// `(start, end)` matches a non-bare [`PillChip`](crate::text::PillChip) on `n`.
    pub(super) fn link_boxes_with_pills(
        &self,
        n: &Node,
        rect: [f32; 4],
        z: f32,
        spans: impl IntoIterator<Item = (usize, u32, u32)>,
    ) -> Vec<(usize, [f32; 4])> {
        let Some(spec) = n.text_spec() else { return Vec::new() };
        if spec.positioned().is_some() {
            return self.span_boxes_indexed(n, rect, z, spans);
        }
        let Some(laid) = n.text_layout() else { return Vec::new() };
        let flow = laid.view();
        let s = self.env.scale;
        let [ox, oy] = super::links::origin(self.tree.tables.node_inset(n), spec, flow, rect, s, z);
        let px = s / z.max(1e-4);
        let mut out = Vec::new();
        let mut regular = Vec::new();
        let mut pill_spans = Vec::new();
        for (k, start, end) in spans {
            if let Some(orig_pi) = spec.cold.pills.iter().position(|p| p.bare.is_none() && p.start == start && p.end == end) {
                pill_spans.push((k, orig_pi));
            } else {
                regular.push((k, start, end));
            }
        }
        let had_regular = !regular.is_empty();
        if had_regular {
            out.extend(self.span_boxes_indexed(n, rect, z, regular));
        }
        if !pill_spans.is_empty() {
            let mut found = Vec::new();
            for piece in flow.pieces() {
                let pills_here = piece.pills(&spec.cold.pills);
                let drawn_pills = n.elided.map(|e| e.pills(&pills_here));
                let pills = drawn_pills.as_deref().unwrap_or(&pills_here);
                if pills.iter().all(|p| p.bare.is_some()) {
                    continue;
                }
                found.clear();
                crate::text::pill_chip_boxes(piece.layout, piece.line_range(), pills, spec.style.size, s, [piece.x, piece.y], &mut found);
                for &(local_pi, r) in &found {
                    let orig_pi = if let Some(e) = n.elided {
                        let Some((idx, _)) = spec.cold.pills.iter().enumerate()
                            .filter(|(_, p)| e.pill_range(p.start as usize, p.end as usize).is_some())
                            .nth(local_pi)
                        else { continue };
                        idx
                    } else if piece.is_whole() {
                        local_pi
                    } else {
                        let Some((idx, _)) = spec.cold.pills.iter().enumerate()
                            .filter(|(_, p)| piece.start <= p.start as usize && p.end as usize <= piece.end && p.start < p.end)
                            .nth(local_pi)
                        else { continue };
                        idx
                    };
                    for &(k, want_pi) in &pill_spans {
                        if want_pi == orig_pi {
                            out.push((k, [ox + r[0] / px, oy + r[1] / px, ox + r[2] / px, oy + r[3] / px]));
                        }
                    }
                }
            }
        }
        if had_regular && !pill_spans.is_empty() {
            out.sort_by_key(|&(k, _)| k);
        }
        out
    }

    /// Each inline icon of node `i` that has a name or a tooltip (`InlineIcon::label`,
    /// `InlineIcon::help`): its pill's index and the icon's own square in window points
    /// (x0, y0, x1, y1), for border box `rect`.
    pub(crate) fn inline_icon_boxes(&self, i: usize, rect: [f32; 4]) -> Vec<(usize, [f32; 4])> {
        let n = &self.tree.nodes[i];
        let (Some(spec), Some(laid)) = (n.text_spec(), n.text_layout()) else { return Vec::new() };
        let said = |p: &crate::text::PillChip| p.bare.as_deref().is_some_and(|b| b.replace.is_none() && (b.label.is_some() || b.help.is_some()));
        if !spec.cold.pills.iter().any(said) { return Vec::new(); }
        let flow = laid.view();
        let s = self.env.scale;
        let z = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0);
        let [ox, oy] = super::links::origin(self.tree.tables.node_inset(n), spec, flow, rect, s, z);
        let px = s / z.max(1e-4);
        let (mut out, mut found) = (Vec::new(), Vec::new());
        for piece in flow.pieces() {
            let pills_here = piece.pills(&spec.cold.pills);
            let drawn_pills = n.elided.map(|e| e.pills(&pills_here));
            let pills = drawn_pills.as_deref().unwrap_or(&pills_here);
            found.clear();
            crate::text::bare_icons_in_lines(piece.layout, piece.line_range(), pills, s, [piece.x, piece.y], &mut found);
            for &(k, at, size) in &found {
                if !said(&pills[k]) { continue; }
                // Elided and per-paragraph layouts index their own pill slice; map back to spec.
                let k = if let Some(e) = n.elided {
                    let Some((orig, _)) = spec.cold.pills.iter().enumerate()
                        .filter(|(_, p)| e.pill_range(p.start as usize, p.end as usize).is_some())
                        .nth(k)
                    else { continue };
                    orig
                } else if piece.is_whole() {
                    k
                } else {
                    let start = piece.content(pills[k].start as usize) as u32;
                    let Some(k) = spec.cold.pills.iter().position(|p| p.start == start && said(p)) else { continue };
                    k
                };
                out.push((k, [ox + at[0] / px, oy + at[1] / px, ox + (at[0] + size[0]) / px, oy + (at[1] + size[1]) / px]));
            }
        }
        out
    }

    /// Index of the replaced pill (`El::pill_inline_image`) in text field `i` whose inline image
    /// box contains window point `(x, y)` (shifted left by `scroll_x` window points), if any.
    pub(super) fn replaced_pill_at(&self, i: usize, x: f32, y: f32, scroll_x: f32) -> Option<usize> {
        let n = &self.tree.nodes[i];
        let spec = n.text_spec()?;
        let is_replaced = |p: &crate::text::PillChip| p.bare.as_deref().is_some_and(|b| b.replace.is_some());
        if !spec.cold.pills.iter().any(is_replaced) { return None; }
        let laid = n.text_layout()?;
        let (rect, ux, uy) = self.unturned_box_and_point(i, x, y);
        if !ux.is_finite() || !uy.is_finite() { return None; }
        let flow = laid.view();
        let s = self.env.scale;
        let z = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0);
        let [ox, oy] = super::links::origin(self.tree.tables.node_inset(n), spec, flow, rect, s, z);
        let px = s / z.max(1e-4);
        if !(px > 0.0 && px.is_finite() && ox.is_finite() && oy.is_finite()) { return None; }
        let py = (uy - oy) * px;
        let margin = (spec.style.line_px() * s * 4.0).max(128.0);
        let mut found = Vec::new();
        for piece in flow.pieces_in(py - margin, py + margin) {
            let pills_here = piece.pills(&spec.cold.pills);
            let drawn_pills = n.elided.map(|e| e.pills(&pills_here));
            let pills = drawn_pills.as_deref().unwrap_or(&pills_here);
            found.clear();
            crate::text::bare_icons_in_lines(piece.layout, piece.line_range(), pills, s, [piece.x, piece.y], &mut found);
            for &(k, at, size) in &found {
                if !is_replaced(&pills[k]) { continue; }
                let r = [ox + at[0] / px - scroll_x, oy + at[1] / px, ox + (at[0] + size[0]) / px - scroll_x, oy + (at[1] + size[1]) / px];
                if contains(r, ux, uy) {
                    if let Some(e) = n.elided {
                        return spec.cold.pills.iter().enumerate()
                            .filter(|(_, p)| e.pill_range(p.start as usize, p.end as usize).is_some())
                            .nth(k)
                            .map(|(orig, _)| orig);
                    }
                    if piece.is_whole() { return Some(k); }
                    let start = piece.content(pills[k].start as usize) as u32;
                    return spec.cold.pills.iter().position(|p| p.start == start && is_replaced(p));
                }
            }
        }
        None
    }
}

#[cfg(test)]
thread_local! {
    static LINK_LINE_END_ITEM_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static LINK_BG_RUN_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static LINK_BG_OUT_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static LINK_UL_OUT_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn count_link_line_end_visits(line: &parley::Line<'_, Ink>) {
    let runs = line.items().filter(|it| matches!(it, parley::PositionedLayoutItem::GlyphRun(_))).count();
    LINK_LINE_END_ITEM_VISITS.with(|c| c.set(c.get() + runs));
}

#[cfg(test)]
pub(super) fn take_link_line_end_visits() -> usize {
    LINK_LINE_END_ITEM_VISITS.with(|c| c.replace(0))
}

#[cfg(test)]
fn count_link_bg_run_visit() {
    LINK_BG_RUN_VISITS.with(|c| c.set(c.get() + 1));
}

#[cfg(test)]
fn count_link_bg_out_visit() {
    LINK_BG_OUT_VISITS.with(|c| c.set(c.get() + 1));
}

#[cfg(test)]
fn count_link_ul_out_visit() {
    LINK_UL_OUT_VISITS.with(|c| c.set(c.get() + 1));
}

#[cfg(test)]
pub(super) fn take_link_deco_visits() -> (usize, usize, usize) {
    (
        LINK_BG_RUN_VISITS.with(|c| c.replace(0)),
        LINK_BG_OUT_VISITS.with(|c| c.replace(0)),
        LINK_UL_OUT_VISITS.with(|c| c.replace(0)),
    )
}
