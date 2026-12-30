//! Scanline-hoisted bilinear sampling and interior-span helper for `KIND_BACKDROP_BLUR`.

use super::Blurred;
use super::super::bin::{EMPTY, Solid, intersect};
use super::super::blend;
use super::super::raster::{f16_bits_to_f32x4, f16x4, safe_solid_radii, ulp_pad};
use super::super::shade::{Clip, sd_rounded};
use rune_core::color_matrix::ColorMatrix;
use rune_paint::Instance;

/// Conservative full-coverage interior of a `KIND_BACKDROP_BLUR` rounded rect where
/// `(0.5 - sd_rounded(...)).clamp(0.0, 1.0) == 1.0` holds at every pixel centre.
#[inline]
pub(in super::super) fn interior(i: &Instance) -> Option<Solid> {
    if !(i.rect[2] > 0.0 && i.rect[3] > 0.0)
        || !i.rect.iter().all(|v| v.is_finite())
        || !i.radii.iter().all(|v| v.is_finite())
    {
        return None;
    }
    let edges = [i.rect[0], i.rect[1], i.rect[0] + i.rect[2], i.rect[1] + i.rect[3]];
    if !edges.iter().all(|v| v.is_finite()) {
        return None;
    }
    let inset = 0.5 + ulp_pad(edges);
    if !inset.is_finite() {
        return None;
    }
    Some(Solid { edges, radii: safe_solid_radii(i.radii, edges), inset })
}

/// Conservative ULP-padded clip span guard for `Painter::backdrop`.
///
/// `bin::clip_span` and `bin::clip_row_span` use unpadded `0.5` and fade insets, so a pixel right
/// on a fractional clip boundary can enter `seg.whole` or `seg.solid` even when scalar
/// `Clip::alpha` evaluates a few ULPs below `1.0` (for example rounded clip `[3.7, 0.0, 20.0, 24.0]`
/// with radius `4.0` at `(19.5, 10.5)`, where `sd_rounded` rounding drops `0.5 * clip_alpha * 255`
/// below the `127.5` round-to-even midpoint from `128` to `127`). Narrowing `whole` (and the fast
/// interior span derived from it) by `ulp_pad(clip.rect)` routes that 1-pixel boundary band
/// through exact `Clip::alpha`.
#[derive(Clone, Copy)]
pub(in super::super) enum ClipGuard {
    /// Plain rectangular clip inside the exact `f32` half-pixel range (`|c| < 2^22`):
    /// `seg.whole` already matches `Clip::alpha` bit-for-bit.
    Exact,
    /// Non-finite, degenerate, or overflowing clip: always evaluate exact `Clip::alpha`.
    AlwaysFallback,
    /// Padded inner bounds `[x0, y0, x1, y1]` plus an optional padded rounded-clip [`Solid`].
    Padded { bounds: [f32; 4], rounded: Option<Solid> },
}

impl ClipGuard {
    /// Builds a guard for `clip` once per backdrop instance; `plain` is `true` iff `i.fade == [0; 4]`.
    #[inline]
    pub(in super::super) fn new(clip: &Clip, plain: bool) -> Self {
        const EXACT_PLAIN_LIMIT: f32 = 4_194_304.0;
        if clip.has_spatial() {
            return Self::AlwaysFallback;
        }
        let edges = clip.rect;
        if plain && edges.iter().all(|v| v.abs() < EXACT_PLAIN_LIMIT) {
            return Self::Exact;
        }
        if !edges.iter().all(|v| v.is_finite())
            || !(edges[2] - edges[0]).is_finite()
            || !(edges[3] - edges[1]).is_finite()
            || !(edges[2] > edges[0] && edges[3] > edges[1])
        {
            return Self::AlwaysFallback;
        }
        let inset = clip.inset();
        let pad = ulp_pad(edges);
        if !inset.iter().all(|v| v.is_finite()) || !pad.is_finite() {
            return Self::AlwaysFallback;
        }
        let bounds = [
            edges[0] + (inset[0] + pad),
            edges[1] + (inset[1] + pad),
            edges[2] - (inset[2] + pad),
            edges[3] - (inset[3] + pad),
        ];
        if !bounds.iter().all(|v| v.is_finite()) {
            return Self::AlwaysFallback;
        }
        let rounded = match clip.radii {
            None => None,
            Some(radii) => {
                let r_inset = 0.5 + pad;
                if !radii.iter().all(|v| v.is_finite()) || !r_inset.is_finite() {
                    return Self::AlwaysFallback;
                }
                Some(Solid { edges, radii: safe_solid_radii(radii, edges), inset: r_inset })
            }
        };
        Self::Padded { bounds, rounded }
    }

