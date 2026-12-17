//! Spatial indexes over the frame's `PaintedDeco` scratch buffer for link underline and
//! background updates.

use super::*;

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
#[doc(hidden)] pub struct UnderlineIndex {
    buckets: HashMap<(i64, i64), Vec<usize>>,
}

impl UnderlineIndex {
    #[doc(hidden)] pub fn build(out: &[PaintedDeco]) -> Self {
        let mut buckets: HashMap<(i64, i64), Vec<usize>> = HashMap::default();
        for (idx, d) in out.iter().enumerate() {
            #[cfg(any(test, feature = "test-helpers"))]
            count_link_ul_out_visit();
            if d.is_line()
                && let (Some(cy), Some(cx)) = (deco_cell(d.rect[1]), deco_cell(d.rect[0]))
            {
                buckets.entry((cy, cx)).or_default().push(idx);
            }
        }
        Self { buckets }
    }

    #[doc(hidden)] pub fn insert(&mut self, idx: usize, d: &PaintedDeco) {
        if let (Some(cy), Some(cx)) = (deco_cell(d.rect[1]), deco_cell(d.rect[0])) {
            self.buckets.entry((cy, cx)).or_default().push(idx);
        }
    }

    #[doc(hidden)] pub fn find(&self, out: &[PaintedDeco], x0: f32, y: f32, w: f32) -> Option<usize> {
        let ((cy0, cy1), (cx0, cx1)) = (near_cells(y)?, near_cells(x0)?);
        let mut best: Option<usize> = None;
        for cy in [Some(cy0), cy1].into_iter().flatten() {
            for cx in [Some(cx0), cx1].into_iter().flatten() {
                let Some(bucket) = self.buckets.get(&(cy, cx)) else { continue };
                for &idx in bucket {
                    if best.is_some_and(|b| idx >= b) { break; }
                    #[cfg(any(test, feature = "test-helpers"))]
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
    bytes: (u32, u32, u32),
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
    out.push(PaintedDeco { deco: Deco { rect, color: p.bg.unwrap_or(Color::TRANSPARENT), radius: 4.0 * s }, ring, ring_sides: None, corners: None, pattern: None, byte: bytes.0, start_byte: bytes.1, end_byte: bytes.2, line_index, kind: crate::text::PaintedDecoKind::SpanBackground });
    Some(idx)
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn apply_bg_single(out: &mut Vec<PaintedDeco>, rect: [f32; 4], p: LinkPaint, ring: Option<(Color, f32)>, has_rings: bool, s: f32, bytes: (u32, u32, u32), line_index: u32) {
    let (rx0, y0, rw, y1) = (rect[0], rect[1], rect[2], rect[1] + rect[3]);
    let rx1 = rx0 + rw;
    let mut contained = Vec::new();
    let (mut has_ring, mut hits_left, mut hits_right) = (false, false, false);
    for (idx, d) in out.iter().enumerate() {
        #[cfg(any(test, feature = "test-helpers"))]
        count_link_bg_out_visit();
        if d.is_span_bg()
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
    apply_bg_matches(out, &contained, rect, p, ring, split, s, bytes, line_index);
}

#[doc(hidden)] pub struct BgIndex {
    band_h: f32,
    bands: std::collections::BTreeMap<i64, std::collections::BTreeSet<(u32, usize)>>,
    overflow: Vec<usize>,
    candidates: Vec<usize>,
}

impl BgIndex {
    #[doc(hidden)] pub fn build(out: &[PaintedDeco], band_h: f32) -> Self {
        let mut this = Self {
            band_h: band_h.max(16.0),
            bands: std::collections::BTreeMap::new(),
            overflow: Vec::new(),
            candidates: Vec::new(),
        };
        for (idx, d) in out.iter().enumerate() {
            #[cfg(any(test, feature = "test-helpers"))]
            count_link_bg_out_visit();
            if d.is_span_bg() {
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
    #[doc(hidden)] pub fn apply(&mut self, out: &mut Vec<PaintedDeco>, rect: [f32; 4], p: LinkPaint, ring: Option<(Color, f32)>, has_rings: bool, s: f32, bytes: (u32, u32, u32), line_index: u32) {
        let (rx0, y0, rw, y1) = (rect[0], rect[1], rect[2], rect[1] + rect[3]);
        let rx1 = rx0 + rw;
        let bands_range = (rx0.is_finite() && rw.is_finite())
            .then(|| self.band(y0.min(y1)).zip(self.band(y0.max(y1))))
            .flatten();
        self.candidates.clear();
        let (mut has_ring, mut hits_left, mut hits_right) = (false, false, false);
        let candidates = &mut self.candidates;
        let mut visit = |idx: usize| {
            #[cfg(any(test, feature = "test-helpers"))]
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
            rune_core::sort::sort_usize(&mut self.candidates);
            self.candidates.dedup();
        }
        let split = has_rings && has_ring && hits_left && hits_right;
        if let Some(idx) = apply_bg_matches(out, &self.candidates, rect, p, ring, split, s, bytes, line_index) {
            self.insert(idx, &out[idx]);
        }
    }
}
