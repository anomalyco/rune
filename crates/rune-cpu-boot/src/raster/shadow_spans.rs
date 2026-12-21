//! Span-accelerated CPU rasterization for `Kind::Shadow` (with cutout-hole skipping and flat
//! exterior rows), blurred `Kind::Inset` (`params[2] >= INSET_SHARP_SIGMA`), and sharp
//! `Kind::Inset` (`params[2] < INSET_SHARP_SIGMA`, skipping hollow lit interiors and span-filling
//! collapsed boxes).
//!
//! Every skip and flat span is gated by an exact pixel-centre proof so output bytes match
//! per-pixel `shade::boxes` evaluation bit for bit.

use rune_paint::dither::{can_skip_dithered_alpha_8bit, dither_alpha};

use super::Painter;
use super::segments::{centres, row_segments};
use super::super::bin::{Solid, TILE_W, intersect};
use super::super::shade::{self, Clip};
use rune_paint::{Instance, Kind, corner_extent, shader_consts};

/// Conservative magnitude ceiling for sharp `Kind::Inset` fast paths so squaring and summing
/// distances in `shade::sd_rounded` / `sd_continuous` stays well below `sqrt(f32::MAX / 4)`
/// (`≈ 9.2e18`) and cannot overflow `f32`.
const INSET_SHARP_MAX_COORD: f32 = 1.0e15;

/// Whether `v` is an exact multiple of `1/16` small enough that subtractions against pixel centres
/// (`x + 0.5`) and the `p ± 0.5` bounds in `shade::box_cov`'s `r == 0.0` branch stay exact in
/// `f32`, avoiding 1-ULP rounding below `1.0` near `2^k - 0.5`.
#[inline]
fn dyadic_16(v: f32) -> bool {
    v.abs() <= 131_072.0 && (v * 16.0).fract() == 0.0
}

/// Conservative ULP margin so float rounding in `p - center` never admits a boundary pixel of an
/// AA ring into a skipped or fast-filled interior span.
#[inline]
pub(in super::super) fn ulp_pad(edges: [f32; 4]) -> f32 {
    let max_c = edges[0].abs().max(edges[1].abs()).max(edges[2].abs()).max(edges[3].abs());
    (max_c * 1e-5).max(1e-3)
}

/// Guards asymmetric continuous (`r < 0`) corner pairs across the vertical midline, where
/// `Solid::span` selects lower corners at exact `y == mid_y` while `sd_rounded` selects upper
/// corners. Taking the larger corner reach on each side keeps the `Solid` span strictly inside
/// the true interior on every row.
#[inline]
pub(in super::super) fn safe_solid_radii(radii: [f32; 4], edges: [f32; 4]) -> [f32; 4] {
    if radii.iter().any(|&r| r < 0.0) && (radii[0] != radii[3] || radii[1] != radii[2]) {
        let m = ((edges[2] - edges[0]) * 0.5).min((edges[3] - edges[1]) * 0.5);
        let reach = |r: f32| if r < 0.0 { corner_extent(-(-r).min(m)) } else { r.min(m) };
        let pick = |a: f32, b: f32| if reach(a) >= reach(b) { a } else { b };
        let l = pick(radii[0], radii[3]);
        let r = pick(radii[1], radii[2]);
        [l, r, r, l]
    } else {
        radii
    }
}

/// Pixel column range `[fa, fb)` within `x0..x1` where clip is whole and
/// `|((x + 0.5) - origin) - sub_offset| <= reach` holds for every pixel centre in `fa..fb`.
#[inline]
fn flat_bounds(
    reach: f32,
    origin: f32,
    sub_offset: f32,
    whole: (f32, f32),
    x0: u32,
    x1: u32,
) -> (u32, u32) {
    let shift = origin + sub_offset;
    if !reach.is_finite() || !shift.is_finite() || reach < 0.0 || x0 >= x1 {
        return (x1, x1);
    }
    let (mut fa, mut fb) = centres(intersect((shift - reach, shift + reach), whole), x0, x1);
    let ok = |x: u32| {
        let px = x as f32 + 0.5;
        (whole.0..=whole.1).contains(&px) && ((px - origin) - sub_offset).abs() <= reach
    };
    while fa < fb && !ok(fa) {
        fa += 1;
    }
    while fb > fa && !ok(fb - 1) {
        fb -= 1;
    }
    if fa < fb { (fa, fb) } else { (x1, x1) }
}