    /// Returns a narrowed `whole` span on scanline `py`, or `None` when `whole` needs no narrowing.
    ///
    /// When `faded` is `true`, the caller already evaluated `clip.vertical_alpha(py)` directly, so
    /// vertical fade bounds are not re-applied (only horizontal bounds and any rounded corner span).
    #[inline]
    pub(in super::super) fn narrow(
        self,
        whole: (f32, f32),
        py: f32,
        faded: bool,
    ) -> Option<(f32, f32)> {
        match self {
            Self::Exact => None,
            Self::AlwaysFallback => Some(EMPTY),
            Self::Padded { bounds, rounded } => {
                if !faded && (py < bounds[1] || py > bounds[3]) {
                    return Some(EMPTY);
                }
                let mut out = intersect(whole, (bounds[0], bounds[2]));
                if let Some(solid) = rounded {
                    out = intersect(out, solid.span(py));
                }
                Some(out)
            }
        }
    }
}

/// Scanline-hoisted bilinear sampler over a [`Blurred`] level-0 up-chain image.
///
/// Precomputes the vertical tap rows `(row0, row1)` and blend weight `fy`, hoists an exact `f64`
/// reciprocal of `place[2]` so `(f64::from(px - place[0]) * inv_place_w) as f32` is 0-ULP
/// bit-identical to `(px - place[0]) / place[2]` for every finite `f32` numerator and non-zero
/// denominator (unlike an `f32` reciprocal, which can drift by 1 ULP on non-power-of-two extents),
/// and caches the last unpacked `f16` 2×2 texel quad across `x`.
pub(in super::super) struct BlurredRow<'a> {
    row0: &'a [[u16; 4]],
    row1: &'a [[u16; 4]],
    fy: f32,
    place_x: f32,
    inv_place_w: f64,
    w_f32: f32,
    max_x: i32,
    prev_x0: usize,
    prev_x1: usize,
    t00: [f32; 4],
    t10: [f32; 4],
    t01: [f32; 4],
    t11: [f32; 4],
}

impl<'a> BlurredRow<'a> {
    /// Prepares row sampling for pixel-centre scanline `py`, returning `None` if `b` is empty.
    #[inline]
    pub(in super::super) fn new(b: &'a Blurred, py: f32) -> Option<Self> {
        if b.up.w == 0 || b.up.h == 0 {
            return None;
        }
        let w = b.up.w as usize;
        let v = (py - b.place[1]) / b.place[3];
        let y = v * b.up.h as f32 - 0.5;
        let fy0 = y.floor();
        let fy = y - fy0;
        let max_y = b.up.h as i32 - 1;
        let y0 = (fy0 as i32).clamp(0, max_y) as usize;
        let y1 = ((fy0 + 1.0) as i32).clamp(0, max_y) as usize;
        let row0 = &b.up.px[y0 * w..(y0 + 1) * w];
        let row1 = &b.up.px[y1 * w..(y1 + 1) * w];
        Some(Self {
            row0,
            row1,
            fy,
            place_x: b.place[0],
            inv_place_w: 1.0 / f64::from(b.place[2]),
            w_f32: b.up.w as f32,
            max_x: b.up.w as i32 - 1,
            prev_x0: usize::MAX,
            prev_x1: usize::MAX,
            t00: [0.0; 4],
            t10: [0.0; 4],
            t01: [0.0; 4],
            t11: [0.0; 4],
        })
    }

