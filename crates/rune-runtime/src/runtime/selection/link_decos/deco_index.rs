//! Spatial indexes over the frame's `PaintedDeco` scratch buffer for link underline and
//! background updates.

use super::*;

const NO_UL_NODE: u32 = u32::MAX;
const BG_ADDED_FLUSH_LIMIT: usize = 64;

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

#[derive(Clone, Copy)]
enum CellBucket {
    One(usize),
    Two([usize; 2]),
    /// Singly linked list stored in [`UnderlineIndex::extra`] as `(idx, next)` nodes,
    /// preserving insertion order with `O(1)` tail append and [`NO_UL_NODE`] sentinel.
    List { head: u32, tail: u32 },
}

#[inline]
fn push_ul_node(extra: &mut Vec<(usize, u32)>, idx: usize) -> u32 {
    let pos = u32::try_from(extra.len())
        .ok()
        .filter(|&p| p < NO_UL_NODE)
        .expect("underline index arena overflow");
    extra.push((idx, NO_UL_NODE));
    pos
}

#[doc(hidden)] pub struct UnderlineIndex {
    buckets: HashMap<(i64, i64), CellBucket>,
    extra: Vec<(usize, u32)>,
}

impl UnderlineIndex {
    #[doc(hidden)] pub fn build(out: &[PaintedDeco]) -> Self {
        let mut this = Self { buckets: HashMap::default(), extra: Vec::new() };
        for (idx, d) in out.iter().enumerate() {
            #[cfg(any(test, feature = "test-helpers"))]
            count_link_ul_out_visit();
            if d.is_line()
                && let (Some(cy), Some(cx)) = (deco_cell(d.rect[1]), deco_cell(d.rect[0]))
            {
                this.push_cell(cy, cx, idx);
            }
        }
        this
    }

    #[doc(hidden)] pub fn insert(&mut self, idx: usize, d: &PaintedDeco) {
        if let (Some(cy), Some(cx)) = (deco_cell(d.rect[1]), deco_cell(d.rect[0])) {
            self.push_cell(cy, cx, idx);
        }
    }

    fn push_cell(&mut self, cy: i64, cx: i64, idx: usize) {
        match self.buckets.entry((cy, cx)) {
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert(CellBucket::One(idx));
            }
            std::collections::hash_map::Entry::Occupied(mut e) => match *e.get() {
                CellBucket::One(a) => *e.get_mut() = CellBucket::Two([a, idx]),
                CellBucket::Two([a, b]) => {
                    self.extra.reserve(3);
                    let head = push_ul_node(&mut self.extra, a);
                    let mid = push_ul_node(&mut self.extra, b);
                    let tail = push_ul_node(&mut self.extra, idx);
                    self.extra[head as usize].1 = mid;
                    self.extra[mid as usize].1 = tail;
                    *e.get_mut() = CellBucket::List { head, tail };
                }
                CellBucket::List { head, tail } => {
                    let next = push_ul_node(&mut self.extra, idx);
                    self.extra[tail as usize].1 = next;
                    *e.get_mut() = CellBucket::List { head, tail: next };
                }
            },
        }
    }

    #[doc(hidden)] pub fn find(&self, out: &[PaintedDeco], x0: f32, y: f32, w: f32) -> Option<usize> {
        let ((cy0, cy1), (cx0, cx1)) = (near_cells(y)?, near_cells(x0)?);
        let mut best: Option<usize> = None;
        let mut check = |idx: usize| -> bool {
            if best.is_some_and(|b| idx >= b) {
                return false;
            }
            #[cfg(any(test, feature = "test-helpers"))]
            count_link_ul_out_visit();
            let d = &out[idx];
            if (d.rect[0] - x0).abs() < 1.5
                && (d.rect[2] - w).abs() < 1.5
                && (d.rect[1] - y).abs() < 1.5
            {
                best = Some(idx);
                return false;
            }
            true
        };
        for cy in [Some(cy0), cy1].into_iter().flatten() {
            for cx in [Some(cx0), cx1].into_iter().flatten() {
                let Some(bucket) = self.buckets.get(&(cy, cx)) else { continue };
                match *bucket {
                    CellBucket::One(idx) => {
                        check(idx);
                    }
                    CellBucket::Two([a, b]) => {
                        if check(a) {
                            check(b);
                        }
                    }
                    CellBucket::List { mut head, .. } => {
                        while head != NO_UL_NODE {
                            let (idx, next) = self.extra[head as usize];
                            if !check(idx) {
                                break;
                            }
                            head = next;
                        }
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

enum BgPlacement {
    Overflow,
    Bands(i64, i64, u32),
}

fn sort_dedup_bg_entries(entries: &mut Vec<(i64, u32, usize)>) {
    if entries.len() > 1 {
        rune_core::sort::small_sort_unstable_by(entries, |a, b| a < b);
        entries.dedup();
    }
}

#[doc(hidden)] pub struct BgIndex {
    band_h: f32,
    entries: Vec<(i64, u32, usize)>,
    added: Vec<(i64, i64, u32, usize)>,
    overflow: Vec<usize>,
    candidates: Vec<usize>,
}

impl BgIndex {
    #[doc(hidden)] pub fn build(out: &[PaintedDeco], band_h: f32) -> Self {
        let mut this = Self {
            band_h: band_h.max(16.0),
            entries: Vec::new(),
            added: Vec::new(),
            overflow: Vec::new(),
            candidates: Vec::new(),
        };
        for (idx, d) in out.iter().enumerate() {
            #[cfg(any(test, feature = "test-helpers"))]
            count_link_bg_out_visit();
            if !d.is_span_bg() {
                continue;
            }
            match this.classify(d) {
                None => {}
                Some(BgPlacement::Overflow) => this.overflow.push(idx),
                Some(BgPlacement::Bands(b_lo, b_hi, x_key)) => {
                    for b in b_lo..=b_hi {
                        this.entries.push((b, x_key, idx));
                    }
                }
            }
        }
        sort_dedup_bg_entries(&mut this.entries);
        this
    }

    #[inline]
    fn band(&self, y: f32) -> Option<i64> {
        (y.is_finite() && y.abs() < 1e15).then(|| ((y as f64) / (self.band_h as f64)).floor() as i64)
    }

    #[inline]
    fn classify(&self, d: &PaintedDeco) -> Option<BgPlacement> {
        if !(d.rect[0].is_finite() && d.rect[1].is_finite() && d.rect[2].is_finite() && d.rect[3].is_finite()) {
            return None;
        }
        if d.rect[2] < 0.0 {
            return Some(BgPlacement::Overflow);
        }
        let (y_lo, y_hi) = (d.rect[1].min(d.rect[1] + d.rect[3]), d.rect[1].max(d.rect[1] + d.rect[3]));
        let (Some(b_lo), Some(b_hi)) = (self.band(y_lo), self.band(y_hi)) else {
            return Some(BgPlacement::Overflow);
        };
        if b_hi - b_lo > 8 {
            return Some(BgPlacement::Overflow);
        }
        Some(BgPlacement::Bands(b_lo, b_hi, f32_order_key(d.rect[0])))
    }

    fn insert(&mut self, idx: usize, d: &PaintedDeco) {
        match self.classify(d) {
            None => {}
            Some(BgPlacement::Overflow) => self.overflow.push(idx),
            Some(BgPlacement::Bands(b_lo, b_hi, x_key)) => {
                self.added.push((b_lo, b_hi, x_key, idx));
                if self.added.len() > BG_ADDED_FLUSH_LIMIT {
                    self.flush_added();
                }
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn flush_added(&mut self) {
        if self.added.is_empty() {
            return;
        }
        let mut pending = Vec::with_capacity(self.added.len());
        for (b_lo, b_hi, x_key, idx) in self.added.drain(..) {
            for b in b_lo..=b_hi {
                pending.push((b, x_key, idx));
            }
        }
        sort_dedup_bg_entries(&mut pending);
        let Some(&first) = pending.first() else { return };
        if self.entries.is_empty() {
            self.entries = pending;
            return;
        }
        if self.entries.last().is_some_and(|&last| last < first) {
            self.entries.extend(pending);
            return;
        }
        let old_len = self.entries.len();
        let add_len = pending.len();
        self.entries.resize(old_len + add_len, (0, 0, 0));
        let (mut i, mut j, mut w) = (old_len, add_len, old_len + add_len);
        while i > 0 && j > 0 {
            w -= 1;
            if self.entries[i - 1] >= pending[j - 1] {
                i -= 1;
                self.entries[w] = self.entries[i];
            } else {
                j -= 1;
                self.entries[w] = pending[j];
            }
        }
        if j > 0 {
            self.entries[..j].copy_from_slice(&pending[..j]);
        }
        self.entries.dedup();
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
                let entries = &self.entries;
                let mut i = entries.partition_point(|&(b, x, _)| (b, x) < (b_lo, x_lo));
                while i < entries.len() {
                    let b = entries[i].0;
                    if b > b_hi {
                        break;
                    }
                    if entries[i].1 < x_lo {
                        i += entries[i..].partition_point(|&(eb, x, _)| (eb, x) < (b, x_lo));
                    }
                    while i < entries.len() && entries[i].0 == b && entries[i].1 <= x_hi {
                        visit(entries[i].2);
                        i += 1;
                    }
                    if b == b_hi {
                        break;
                    }
                    if i < entries.len() && entries[i].0 == b {
                        i += entries[i..].partition_point(|&(eb, _, _)| eb == b);
                    }
                }
                for &(ab_lo, ab_hi, ax, idx) in &self.added {
                    if ab_lo <= b_hi && ab_hi >= b_lo && (x_lo..=x_hi).contains(&ax) {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn make_deco(rect: [f32; 4], color: Color, kind: crate::text::PaintedDecoKind) -> PaintedDeco {
        PaintedDeco {
            deco: Deco { rect, color, radius: 0.0 },
            ring: None,
            ring_sides: None,
            corners: None,
            pattern: None,
            byte: 0,
            start_byte: 0,
            end_byte: 0,
            line_index: 0,
            kind,
        }
    }

    #[test]
    fn underline_index_inline_spill_interleaved_and_order() {
        let line = crate::text::PaintedDecoKind::Line;
        let bg = crate::text::PaintedDecoKind::SpanBackground;
        let empty = UnderlineIndex::build(&[]);
        assert_eq!(empty.find(&[], 0.0, 0.0, 10.0), None);
        assert!(empty.extra.is_empty());

        // Interleave items in cells (0, 0) and (0, 10); span backgrounds are ignored by build.
        let mut out = vec![
            make_deco([1.0, 1.0, 10.0, 1.0], Color::WHITE, bg),
            make_deco([0.5, 0.5, 50.0, 1.0], Color::WHITE, line),
            make_deco([40.5, 0.5, 50.0, 1.0], Color::WHITE, line),
            make_deco([1.0, 1.0, 20.0, 1.0], Color::WHITE, line),
            make_deco([41.0, 1.0, 20.0, 1.0], Color::WHITE, line),
        ];
        let mut index = UnderlineIndex::build(&out);
        assert!(index.extra.is_empty());
        assert_eq!(index.find(&out, 1.0, 1.0, 20.0), Some(3));
        assert_eq!(index.find(&out, 41.0, 1.0, 20.0), Some(4));

        // Promote both cells into the shared arena in interleaved order and preserve insertion order.
        let extra_rects = [
            [1.0, 1.0, 30.0, 1.0],
            [41.0, 1.0, 30.0, 1.0],
            [1.0, 1.0, 30.0, 1.0],
            [41.0, 1.0, 40.0, 1.0],
            [1.0, 1.0, 40.0, 1.0],
        ];
        for r in extra_rects {
            let idx = out.len();
            out.push(make_deco(r, Color::WHITE, line));
            index.insert(idx, &out[idx]);
        }
        assert!(!index.extra.is_empty());
        assert_eq!(index.find(&out, 1.0, 1.0, 50.0), Some(1));
        assert_eq!(index.find(&out, 1.0, 1.0, 30.0), Some(5));
        assert_eq!(index.find(&out, 1.0, 1.0, 40.0), Some(9));
        assert_eq!(index.find(&out, 41.0, 1.0, 30.0), Some(6));
        assert_eq!(index.find(&out, 41.0, 1.0, 40.0), Some(8));
        assert_eq!(index.find(&out, 1.0, 1.0, 99.0), None);

        // Cross-cell tie-break returns the smallest index across neighbouring cells.
        let out_cross = [
            make_deco([3.8, 1.0, 12.0, 1.0], Color::WHITE, line),
            make_deco([4.2, 1.0, 12.0, 1.0], Color::WHITE, line),
        ];
        let cross = UnderlineIndex::build(&out_cross);
        assert_eq!(cross.find(&out_cross, 4.1, 1.0, 12.0), Some(0));
    }

    #[test]
    fn bg_index_empty_bands_boundaries_and_overflow() {
        let bg_kind = crate::text::PaintedDecoKind::SpanBackground;
        let hl_kind = crate::text::PaintedDecoKind::Highlight;
        let hover = LinkPaint::new().bg(Color::BLACK);
        let mark = Color { r: 0.5, g: 0.0, b: 0.0, a: 1.0 };

        let mut out = vec![
            make_deco([-0.0, 10.0, 20.0, 30.0], Color::WHITE, bg_kind),
            make_deco([10.0, 10.0, 20.0, 30.0], Color::WHITE, hl_kind),
            make_deco([100.0, -20.0, 15.0, 40.0], Color::WHITE, bg_kind),
            make_deco([200.0, 0.0, 10.0, 400.0], Color::WHITE, bg_kind),
            make_deco([300.0, 0.0, -5.0, 20.0], Color::WHITE, bg_kind),
            make_deco([f32::NAN, 0.0, 10.0, 10.0], Color::WHITE, bg_kind),
            make_deco([150.0, 100_000.0, 10.0, 10.0], Color::WHITE, bg_kind),
        ];
        let mut index = BgIndex::build(&out, 16.0);
        assert_eq!(index.overflow, [3, 4]);

        // Exact -0.0 / +0.0 and x_lo..=x_hi tolerance: 1.5 fails, 0.0 matches.
        index.apply(&mut out, [1.5, 25.0, 20.0, 10.0], hover, None, false, 1.0, (0, 0, 0), 0);
        assert_eq!(out[0].color, Color::WHITE);
        assert_eq!(out.len(), 8);
        index.apply(&mut out, [0.0, 28.0, 20.0, 5.0], hover, None, false, 1.0, (0, 0, 0), 0);
        assert_eq!(out[0].color, Color::BLACK);
        assert_eq!(out[1].color, Color::WHITE);

        // Multi-band match across negative-to-positive y and huge-span query skipping empty bands.
        index.apply(&mut out, [100.0, 5.0, 15.0, 10.0], LinkPaint::new().bg(mark), None, false, 1.0, (0, 0, 0), 0);
        assert_eq!(out[2].color, mark);
        index.apply(&mut out, [200.0, -1000.0, 10.0, 2000.0], hover, None, false, 1.0, (0, 0, 0), 0);
        assert_eq!(out[3].color, Color::BLACK);
        index.apply(&mut out, [150.0, -1000.0, 10.0, 102_000.0], LinkPaint::new().bg(mark), None, false, 1.0, (0, 0, 0), 0);
        assert_eq!(out[6].color, mark);

        // Empty index inserts on miss and hits the buffered entry on retry.
        let mut empty_out = Vec::new();
        let mut empty = BgIndex::build(&empty_out, 8.0);
        empty.apply(&mut empty_out, [12.0, 12.0, 30.0, 10.0], hover, None, false, 1.0, (0, 0, 0), 0);
        assert_eq!(empty_out.len(), 1);
        assert_eq!(empty.added.len(), 1);
        empty.apply(&mut empty_out, [12.0, 12.0, 30.0, 10.0], LinkPaint::new().bg(mark), None, false, 1.0, (0, 0, 0), 0);
        assert_eq!(empty_out.len(), 1);
        assert_eq!(empty_out[0].color, mark);
    }

    #[test]
    fn bg_index_added_flush_and_dedup() {
        let bg_kind = crate::text::PaintedDecoKind::SpanBackground;
        let hover = LinkPaint::new().bg(Color::BLACK);
        let mark = Color { r: 0.25, g: 0.5, b: 0.75, a: 1.0 };

        let mut out = vec![make_deco([500.0, 320.0, 10.0, 12.0], Color::WHITE, bg_kind)];
        let mut index = BgIndex::build(&out, 16.0);
        for k in 0..BG_ADDED_FLUSH_LIMIT {
            let x = (BG_ADDED_FLUSH_LIMIT - k) as f32 * 20.0;
            let y = ((k % 4) * 32) as f32;
            index.apply(&mut out, [x, y, 10.0, 20.0], hover, None, false, 1.0, (0, 0, 0), 0);
        }
        assert_eq!(index.added.len(), BG_ADDED_FLUSH_LIMIT);

        // 65th post-build insert triggers merge-flush into `entries` (including lower bands than seed).
        index.apply(&mut out, [0.0, 0.0, 10.0, 12.0], hover, None, false, 1.0, (0, 0, 0), 0);
        assert!(index.added.is_empty());
        assert!(index.entries.windows(2).all(|w| w[0] < w[1]));

        // Duplicate manual insert before and after flush collapses cleanly.
        let dup = out[0].deco.rect;
        for _ in 0..=BG_ADDED_FLUSH_LIMIT {
            index.insert(0, &out[0]);
        }
        assert!(index.added.is_empty());
        assert!(index.entries.windows(2).all(|w| w[0] < w[1]));

        let count_before = out.len();
        index.apply(&mut out, dup, LinkPaint::new().bg(mark), None, false, 1.0, (0, 0, 0), 0);
        assert_eq!(out.len(), count_before);
        assert_eq!(out[0].color, mark);
    }
}