/// Visits maximal non-empty sub-ranges `[x0, x1)` of `va..vb` in strictly ascending order after
/// subtracting up to three half-open skip intervals `[sa, sb)` in `O(1)` without allocation.
/// Empty (`sb <= sa`), unsorted, overlapping, adjacent, and out-of-bounds intervals are handled.
#[inline]
fn for_each_unskipped_span(
    va: u32,
    vb: u32,
    mut skips: [(u32, u32); 3],
    mut f: impl FnMut(u32, u32),
) {
    if va >= vb {
        return;
    }
    if skips[0].0 > skips[1].0 {
        skips.swap(0, 1);
    }
    if skips[1].0 > skips[2].0 {
        skips.swap(1, 2);
    }
    if skips[0].0 > skips[1].0 {
        skips.swap(0, 1);
    }
    let mut cur = va;
    for (sa, sb) in skips {
        if sb <= sa {
            continue;
        }
        let lo = sa.clamp(cur, vb);
        if lo > cur {
            f(cur, lo);
        }
        cur = sb.clamp(cur, vb);
        if cur >= vb {
            return;
        }
    }
    if cur < vb {
        f(cur, vb);
    }
}

/// Whether a constant premultiplied colour leaves the current target unchanged (exact zero at any
/// depth, or at most half an 8-bit step at target depth 0, matching `Painter::put`).
#[inline]
fn can_skip_flat(depth: usize, dither: bool, c: [f32; 4]) -> bool {
    c == [0.0; 4]
        || (depth == 0
            && if dither {
                can_skip_dithered_alpha_8bit(c)
            } else {
                c[0].max(c[1]).max(c[2]).max(c[3]) * 255.0 <= 0.5
            })
}

/// Cutout hole geometry for `KIND_SHADOW` (`i.uv[2] > 0.0`): pixels strictly inside `interior`
/// have provable hole factor `0.0` (skipped), and pixels strictly outside `outer` have provable
/// hole factor `1.0` (allowing flat spans and skipping `sd_rounded`).
struct ShadowHole {
    interior: Solid,
    outer: [f32; 4],
}

impl ShadowHole {
    fn of(i: &Instance) -> Option<Self> {
        if !(i.uv[2] > 0.0 && i.uv[3] > 0.0) {
            return None;
        }
        let (hx0, hy0) = (i.rect[0] + i.uv[0], i.rect[1] + i.uv[1]);
        let (hx1, hy1) = (hx0 + i.uv[2], hy0 + i.uv[3]);
        let edges = [hx0, hy0, hx1, hy1];
        if !edges.iter().all(|v| v.is_finite()) || !i.radii[3].is_finite() {
            return None;
        }
        let pad = ulp_pad(edges);
        // Apple's continuous corner polynomial `g(u)` exceeds `1.0` near `u = ±1` by
        // `sum(CONTINUOUS_POLY) - 1.0`, so `sd_continuous < 0.5` extends outside the nominal
        // hole edges by up to `e * overshoot`. Pad all four exterior bounds by that margin so
        // AA rows and columns near the tangent join always run the exact hole shader.
        let continuous_margin = if i.radii[3] < 0.0 {
            let m = (i.uv[2] * 0.5).min(i.uv[3] * 0.5);
            let e = corner_extent(-(-i.radii[3]).min(m));
            let [c0, c1, c2, c3] = shader_consts::CONTINUOUS_POLY;
            let overshoot = (c0 + c1 + c2 + c3 - 1.0).max(0.0);
            e * overshoot + e * 1e-4
        } else {
            0.0
        };
        let outer_pad = 0.5 + pad + continuous_margin;
        if !outer_pad.is_finite() {
            return None;
        }
        Some(Self {
            interior: Solid { edges, radii: [i.radii[3]; 4], inset: 0.5 + pad },
            outer: [hx0 - outer_pad, hy0 - outer_pad, hx1 + outer_pad, hy1 + outer_pad],
        })
    }
}