    #[inline(always)]
    fn load_quad(&mut self, x0: usize, x1: usize) {
        if x0 == self.prev_x0 && x1 == self.prev_x1 {
            return;
        }
        if x0 == self.prev_x1 {
            self.t00 = self.t10;
            self.t01 = self.t11;
        } else {
            self.t00 = f16_bits_to_f32x4(self.row0[x0]);
            self.t01 = f16_bits_to_f32x4(self.row1[x0]);
        }
        self.t10 = if x1 == x0 { self.t00 } else { f16_bits_to_f32x4(self.row0[x1]) };
        self.t11 = if x1 == x0 { self.t01 } else { f16_bits_to_f32x4(self.row1[x1]) };
        self.prev_x0 = x0;
        self.prev_x1 = x1;
    }

    /// Samples the blurred pyramid at pixel-centre x coordinate `px`, matching `Level::sample`
    /// bit-for-bit without transposing the horizontal-then-vertical `mix` order.
    #[inline]
    pub(in super::super) fn sample(&mut self, px: f32) -> [f32; 4] {
        let u = (f64::from(px - self.place_x) * self.inv_place_w) as f32;
        let x = u * self.w_f32 - 0.5;
        let fx0 = x.floor();
        let fx = x - fx0;
        let x0 = (fx0 as i32).clamp(0, self.max_x) as usize;
        let x1 = ((fx0 + 1.0) as i32).clamp(0, self.max_x) as usize;
        self.load_quad(x0, x1);
        let mix = |a: [f32; 4], b: [f32; 4], t: f32| -> [f32; 4] {
            std::array::from_fn(|c| a[c] * (1.0 - t) + b[c] * t)
        };
        mix(mix(self.t00, self.t10, fx), mix(self.t01, self.t11, fx), self.fy)
    }

    /// Samples four consecutive pixel centres (`px0 + 0.0..=3.0`), sharing unpacked `f16` texel
    /// columns in local registers across the quad and matching four sequential [`Self::sample`]
    /// calls bit-for-bit.
    #[inline]
    pub(in super::super) fn sample_quad(&mut self, px0: f32) -> [[f32; 4]; 4] {
        let (mut p0, mut p1) = (self.prev_x0, self.prev_x1);
        let (mut t00, mut t10, mut t01, mut t11) = (self.t00, self.t10, self.t01, self.t11);
        let (row0, row1, fy, place_x, inv_w, w_f32, max_x) =
            (self.row0, self.row1, self.fy, self.place_x, self.inv_place_w, self.w_f32, self.max_x);
        let mix = |a: [f32; 4], b: [f32; 4], t: f32| -> [f32; 4] {
            std::array::from_fn(|c| a[c] * (1.0 - t) + b[c] * t)
        };
        let out = [0.0f32, 1.0, 2.0, 3.0].map(|dx| {
            let u = (f64::from(px0 + dx - place_x) * inv_w) as f32;
            let x = u * w_f32 - 0.5;
            let fx0 = x.floor();
            let fx = x - fx0;
            let x0 = (fx0 as i32).clamp(0, max_x) as usize;
            let x1 = ((fx0 + 1.0) as i32).clamp(0, max_x) as usize;
            if x0 != p0 || x1 != p1 {
                if x0 == p1 {
                    t00 = t10;
                    t01 = t11;
                } else {
                    t00 = f16_bits_to_f32x4(row0[x0]);
                    t01 = f16_bits_to_f32x4(row1[x0]);
                }
                t10 = if x1 == x0 { t00 } else { f16_bits_to_f32x4(row0[x1]) };
                t11 = if x1 == x0 { t01 } else { f16_bits_to_f32x4(row1[x1]) };
                p0 = x0;
                p1 = x1;
            }
            mix(mix(t00, t10, fx), mix(t01, t11, fx), fy)
        });
        (self.prev_x0, self.prev_x1) = (p0, p1);
        (self.t00, self.t10, self.t01, self.t11) = (t00, t10, t01, t11);
        out
    }

