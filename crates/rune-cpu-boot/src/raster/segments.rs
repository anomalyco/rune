use super::Painter;
use super::super::bin::{EMPTY, Solid, TOP, clip_row_span, clip_span, intersect, opaque_box_for};
use super::super::shade::Clip;

#[derive(Clone, Copy)]
pub(super) struct Occluder {
    n: u32,
    /// The layer it draws into (`Bins::within`): it stands in only for what's under it there.
    within: u32,
    solid: Solid,
    clip: Clip,
    r: [u32; 4],
}

/// The parts of a row left to draw: at most `RANGES` runs of pixels `[a, b)`.
#[derive(Clone, Copy)]
pub(super) struct Ranges {
    runs: [(u32, u32); RANGES],
    len: usize,
}

const RANGES: usize = 8;
/// Minimum interior area (in pixel centres) for an opaque box to join a tile's partial-occlusion
/// list. Tiny boxes cost more to test against every earlier primitive than shading saves; full-tile
/// culling in `bin.rs` is unaffected.
const MIN_OCCLUDER_PX: u32 = 64;
/// Upper bound on partial occluders tracked per tile so dense stacks of opaque boxes stay `O(N)`
/// instead of degrading to `O(N²)` overlap scans.
const MAX_TILE_OCCLUDERS: usize = 32;

const _: () = assert!(super::super::bin::TILE_H <= 32);

/// Bitmask covering tile-relative rows `a..b` within a 32-row tile (`TILE_H == 32`).
#[inline]
fn row_bits(a: u32, b: u32) -> u32 {
    let len = b.saturating_sub(a);
    if len == 0 {
        return 0;
    }
    let mask = if len >= 32 { u32::MAX } else { (1u32 << len) - 1 };
    mask << a.min(31)
}

impl Ranges {
    #[inline]
    pub(super) fn is_empty(&self) -> bool { self.len == 0 }

    #[inline]
    fn single(a: u32, b: u32) -> Self {
        let mut runs = [(0, 0); RANGES];
        runs[0] = (a, b);
        Self { runs, len: 1 }
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (u32, u32)> + '_ { self.runs[..self.len].iter().copied() }

    /// Takes pixels `[a, b)` out. Past `RANGES` runs it leaves them in: drawing under the box
    /// too is only wasted work.
    fn cut(&mut self, a: u32, b: u32) {
        let mut next = Ranges { runs: [(0, 0); RANGES], len: 0 };
        for (x0, x1) in self.iter() {
            for piece in [(x0, x1.min(a)), (x0.max(b), x1)] {
                if piece.1 <= piece.0 { continue; }
                if next.len == RANGES { return; }
                next.runs[next.len] = piece;
                next.len += 1;
            }
        }
        *self = next;
    }
}

/// A run of rows ending before `y1` of one instance in one tile, and what holds on each of them: the
/// pixels its interior paints in one colour (`[a, b)`), where its clip is constant across `x`, and
/// the runs no later opaque box covers.
#[derive(Clone, Copy)]
pub(super) struct Segment {
    pub(super) y1: u32,
    pub(super) solid: (u32, u32),
    pub(super) whole: (f32, f32),
    pub(super) vis: Ranges,
    /// When `true`, `clip.alpha([px, py])` equals `clip.vertical_alpha(py)` across `whole` and
    /// `solid` (a vertical-only fade or fractional top/bottom clip edge); when `false`, it is `1.0`.
    pub(super) faded: bool,
}

impl Segment {
    /// Constant clip alpha across `self.whole` and `self.solid` on scanline `py`.
    #[inline]
    pub(super) fn row_alpha(&self, clip: &Clip, py: f32) -> f32 {
        if self.faded { clip.vertical_alpha(py) } else { 1.0 }
    }
}

/// Walks rows in `rows` paired with the [`Segment`] covering each row.
///
/// Advances monotonically through `segs` without out-of-bounds indexing: an empty or
/// short `segs` slice stops cleanly once no segment covers the remaining rows.
#[inline]
pub(super) fn row_segments(segs: &[Segment], rows: std::ops::Range<u32>) -> SegmentRows<'_> {
    SegmentRows { segs, y: rows.start, end: rows.end }
}

pub(super) struct SegmentRows<'a> {
    segs: &'a [Segment],
    y: u32,
    end: u32,
}