impl Painter<'_, '_> {
    fn put_dithered_alpha_span(
        &mut self,
        x0: u32,
        x1: u32,
        y: u32,
        origin_x: f32,
        local_y: f32,
        raw: [f32; 4],
        row_alpha: f32,
    ) {
        if x1 <= x0 {
            return;
        }
        self.stats.span_px += u64::from(x1 - x0);
        for x in x0..x1 {
            let c = dither_alpha(raw, [x as f32 + 0.5 - origin_x, local_y]);
            if c != [0.0; 4] {
                self.put(x, y, if row_alpha == 1.0 { c } else { c.map(|v| v * row_alpha) });
            }
        }
    }

    /// A `KIND_SHADOW`, its y samples taken once a row and each column's sum once for every row
    /// that samples the same (all but the rows near its corners), so a pixel costs a blend.
    /// When a cutout hole (`uv[2] > 0`) is present, hole interiors strictly beyond the AA ring
    /// are skipped and flat spans still run on hole-exterior rows and segments.
    #[inline(never)]
    pub(super) fn shadow(&mut self, i: &Instance, r: [u32; 4], clip: &Clip) {
        let dither_shadow = self.dither_on() && i.params[2] > 0.5;
        let has_hole = i.uv[2] > 0.0;
        let hole = if has_hole { ShadowHole::of(i) } else { None };
        let mut key = None;
        let mut sums = [f32::NAN; TILE_W as usize];
        let cx = i.rect[0] + i.rect[2] * 0.5;
        let segs = self.segments(r, None, clip);
        for (y, seg) in row_segments(&segs, r[1]..r[3]) {
            if seg.vis.is_empty() {
                continue;
            }
            let py = y as f32 + 0.5;
            let row_alpha = seg.row_alpha(clip, py);
            if row_alpha <= 0.0 {
                continue;
            }
            let (whole, vis) = (seg.whole, &seg.vis);
            let row = shade::shadow_row(i, py);
            if row.is_zero_row() {
                continue;
            }
            if key != Some(row.key()) {
                key = Some(row.key());
                sums = [f32::NAN; TILE_W as usize];
            }
            // Cutout hole intervals on this row:
            // - `ha..hb`: strictly inside the hole beyond its AA ring (hole factor == 0, skip).
            // - outside `oa..ob`: strictly outside the hole's AA ring (hole factor == 1).
            let (ha, hb, oa, ob) = match &hole {
                Some(h) if py >= h.outer[1] && py <= h.outer[3] => {
                    let (ha, hb) = centres(h.interior.span(py), r[0], r[2]);
                    let (oa, ob) = centres((h.outer[0], h.outer[2]), r[0], r[2]);
                    let (oa, ob) = if ob > oa {
                        (oa.saturating_sub(1).max(r[0]), ob.saturating_add(1).min(r[2]))
                    } else {
                        (r[2], r[2])
                    };
                    (ha, hb, oa, ob)
                }
                Some(_) => (r[2], r[2], r[2], r[2]),
                None if has_hole => (r[2], r[2], r[0], r[2]),
                None => (r[2], r[2], r[2], r[2]),
            };
            let local_y = py - i.rect[1];
            let (fa, fb, raw, flat) = match row.flat() {
                Some((reach, cov)) => {
                    let (fa, fb) = flat_bounds(reach, cx, 0.0, whole, r[0], r[2]);
                    let raw = i.fill.map(|v| v * cov);
                    (fa, fb, raw, if row_alpha == 1.0 { raw } else { raw.map(|v| v * row_alpha) })
                }
                None => (r[2], r[2], [0.0; 4], [0.0; 4]),
            };
            // Split the flat span around `oa..ob` so only provably hole-free runs fast-fill.
            let (f1a, f1b, f2a, f2b) = if fb > fa {
                if ob > oa {
                    (fa, fb.min(oa), fa.max(ob), fb)
                } else {
                    (fa, fb, r[2], r[2])
                }
            } else {
                (r[2], r[2], r[2], r[2])
            };
            if !can_skip_flat(self.depth, dither_shadow, if dither_shadow { raw } else { flat }) {
                for (va, vb) in vis.iter() {
                    if f1b > f1a {
                        if dither_shadow {
                            self.put_dithered_alpha_span(f1a.max(va), f1b.min(vb), y, i.rect[0], local_y, raw, row_alpha);
                        } else {
                            self.put_span(f1a.max(va), f1b.min(vb), y, flat);
                        }
                    }
                    if f2b > f2a {
                        if dither_shadow {
                            self.put_dithered_alpha_span(f2a.max(va), f2b.min(vb), y, i.rect[0], local_y, raw, row_alpha);
                        } else {
                            self.put_span(f2a.max(va), f2b.min(vb), y, flat);
                        }
                    }
                }
            }
            for (va, vb) in vis.iter() {
                for_each_unskipped_span(va, vb, [(f1a, f1b), (f2a, f2b), (ha, hb)], |x0, x1| {
                    for x in x0..x1 {
                        let px = x as f32 + 0.5;
                        let dx = px - cx;
                        let cov = if row.inside(dx) {
                            shade::SHADOW_INSIDE
                        } else if row.is_zero(dx) {
                            continue;
                        } else {
                            let s = &mut sums[(x - self.tile[0]) as usize];
                            if s.is_nan() {
                                *s = row.sum(dx);
                            }
                            *s
                        };
                        let c = if (oa..ob).contains(&x) {
                            shade::shadow_cov_dithered(i, &row, px, cov, dither_shadow)
                        } else {
                            let raw_px = i.fill.map(|v| v * cov);
                            if dither_shadow { dither_alpha(raw_px, [px - i.rect[0], local_y]) } else { raw_px }
                        };
                        if c == [0.0; 4] {
                            continue;
                        }
                        let a = if (whole.0..=whole.1).contains(&px) { row_alpha } else { clip.alpha([px, py]) };
                        self.stats.shaded_px += 1;
                        if a > 0.0 {
                            self.put(x, y, c.map(|v| v * a));
                        }
                    }
                });
            }
        }
        self.segs = segs;
    }