    /// Samples four consecutive pixel centres (`px0 + 0.0..=3.0`) and applies the optional
    /// premultiplied [`ColorMatrix`] filter identically to four [`Self::sample_filtered`] calls.
    #[inline]
    pub(in super::super) fn sample_quad_filtered(
        &mut self,
        px0: f32,
        filter: Option<ColorMatrix>,
        srgb_blend: bool,
    ) -> [[f32; 4]; 4] {
        let mut out = self.sample_quad(px0);
        if let Some(matrix) = filter {
            matrix.apply_premul_f32(&mut out, srgb_blend);
        }
        out
    }

    /// Writes interior backdrop pixels for `x0..x0 + dst.len() / 4` into BGRA8 row `dst`, sampling
    /// four consecutive pixels at a time via [`Self::sample_quad_filtered`] (sharing unpacked
    /// `f16` texel columns in local registers) before dispatching 4-pixel SIMD row writes, with an
    /// exact scalar tail for the trailing `0..4` pixels.
    #[inline]
    pub(in super::super) fn composite_bgra_row(
        &mut self,
        dst: &mut [u8],
        x0: u32,
        cov: f32,
        steps_cov: f32,
        keep: f32,
        filter: Option<ColorMatrix>,
        srgb_blend: bool,
    ) {
        let n = dst.len() / 4;
        let opaque = steps_cov == 255.0;
        let mut done = 0usize;
        if n >= 4 {
            let mut buf = [[0.0f32; 4]; 32];
            let scale = opaque && cov != 1.0;
            while done + 4 <= n {
                let take = ((n - done) & !3).min(buf.len());
                let mut off = 0usize;
                while off < take {
                    let px0 = (x0 + (done + off) as u32) as f32 + 0.5;
                    let mut quad = self.sample_quad_filtered(px0, filter, srgb_blend);
                    if scale {
                        for c in &mut quad {
                            *c = c.map(|v| v * cov);
                        }
                    }
                    buf[off..off + 4].copy_from_slice(&quad);
                    off += 4;
                }
                let slice = &mut dst[done * 4..(done + take) * 4];
                if opaque {
                    blend::write_opaque_slice(slice, &buf[..take]);
                } else {
                    blend::lerp_slice_const_cov(slice, &buf[..take], cov, keep);
                }
                done += take;
            }
        }
        if done < n {
            let tail = &mut dst[done * 4..n * 4];
            let base_x = x0 + done as u32;
            let mut sample =
                |idx: usize| self.sample_filtered((base_x + idx as u32) as f32 + 0.5, filter, srgb_blend);
            if opaque {
                if cov == 1.0 {
                    blend::write_opaque_row(tail, sample);
                } else {
                    blend::write_opaque_row(tail, |idx| sample(idx).map(|v| v * cov));
                }
            } else {
                blend::lerp_row_const_cov(tail, cov, keep, sample);
            }
        }
    }