impl<'a> Iterator for SegmentRows<'a> {
    type Item = (u32, &'a Segment);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.y >= self.end {
            return None;
        }
        while let Some((first, rest)) = self.segs.split_first() {
            if self.y < first.y1 {
                let y = self.y;
                self.y += 1;
                return Some((y, first));
            }
            self.segs = rest;
        }
        None
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let max = if self.segs.is_empty() { 0 } else { self.end.saturating_sub(self.y) as usize };
        (0, Some(max))
    }

    #[inline]
    fn fold<B, F>(self, mut accum: B, mut f: F) -> B
    where
        F: FnMut(B, Self::Item) -> B,
    {
        let mut y = self.y;
        for seg in self.segs {
            let y1 = seg.y1.min(self.end);
            while y < y1 {
                accum = f(accum, (y, seg));
                y += 1;
            }
        }
        accum
    }
}

impl std::iter::FusedIterator for SegmentRows<'_> {}

/// The first row (by index) whose centre is at least `v`, and the first past those at most `v`.
fn row_from(v: f32) -> u32 { (v - 0.5).ceil().max(0.0) as u32 }
fn row_past(v: f32) -> u32 { ((v - 0.5).floor() + 1.0).max(0.0) as u32 }

/// Where a `Solid`'s span changes: its top and bottom `inset`, and its corner bands.
fn solid_breaks(s: &Solid, out: &mut Vec<u32>) {
    let [_, y0, _, y1] = s.edges;
    let (top, bottom) = s.bands();
    out.extend([row_from(y0 + s.inset), row_from(y0 + top), row_past(y1 - bottom), row_past(y1 - s.inset)]);
}

/// Where one spatial-free clip's whole or row-constant span changes.
fn clip_breaks_one(c: &Clip, out: &mut Vec<u32>) {
    let inset = c.inset();
    out.extend([row_from(c.rect[1] + inset[1]), row_past(c.rect[3] - inset[3])]);
    if let Some(radii) = c.radii {
        let (top, bottom) = Solid { edges: c.rect, radii, inset: 0.5 }.bands();
        out.extend([row_from(c.rect[1] + top), row_past(c.rect[3] - bottom)]);
        if inset[1] > 0.5 || inset[3] > 0.5 {
            out.extend([row_from(c.rect[1] + 0.5), row_past(c.rect[3] - 0.5)]);
        }
    }
}

/// Where a clip's whole or row-constant span changes, including its spatial mask chain.
fn clip_breaks(c: &Clip, out: &mut Vec<u32>) {
    clip_breaks_one(c, out);
    if let Some((len, _)) = c.spatial_len_opacity() {
        for k in 0..len {
            clip_breaks_one(&c.spatial_factor(k), out);
        }
    }
}

/// Single-segment fast path: the clip (local and all spatial factors) is rounded-free and either
/// completely whole or row-constant across `r[1]..r[3]`, with any solid's interior whole for
/// every row or outside them all.
fn fast_single_segment(r: [u32; 4], solid: Option<Solid>, clip: &Clip) -> Option<Segment> {
    if clip.has_any_radii() {
        return None;
    }
    let (pa, pb) = (r[1] as f32 + 0.5, (r[3] - 1) as f32 + 0.5);
    let whole_full = intersect(clip_span(clip, pa), clip_span(clip, pb));
    let (whole, faded) = if whole_full.0 <= whole_full.1 {
        (whole_full, false)
    } else {
        let row_span = intersect(clip_row_span(clip, pa).0, clip_row_span(clip, pb).0);
        (row_span, true)
    };
    if whole.0 > whole.1 {
        return None;
    }
    let fast_solid = match solid {
        None => Some((r[2], r[2])),
        Some(s) if s.radii == [0.0; 4] => {
            if pa - s.edges[1] >= s.inset && s.edges[3] - pb >= s.inset {
                Some(centres(intersect((s.edges[0] + s.inset, s.edges[2] - s.inset), whole), r[0], r[2]))
            } else if pb - s.edges[1] < s.inset || s.edges[3] - pa < s.inset {
                Some((r[2], r[2]))
            } else {
                None
            }
        }
        Some(_) => None,
    }?;
    Some(Segment {
        y1: r[3],
        solid: fast_solid,
        whole,
        vis: Ranges::single(r[0], r[2]),
        faded,
    })
}