    /// A sharp `KIND_INSET` (`i.params[2] < INSET_SHARP_SIGMA`): when the inner box collapses
    /// (`spread >= half` with zeroed inner radii so `lit == 0.0` everywhere), delegates the provable
    /// outer interior to `shaded`'s constant-fill span fast path; otherwise skips the provably lit
    /// hollow interior (`lit == 1.0`, so `1.0 - clamp01(lit) == 0.0`), leaving only the perimeter
    /// ring for `shade::boxes`. Falls back to unskipped `shaded` on non-finite or non-exact inputs.
    #[inline(never)]
    pub(super) fn inset_sharp(&mut self, i: &Instance, r: [u32; 4], clip: &Clip) {
        let spread = i.params[0];
        let [ox, oy, _, _] = i.uv;
        let [rx, ry, rw, rh] = i.rect;
        let half = [rw * 0.5, rh * 0.5];
        let center = [rx + half[0], ry + half[1]];
        let edges = [rx, ry, rx + rw, ry + rh];
        let ih = [(half[0] - spread).max(0.0), (half[1] - spread).max(0.0)];
        let inner_center = [center[0] + ox, center[1] + oy];
        let inner_edges = [
            inner_center[0] - ih[0],
            inner_center[1] - ih[1],
            inner_center[0] + ih[0],
            inner_center[1] + ih[1],
        ];
        let in_range = |v: f32| v.abs() <= INSET_SHARP_MAX_COORD;
        if !(i.params[2] < shader_consts::INSET_SHARP_SIGMA
            && rw > 0.0
            && rh > 0.0
            && in_range(spread)
            && in_range(ox)
            && in_range(oy)
            && i.rect.iter().copied().all(in_range)
            && i.radii.iter().copied().all(in_range)
            && i.fill.iter().all(|v| v.is_finite())
            && edges.iter().all(|v| v.is_finite())
            && center.iter().all(|v| v.is_finite())
            && inner_edges.iter().all(|v| v.is_finite())
            && inner_center.iter().all(|v| v.is_finite()))
        {
            return self.shaded(i, Kind::Inset, r, clip, None);
        }
        if i.fill == [0.0; 4] {
            return;
        }
        let inner_radii = i.radii.map(|rad| (rad.abs() - spread).max(0.0).copysign(rad));
        let outer_max = edges.into_iter().fold(0.0f32, |a, v| a.max(v.abs()));
        if ih[0] == 0.0 || ih[1] == 0.0 {
            let outer_exact = inner_radii == [0.0; 4]
                && (i.radii.iter().all(|&rad| rad != 0.0)
                    || (dyadic_16(center[0]) && dyadic_16(center[1]) && outer_max <= 131_072.0));
            let solid = outer_exact.then(|| Solid {
                edges,
                radii: safe_solid_radii(i.radii, edges),
                inset: 0.5 + ulp_pad(edges),
            });
            return self.shaded(i, Kind::Inset, r, clip, solid);
        }
        let max_c = inner_edges.into_iter().fold(outer_max, |a, v| a.max(v.abs()));
        let allow_hole = inner_radii.iter().all(|&rad| rad != 0.0)
            || (dyadic_16(center[0])
                && dyadic_16(center[1])
                && dyadic_16(ox)
                && dyadic_16(oy)
                && max_c <= 131_072.0)
            // At depth 0, `box_cov`'s `r == 0.0` 1-ULP rounding below `1.0` stays `<= 2^-10` for
            // `|qs| <= 8192`, so `fill * (1 - lit) * 255 <= 0.25 <= 0.5` is a no-op in `put`.
            || (self.depth == 0
                && ih[0].max(ih[1]) <= 8192.0
                && i.fill.iter().all(|&v| (0.0..=1.0).contains(&v)));
        if !allow_hole {
            return self.shaded(i, Kind::Inset, r, clip, None);
        }
        let hole_pad =
            ulp_pad(inner_edges).max(ulp_pad(edges)).max(ox.abs().max(oy.abs()) * 1e-5);
        let hole = Solid {
            edges: inner_edges,
            radii: safe_solid_radii(inner_radii, inner_edges),
            inset: 0.5 + hole_pad,
        };
        let segs = self.segments(r, None, clip);
        for (y, seg) in row_segments(&segs, r[1]..r[3]) {
            if seg.vis.is_empty() {
                continue;
            }
            let py = y as f32 + 0.5;
            let row_alpha = seg.row_alpha(clip, py);
            if row_alpha <= 0.0 {
                continue;
            }
            let whole = seg.whole;
            let (ha, hb) = centres(hole.span(py), r[0], r[2]);
            for (va, vb) in seg.vis.iter() {
                for x in va..ha.clamp(va, vb) {
                    self.pixel(i, Kind::Inset, clip, whole, row_alpha, x, y);
                }
                for x in hb.clamp(va, vb)..vb {
                    self.pixel(i, Kind::Inset, clip, whole, row_alpha, x, y);
                }
            }
        }
        self.segs = segs;
    }