    /// Writes interior backdrop pixels for `x0..x0 + dst.len()` into an `f16`-quantized layer
    /// scratch row `dst`, sampling four consecutive pixels at a time via
    /// [`Self::sample_quad_filtered`] with an exact scalar tail for the trailing `0..4` pixels.
    #[inline]
    pub(in super::super) fn composite_f16_row(
        &mut self,
        dst: &mut [[f32; 4]],
        x0: u32,
        cov: f32,
        keep: f32,
        filter: Option<ColorMatrix>,
        srgb_blend: bool,
    ) {
        let n = dst.len();
        let mut done = 0usize;
        if cov == 1.0 {
            while done + 4 <= n {
                let quad = self.sample_quad_filtered((x0 + done as u32) as f32 + 0.5, filter, srgb_blend);
                for (d, col) in dst[done..done + 4].iter_mut().zip(quad) {
                    *d = f16x4(col);
                }
                done += 4;
            }
            for (off, d) in dst[done..].iter_mut().enumerate() {
                *d = f16x4(self.sample_filtered((x0 + (done + off) as u32) as f32 + 0.5, filter, srgb_blend));
            }
        } else {
            while done + 4 <= n {
                let quad = self.sample_quad_filtered((x0 + done as u32) as f32 + 0.5, filter, srgb_blend);
                for (d, col) in dst[done..done + 4].iter_mut().zip(quad) {
                    let src = f16x4(col.map(|v| v * cov));
                    *d = f16x4(std::array::from_fn(|ch| src[ch] + d[ch] * keep));
                }
                done += 4;
            }
            for (off, d) in dst[done..].iter_mut().enumerate() {
                let src = f16x4(
                    self.sample_filtered((x0 + (done + off) as u32) as f32 + 0.5, filter, srgb_blend)
                        .map(|v| v * cov),
                );
                *d = f16x4(std::array::from_fn(|ch| src[ch] + d[ch] * keep));
            }
        }
    }

    /// Samples at `px` and applies the optional premultiplied [`ColorMatrix`] filter identically
    /// to `backdrop::composite`.
    #[inline]
    pub(in super::super) fn sample_filtered(
        &mut self,
        px: f32,
        filter: Option<ColorMatrix>,
        srgb_blend: bool,
    ) -> [f32; 4] {
        let col = self.sample(px);
        match filter {
            Some(matrix) => matrix.apply_premul(col, srgb_blend),
            None => col,
        }
    }

    /// Evaluates one edge/corner pixel at `(px, py)` with precomputed `qy = py - i.rect[1] - half[1]`,
    /// reusing the row-constant clip alpha inside `whole` and this scanline's cached `BlurredRow`.
    #[inline]
    pub(in super::super) fn composite_edge(
        &mut self,
        px: f32,
        py: f32,
        qy: f32,
        i: &Instance,
        half: [f32; 2],
        clip: &Clip,
        whole: (f32, f32),
        row_alpha: f32,
        opacity: f32,
        filter: Option<ColorMatrix>,
        srgb_blend: bool,
    ) -> ([f32; 4], f32) {
        let d = sd_rounded([px - i.rect[0] - half[0], qy], half, i.radii);
        let rect_cov = (0.5 - d).clamp(0.0, 1.0);
        if !(rect_cov > 0.0) {
            return ([0.0; 4], 0.0);
        }
        let clip_alpha =
            if px >= whole.0 && px <= whole.1 { row_alpha } else { clip.alpha([px, py]) };
        let cov = rect_cov * clip_alpha * opacity;
        if !(cov > 0.0) {
            return ([0.0; 4], 0.0);
        }
        (self.sample_filtered(px, filter, srgb_blend), cov)
    }
}

/// Scalar reference composite at pixel centre `p`: the blurred (and optionally colour-matrix
/// filtered) premultiplied sample and the rounded-rect, clip, and opacity coverage in `0..=1`.
#[cfg(test)]
pub(in super::super) fn composite(
    b: &Blurred,
    i: &Instance,
    clip: &Clip,
    p: [f32; 2],
    filter: Option<ColorMatrix>,
    srgb_blend: bool,
) -> ([f32; 4], f32) {
    let half = [i.rect[2] * 0.5, i.rect[3] * 0.5];
    let d = sd_rounded([p[0] - i.rect[0] - half[0], p[1] - i.rect[1] - half[1]], half, i.radii);
    let cov = (0.5 - d).clamp(0.0, 1.0) * clip.alpha(p) * i.fill[3];
    if cov <= 0.0 {
        return ([0.0; 4], 0.0);
    }
    let mut col =
        b.up.sample([(p[0] - b.place[0]) / b.place[2], (p[1] - b.place[1]) / b.place[3]]);
    if let Some(matrix) = filter {
        col = matrix.apply_premul(col, srgb_blend);
    }
    (col, cov)
}