#[cfg(test)]
pub(crate) fn single_segment_summary_for_test(
    r: [u32; 4],
    solid: Option<Solid>,
    clip: &Clip,
) -> Option<(u32, (u32, u32), (f32, f32), bool)> {
    fast_single_segment(r, solid, clip).map(|s| (s.y1, s.solid, s.whole, s.faded))
}

#[cfg(test)]
pub(crate) fn segment_count_for_test(r: [u32; 4], solid: Option<Solid>, clip: &Clip) -> usize {
    if fast_single_segment(r, solid, clip).is_some() {
        return 1;
    }
    let mut breaks = Vec::new();
    breaks.extend([r[1], r[3]]);
    if let Some(s) = &solid {
        solid_breaks(s, &mut breaks);
    }
    clip_breaks(clip, &mut breaks);
    breaks.retain(|&b| b >= r[1] && b <= r[3]);
    rune_core::sort::sort_u32(&mut breaks);
    breaks.dedup();
    breaks.windows(2).count()
}

/// Pixel indices `[ia, ib)` whose centres lie in `[a, b]`, within `x0..x1`.
pub(super) fn centres(span: (f32, f32), x0: u32, x1: u32) -> (u32, u32) {
    if span.0.is_nan() || span.1.is_nan() || span.0 > span.1 { return (x1, x1); }
    let a = (span.0 - 0.5).ceil().clamp(x0 as f32, x1 as f32) as u32;
    let b = ((span.1 - 0.5).floor() + 1.0).clamp(a as f32, x1 as f32) as u32;
    (a, b)
}

impl Painter<'_, '_> {
    /// The occluders among `list` (a tile's instances in one phase), in painter order. A box
    /// past a backdrop blur's record never stands in for what that blur reads: phases end at
    /// each record, and occluders come from this phase only.
    pub(super) fn occluders(&mut self, list: &[u32]) {
        self.occ.clear();
        self.occ_row_mask.clear();
        self.occ_cursor = 0;
        let tile = self.tile;
        for &n in list {
            let within = self.bins.within[n as usize];
            // Inside a PlusLighter layer every primitive adds to what came before it; an opaque
            // box never hides an earlier sibling.
            if (within == TOP && self.scene.sw_fx.root_additive)
                || (within != TOP && self.bins.layers[within as usize].additive)
                || self.scene.instance_blend_at(n).is_some()
            {
                continue;
            }
            let b = self.bins.bounds[n as usize];
            let r = [(b[0] as u32).max(tile[0]), (b[1] as u32).max(tile[1]), (b[2] as u32).min(tile[2]), (b[3] as u32).min(tile[3])];
            if r[2] <= r[0] || r[3] <= r[1] || (r[2] - r[0]) * (r[3] - r[1]) < MIN_OCCLUDER_PX { continue; }
            let i = &self.scene.instances[n as usize];
            let Some(solid) = opaque_box_for(i, self.scene.cpu_effects) else { continue };
            let (ca, cb) = centres((solid.edges[0] + solid.inset, solid.edges[2] - solid.inset), r[0], r[2]);
            let (ya, yb) = centres((solid.edges[1] + solid.inset, solid.edges[3] - solid.inset), r[1], r[3]);
            if cb <= ca || yb <= ya || (cb - ca) * (yb - ya) < MIN_OCCLUDER_PX { continue; }
            self.occ.push(Occluder { n, within, solid, clip: Clip::of_stops(i, self.scene.fade_stops), r: [ca, ya, cb, yb] });
        }
        if self.occ.len() > MAX_TILE_OCCLUDERS {
            let area = |o: &Occluder| (o.r[2] - o.r[0]) * (o.r[3] - o.r[1]);
            rune_core::sort::small_sort_unstable_by(self.occ, |a, b| {
                (area(b), b.n) < (area(a), a.n)
            });
            self.occ.truncate(MAX_TILE_OCCLUDERS);
            rune_core::sort::small_sort_unstable_by(self.occ, |a, b| a.n < b.n);
        }
        if !self.occ.is_empty() {
            self.occ_row_mask.resize(self.occ.len(), 0);
            let mut acc = 0u32;
            for k in (0..self.occ.len()).rev() {
                let o = &self.occ[k];
                acc |= row_bits(o.r[1] - tile[1], o.r[3] - tile[1]);
                self.occ_row_mask[k] = acc;
            }
        }
    }