    /// A blurred `KIND_INSET` (`i.params[2] >= INSET_SHARP_SIGMA`): reuses `ShadowRow` with the
    /// spread-adjusted inner box, skips provably invisible lit interiors at depth 0, fast-fills
    /// constant-coverage spans (flat middle/interior and zero-`lit` exterior rows) where the
    /// outer box and clip are whole or row-constant, and caches per-column erf sums across
    /// straight-side rows. Sharp insets (`params[2] < INSET_SHARP_SIGMA`) never enter this method.
    #[inline(never)]
    pub(super) fn inset_blurred(&mut self, i: &Instance, r: [u32; 4], clip: &Clip) {
        let dither_inset = self.dither_on() && i.params[2] >= shader_consts::INSET_SHARP_SIGMA;
        let half = [i.rect[2] * 0.5, i.rect[3] * 0.5];
        let center = [i.rect[0] + half[0], i.rect[1] + half[1]];
        let outer_solid = {
            let edges = [i.rect[0], i.rect[1], i.rect[0] + i.rect[2], i.rect[1] + i.rect[3]];
            (i.rect[2] > 0.0
                && i.rect[3] > 0.0
                && edges.iter().all(|v| v.is_finite())
                && i.radii.iter().all(|v| v.is_finite()))
            .then(|| Solid {
                edges,
                radii: safe_solid_radii(i.radii, edges),
                inset: 0.5 + ulp_pad(edges),
            })
        };
        let mut key = None;
        let mut sums = [f32::NAN; TILE_W as usize];
        let segs = self.segments(r, outer_solid, clip);
        for (y, seg) in row_segments(&segs, r[1]..r[3]) {
            if seg.vis.is_empty() {
                continue;
            }
            let py = y as f32 + 0.5;
            let row_alpha = seg.row_alpha(clip, py);
            if row_alpha <= 0.0 {
                continue;
            }
            let local_y = py - i.rect[1];
            let qy = py - center[1];
            let (whole, (ia, ib), vis) = (seg.whole, seg.solid, &seg.vis);
            let row = shade::inset_shadow_row(i, py);
            if row.is_zero_row() {
                // `lit == 0.0` across the entire row, so `1 - clamp01(lit) == 1.0`:
                // pixels inside `ia..ib` (`outer box_cov == 1` and row-constant clip) have constant
                // colour `row_fill`; only outer/clip edge pixels need `box_cov`.
                let row_fill = if row_alpha == 1.0 { i.fill } else { i.fill.map(|v| v * row_alpha) };
                let skip_fill = can_skip_flat(self.depth, dither_inset, if dither_inset { i.fill } else { row_fill });
                for (va, vb) in vis.iter() {
                    let mid_a = ia.max(va);
                    let mid_b = ib.min(vb);
                    if !skip_fill && mid_b > mid_a {
                        if dither_inset {
                            self.put_dithered_alpha_span(mid_a, mid_b, y, i.rect[0], local_y, i.fill, row_alpha);
                        } else {
                            self.put_span(mid_a, mid_b, y, row_fill);
                        }
                    }
                    for x in (va..ia.clamp(va, vb)).chain(ib.clamp(va, vb)..vb) {
                        let px = x as f32 + 0.5;
                        let outer = shade::box_cov([px - center[0], qy], half, i.radii);
                        if outer == 0.0 {
                            continue;
                        }
                        let raw_px = i.fill.map(|v| v * outer);
                        let c = if dither_inset { dither_alpha(raw_px, [px - i.rect[0], local_y]) } else { raw_px };
                        if c == [0.0; 4] {
                            continue;
                        }
                        let a = if (whole.0..=whole.1).contains(&px) { row_alpha } else { clip.alpha([px, py]) };
                        self.stats.shaded_px += 1;
                        if a > 0.0 {
                            self.put(x, y, c.map(|v| v * a));
                        }
                    }
                }
                continue;
            }
            if key != Some(row.key()) {
                key = Some(row.key());
                sums = [f32::NAN; TILE_W as usize];
            }
            // Constant-`lit` span inside `ia..ib` (where `outer box_cov == 1` and clip is row-constant).
            let (sa, sb, raw, flat) = match row.flat() {
                Some((reach, lit_cov)) if ib > ia => {
                    let (fa, fb) = flat_bounds(reach, center[0], i.uv[0], whole, ia, ib);
                    let inv = 1.0 - lit_cov.clamp(0.0, 1.0);
                    let raw = i.fill.map(|v| v * inv);
                    (fa, fb, raw, if row_alpha == 1.0 { raw } else { raw.map(|v| v * row_alpha) })
                }
                _ => (r[2], r[2], [0.0; 4], [0.0; 4]),
            };
            if sb > sa && !can_skip_flat(self.depth, dither_inset, if dither_inset { raw } else { flat }) {
                for (va, vb) in vis.iter() {
                    if dither_inset {
                        self.put_dithered_alpha_span(sa.max(va), sb.min(vb), y, i.rect[0], local_y, raw, row_alpha);
                    } else {
                        self.put_span(sa.max(va), sb.min(vb), y, flat);
                    }
                }
            }
            for (va, vb) in vis.iter() {
                for_each_unskipped_span(va, vb, [(sa, sb), (0, 0), (0, 0)], |x0, x1| {
                    for x in x0..x1 {
                        let px = x as f32 + 0.5;
                        let qx = px - center[0];
                        let outer = if (ia..ib).contains(&x) {
                            1.0
                        } else {
                            let o = shade::box_cov([qx, qy], half, i.radii);
                            if o == 0.0 {
                                continue;
                            }
                            o
                        };
                        let dx = qx - i.uv[0];
                        let lit = if row.inside(dx) {
                            shade::SHADOW_INSIDE
                        } else if row.is_zero(dx) {
                            0.0
                        } else {
                            let s = &mut sums[(x - self.tile[0]) as usize];
                            if s.is_nan() {
                                *s = row.sum(dx);
                            }
                            *s
                        };
                        let raw_px = i.fill.map(|v| v * (outer * (1.0 - lit.clamp(0.0, 1.0))));
                        let c = if dither_inset { dither_alpha(raw_px, [px - i.rect[0], local_y]) } else { raw_px };
                        if c == [0.0; 4] {
                            continue;
                        }
                        let a = if (whole.0..=whole.1).contains(&px) { row_alpha } else { clip.alpha([px, py]) };
                        self.stats.shaded_px += 1;
                        if a > 0.0 {
                            self.put(x, y, c.map(|v| v * a));
                        }
                    }
                });
            }
        }
        self.segs = segs;
    }
}