    /// Splits rows `r[1]..r[3]` of `r` where anything this instance's drawing depends on changes
    /// (its interior's corner bands, its clip's, a later opaque box's), and for each run of rows
    /// takes what holds on its first and last row: those regions are convex, so it holds on every
    /// row between. A pixel outside these (smaller than exact) regions is shaded one by one,
    /// which gives it the same bytes.
    pub(super) fn segments(&mut self, r: [u32; 4], solid: Option<Solid>, clip: &Clip) -> Vec<Segment> {
        let mut out = std::mem::take(&mut self.segs);
        out.clear();
        if r[1] >= r[3] {
            return out;
        }
        // Occluders and tile draw calls are both in ascending painter order: advance the cursor
        // monotonically instead of binary-searching on every instance.
        while self.occ_cursor < self.occ.len() && self.occ[self.occ_cursor].n <= self.n {
            self.occ_cursor += 1;
        }
        let later = self.occ_cursor;
        let active = &mut self.active_occ;
        active.clear();
        if later < self.occ.len()
            && (self.occ_row_mask[later] & row_bits(r[1] - self.tile[1], r[3] - self.tile[1])) != 0
        {
            let within = self.bins.within[self.n as usize];
            for (idx, o) in self.occ[later..].iter().enumerate() {
                if o.within == within && o.r[1] < r[3] && o.r[3] > r[1] && o.r[0] < r[2] && o.r[2] > r[0] {
                    active.push(later + idx);
                }
            }
        }
        // Fast single-segment path when no later occluder overlaps: a non-rounded clip (local
        // and every spatial factor) is either completely whole or row-constant across
        // `r[1]..r[3]`, and a non-rounded solid's interior is whole for every row or outside
        // them all. Rounded clips still split at their corner bands through `clip_breaks`.
        if active.is_empty()
            && let Some(seg) = fast_single_segment(r, solid, clip)
        {
            out.push(seg);
            return out;
        }
        let mut breaks = std::mem::take(&mut self.breaks);
        breaks.clear();
        breaks.extend([r[1], r[3]]);
        if let Some(s) = &solid { solid_breaks(s, &mut breaks); }
        clip_breaks(clip, &mut breaks);
        for &k in &self.active_occ {
            let o = &self.occ[k];
            breaks.extend([o.r[1], o.r[3]]);
            solid_breaks(&o.solid, &mut breaks);
            clip_breaks(&o.clip, &mut breaks);
        }
        breaks.retain(|&b| b >= r[1] && b <= r[3]);
        rune_core::sort::sort_u32(&mut breaks);
        breaks.dedup();
        for w in breaks.windows(2) {
            let (ya, yb) = (w[0], w[1]);
            let (pa, pb) = (ya as f32 + 0.5, (yb - 1) as f32 + 0.5);
            let whole_full = intersect(clip_span(clip, pa), clip_span(clip, pb));
            let (whole, faded) = if whole_full.0 <= whole_full.1 {
                (whole_full, false)
            } else {
                let row_span = intersect(clip_row_span(clip, pa).0, clip_row_span(clip, pb).0);
                (row_span, row_span.0 <= row_span.1)
            };
            let inside = solid.map_or(EMPTY, |s| intersect(intersect(s.span(pa), s.span(pb)), whole));
            let mut vis = Ranges::single(r[0], r[2]);
            for &k in &self.active_occ {
                let o = &self.occ[k];
                if o.r[1] > ya || o.r[3] < yb { continue; }
                let covered = intersect(intersect(o.solid.span(pa), o.solid.span(pb)), intersect(clip_span(&o.clip, pa), clip_span(&o.clip, pb)));
                let (ca, cb) = centres(covered, o.r[0], o.r[2]);
                if cb > ca { vis.cut(ca, cb); }
                if vis.len == 0 { break; }
            }
            out.push(Segment { y1: yb, solid: centres(inside, r[0], r[2]), whole, vis, faded });
        }
        self.breaks = breaks;
        out
    }
}

#[cfg(test)]
#[path = "segments_tests.rs"]
mod tests;