#[cfg(test)]
mod tests {
    use super::for_each_unskipped_span;

    fn assert_matches_brute_force(va: u32, vb: u32, skips: [(u32, u32); 3]) {
        let mut got = Vec::new();
        let mut prev_end = None;
        for_each_unskipped_span(va, vb, skips, |x0, x1| {
            assert!(va <= x0 && x0 < x1 && x1 <= vb, "bad span ({x0}, {x1}) for {va}..{vb}");
            if let Some(prev) = prev_end {
                assert!(x0 > prev, "non-maximal or unsorted span ({x0}, {x1}) after {prev}");
            }
            prev_end = Some(x1);
            got.extend(x0..x1);
        });
        let want: Vec<u32> = (va..vb)
            .filter(|x| !skips.iter().any(|&(a, b)| (a..b).contains(x)))
            .collect();
        assert_eq!(got, want, "va={va} vb={vb} skips={skips:?}");
    }

    #[test]
    fn unskipped_spans_match_brute_force() {
        let m = u32::MAX;
        let cases: &[(u32, u32, [(u32, u32); 3])] = &[
            (0, 0, [(0, 0); 3]),
            (5, 5, [(0, 10), (2, 3), (5, 5)]),
            (10, 4, [(0, 10), (5, 8), (12, 15)]),
            (0, 8, [(0, 0); 3]),
            (2, 10, [(5, 5), (9, 3), (100, 50)]),
            (0, 12, [(8, 10), (4, 6), (1, 3)]),
            (0, 12, [(1, 4), (7, 10), (4, 7)]),
            (0, 12, [(2, 8), (4, 6), (6, 10)]),
            (0, 12, [(2, 10), (2, 5), (2, 10)]),
            (4, 10, [(0, 2), (12, 20), (0, 0)]),
            (4, 10, [(0, 6), (8, 20), (0, 0)]),
            (4, 10, [(0, 20), (0, 0), (0, 0)]),
            (0, 10, [(0, 4), (7, 10), (3, 8)]),
            (0, 10, [(3, 7), (0, 0), (0, 0)]),
            (2, 8, [(0, 4), (6, m), (0, 0)]),
            (m, m, [(m - 2, m), (0, m), (m, m)]),
            (m, m - 3, [(m - 4, m), (0, 0), (0, 0)]),
            (m - 3, m, [(0, 0); 3]),
            (m - 5, m, [(m - 4, m - 2), (m - 1, m), (0, 0)]),
            (m - 5, m, [(m - 6, m), (m, m), (m - 2, m - 4)]),
            (m - 4, m, [(m - 3, m - 1), (m - 4, m - 3), (m - 1, m)]),
        ];
        for &(va, vb, skips) in cases {
            assert_matches_brute_force(va, vb, skips);
        }

        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next_u32 = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 32) as u32
        };
        for _ in 0..1_000 {
            let va = next_u32() % 64;
            let vb = if next_u32() & 3 == 0 { next_u32() % 64 } else { va + next_u32() % 64 };
            let skips = [
                (next_u32() % 132, next_u32() % 132),
                (next_u32() % 132, next_u32() % 132),
                (next_u32() % 132, next_u32() % 132),
            ];
            assert_matches_brute_force(va, vb, skips);
        }
    }
}
