//! Hoisted per-instance and per-row `KIND_IMAGE` sampling invariants and verified-opaque 1:1 sRGB
//! `RGBA -> BGRA` span swizzling.
//!
//! `PreparedImage` validates geometry, flags, wrap mode, atlas bounds, sRGB tables, and 1:1
//! interior eligibility once per instance instead of repeating them per pixel, keeping exact
//! bit-for-bit equivalence with [`super::image`].

use super::image::{decode_texel_bytes, image_gamut_from_flags, srgb_tables, wrap_texel};
use super::super::bin::Solid;
use super::{clamp01, mix4, scale4, sd_rounded};
use rune_paint::{Instance, shader_consts};

/// Exact integer-coordinate bounds where `f32` arithmetic for `rect` and `edges` is exact.
const EXACT_INT_ORIGIN_MAX: f32 = 1_048_576.0;
const EXACT_INT_SPAN_MAX: f32 = 16_384.0;
/// Conservative inset padding for fractional-rect interior `Solid` bounds so 1-ULP boundary
/// rounding stays on the exact SDF path.
const FRACTIONAL_INSET: f32 = 0.500_5;
/// Small corner-radius padding for `Solid` on rounded images so continuous/fractional corner
/// boundaries never misclassify an AA edge pixel as interior.
const ROUNDED_SOLID_PAD: f32 = 0.01;

/// Exact 1:1 unwrapped, untinted, sRGB, full-opacity interior span blit coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Direct1to1 {
    /// Integer destination rect origin `[rect[0] as i64, rect[1] as i64]`.
    pub(crate) origin: [i64; 2],
    /// Non-negative atlas texel origin `[lo[0] as usize, lo[1] as usize]`.
    pub(crate) tex_origin: [usize; 2],
}

/// Per-instance hoisted invariants for `KIND_IMAGE` rasterization.
pub(crate) struct PreparedImage<'p> {
    page_data: &'p [u8],
    page_width: u32,
    page_stride: usize,
    rect: [f32; 4],
    half: [f32; 2],
    radii: [f32; 4],
    fill: [f32; 4],
    border: [f32; 4],
    uv: [f32; 4],
    lo: [i32; 2],
    hi: [i32; 2],
    dim: [i32; 2],
    period: [f32; 2],
    premultiplied: bool,
    tinted: bool,
    invert: bool,
    /// True when `IMAGE_FLAG_NEAREST` is set or `is_unit_aligned_image(i)` holds (pixel centres).
    nearest_at_centres: bool,
    gamut: u8,
    wrap: u32,
    fill_finite: bool,
    linear: bool,
    tables: &'static ([f32; 256], [f32; 256]),
    direct_1to1: Option<Direct1to1>,
    interior: Option<Solid>,
}

/// Per-scanline hoisted Y sampling state for [`PreparedImage`].
#[derive(Clone, Copy)]
pub(crate) struct ImageRow<'p> {
    dy: f32,
    row0: Option<&'p [u8]>,
    row1: Option<&'p [u8]>,
    fy: f32,
}

impl<'p> PreparedImage<'p> {
    /// Validates `i` against `page` and hoists all per-instance geometry, flag, wrap, and atlas
    /// invariants. Returns `None` when the entire instance produces transparent `[0.0; 4]`.
    pub(crate) fn new(
        i: &Instance,
        page: &'p super::super::Image<'_>,
    ) -> Option<Self> {
        if !(i.rect[2] > 0.0 && i.rect[3] > 0.0 && i.uv[2] > 0.0 && i.uv[3] > 0.0)
            || !i.rect[2].is_finite()
            || !i.rect[3].is_finite()
            || !i.uv[0].is_finite()
            || !i.uv[1].is_finite()
            || !i.uv[2].is_finite()
            || !i.uv[3].is_finite()
        {
            return None;
        }
        let flags = if i.params[2].is_finite() {
            (i.params[2].max(0.0) + 0.5) as u32
        } else {
            0
        };
        let premultiplied = (flags & shader_consts::IMAGE_FLAG_PREMULTIPLIED) != 0;
        let tinted = (flags & shader_consts::IMAGE_FLAG_TINT) != 0;
        let invert = (flags & shader_consts::IMAGE_FLAG_INVERT) != 0;
        let flag_nearest = (flags & shader_consts::IMAGE_FLAG_NEAREST) != 0;
        let gamut = image_gamut_from_flags(flags);
        let wrap = if i.params[3].is_finite() {
            (i.params[3].max(0.0) + 0.5) as u32
        } else {
            0
        };
        if wrap > 1
            && !(i.border[2] > 0.0
                && i.border[3] > 0.0
                && i.border.iter().all(|v| v.is_finite()))
        {
            return None;
        }
        if (tinted && i.fill == [0.0; 4]) || (!tinted && i.fill[3] == 0.0) {
            return None;
        }
        let unit_aligned = rune_paint::is_unit_aligned_image(i);
        let nearest_at_centres = flag_nearest || unit_aligned;
        let half = [i.rect[2] * 0.5, i.rect[3] * 0.5];
        let lo = [i.uv[0] as i32, i.uv[1] as i32];
        // Sub-texel crops (0 < uv < 1) span <1 texel and sample `lo` without bleeding neighbours.
        let hi = [
            lo[0].saturating_add((i.uv[2] as i32).saturating_sub(1).max(0)),
            lo[1].saturating_add((i.uv[3] as i32).saturating_sub(1).max(0)),
        ];
        let dim = [
            hi[0].saturating_sub(lo[0]).saturating_add(1),
            hi[1].saturating_sub(lo[1]).saturating_add(1),
        ];
        let scale = if wrap == shader_consts::IMAGE_WRAP_MIRROR {
            2.0
        } else {
            1.0
        };
        let period = [dim[0] as f32 * scale, dim[1] as f32 * scale];
        let rect_finite = i.rect[0].is_finite() && i.rect[1].is_finite();
        let radii_finite = i.radii.iter().all(|v| v.is_finite());
        let interior = (rect_finite && radii_finite).then(|| {
            let exact_int_rect = i.rect[0] == i.rect[0].floor()
                && i.rect[1] == i.rect[1].floor()
                && i.rect[2] == i.rect[2].floor()
                && i.rect[3] == i.rect[3].floor()
                && i.rect[0].abs() <= EXACT_INT_ORIGIN_MAX
                && i.rect[1].abs() <= EXACT_INT_ORIGIN_MAX
                && i.rect[2] <= EXACT_INT_SPAN_MAX
                && i.rect[3] <= EXACT_INT_SPAN_MAX;
            Solid {
                edges: [
                    i.rect[0],
                    i.rect[1],
                    i.rect[0] + i.rect[2],
                    i.rect[1] + i.rect[3],
                ],
                radii: conservative_solid_radii(i.radii),
                inset: if exact_int_rect { 0.5 } else { FRACTIONAL_INSET },
            }
        });
        let page_data: &'p [u8] = page.data.as_ref();
        let page_width = page.width;
        let page_stride = page_width as usize * 4;
        let direct_1to1 = if wrap <= 1
            && !tinted
            && !invert
            && gamut == 0
            && i.fill[3] == 1.0
            && unit_aligned
            && i.uv[2] == i.rect[2]
            && i.uv[3] == i.rect[3]
            && interior.is_some()
            && page_width > 0
            && lo[0] >= 0
            && lo[1] >= 0
        {
            let tex_w = i.rect[2] as u64;
            let tex_h = i.rect[3] as u64;
            let page_rows = (page_data.len() / page_stride) as u64;
            let in_bounds = (lo[0] as u64)
                .checked_add(tex_w)
                .is_some_and(|x1| x1 <= u64::from(page_width))
                && (lo[1] as u64)
                    .checked_add(tex_h)
                    .is_some_and(|y1| y1 <= page_rows);
            in_bounds.then_some(Direct1to1 {
                origin: [i.rect[0] as i64, i.rect[1] as i64],
                tex_origin: [lo[0] as usize, lo[1] as usize],
            })
        } else {
            None
        };
        Some(Self {
            page_data,
            page_width,
            page_stride,
            rect: i.rect,
            half,
            radii: i.radii,
            fill: i.fill,
            border: i.border,
            uv: i.uv,
            lo,
            hi,
            dim,
            period,
            premultiplied,
            tinted,
            invert,
            nearest_at_centres,
            gamut,
            wrap,
            fill_finite: i.fill.iter().all(|v| v.is_finite()),
            linear: false,
            tables: srgb_tables(),
            direct_1to1,
            interior,
        })
    }

    /// Switches texel decoding to premultiplied linear light for `Bgra8UnormSrgb` targets.
    #[inline]
    pub(crate) fn with_linear(mut self, linear: bool) -> Self {
        self.linear = linear;
        if linear {
            self.direct_1to1 = None;
        }
        self
    }

    #[inline]
    pub(crate) fn direct_1to1(&self) -> Option<Direct1to1> {
        self.direct_1to1
    }

    #[inline]
    pub(crate) fn interior(&self) -> Option<Solid> {
        self.interior
    }

    /// Tightly packed RGBA8 source bytes for interior span `x0..x1` on row `y` of a verified
    /// `Direct1to1` instance.
    #[inline]
    pub(crate) fn direct_src_span(
        &self,
        d1: Direct1to1,
        x0: u32,
        x1: u32,
        y: u32,
    ) -> &'p [u8] {
        let sy = (i64::from(y) - d1.origin[1]) as usize + d1.tex_origin[1];
        let sx = (i64::from(x0) - d1.origin[0]) as usize + d1.tex_origin[0];
        let off = sy * self.page_stride + sx * 4;
        let len = (x1 - x0) as usize * 4;
        &self.page_data[off..off + len]
    }

    /// Exact sRGB decode of one translucent (`0 < px[3] < 255`) texel using the hoisted tables.
    #[inline]
    pub(crate) fn decode_srgb_translucent(&self, px: [u8; 4]) -> [f32; 4] {
        let a = px[3] as f32 / 255.0;
        if !self.premultiplied {
            return [
                (px[0] as f32 / 255.0) * a,
                (px[1] as f32 / 255.0) * a,
                (px[2] as f32 / 255.0) * a,
                a,
            ];
        }
        let (decoded, _) = self.tables;
        let e = |v: u8| rune_core::color::srgb_encode((decoded[v as usize] / a).clamp(0.0, 1.0)) * a;
        [e(px[0]), e(px[1]), e(px[2]), a]
    }

    #[inline]
    fn row_slice(&self, ty: i32) -> Option<&'p [u8]> {
        if ty < 0 || self.page_width == 0 {
            return None;
        }
        let start = (ty as usize).checked_mul(self.page_stride)?;
        if start >= self.page_data.len() {
            return None;
        }
        let end = start.saturating_add(self.page_stride).min(self.page_data.len());
        Some(&self.page_data[start..end])
    }

    #[inline]
    fn texel_from_row(&self, row: Option<&'p [u8]>, tx: i32) -> [f32; 4] {
        let Some(row) = row else {
            return [0.0; 4];
        };
        if tx < 0 || tx as u32 >= self.page_width {
            return [0.0; 4];
        }
        let at = tx as usize * 4;
        let Some(c) = row.get(at..at + 4) else {
            return [0.0; 4];
        };
        if self.linear {
            return crate::software_fx::blend::decode_image_texel_linear(
                [c[0], c[1], c[2], c[3]],
                self.premultiplied,
                self.gamut,
                &self.tables.0,
            );
        }
        decode_texel_bytes(
            [c[0], c[1], c[2], c[3]],
            self.premultiplied,
            self.gamut,
            self.tables,
        )
    }

    /// Hoists Y coordinate mapping, wrap reduction, and source row slices once per scanline `y`.
    /// Returns `None` when the row's Y coordinate is non-finite and draws nothing.
    #[inline]
    pub(crate) fn prepare_row(&self, y: u32) -> Option<ImageRow<'p>> {
        let py = y as f32 + 0.5;
        let dy = py - self.rect[1] - self.half[1];
        if self.fill_finite && self.radii == [0.0; 4] && dy.abs() - self.half[1] >= 0.5 {
            return None;
        }
        if self.wrap <= 1 {
            let uv_y = (py - self.rect[1]) * self.uv[3] / self.rect[3];
            if !uv_y.is_finite() {
                return None;
            }
            if self.nearest_at_centres {
                let ty = self
                    .lo[1]
                    .saturating_add(uv_y.floor() as i32)
                    .clamp(self.lo[1], self.hi[1]);
                return Some(ImageRow {
                    dy,
                    row0: self.row_slice(ty),
                    row1: None,
                    fy: 0.0,
                });
            }
            let local_y = uv_y - 0.5;
            let base_y = local_y.floor();
            let fy = local_y - base_y;
            let by = self.lo[1].saturating_add(base_y as i32);
            let ty0 = by.clamp(self.lo[1], self.hi[1]);
            let ty1 = by.saturating_add(1).clamp(self.lo[1], self.hi[1]);
            let row0 = self.row_slice(ty0);
            let row1 = if ty1 == ty0 { row0 } else { self.row_slice(ty1) };
            return Some(ImageRow { dy, row0, row1, fy });
        }
        let mut uv_y = (py - self.border[1]) * self.uv[3] / self.border[3];
        if !uv_y.is_finite() {
            return None;
        }
        if self.wrap == shader_consts::IMAGE_WRAP_EXTEND {
            uv_y = uv_y.clamp(-1.0, self.dim[1] as f32 + 1.0);
        } else if uv_y.abs() > 1_048_576.0 {
            uv_y -= self.period[1] * (uv_y / self.period[1]).floor();
        }
        if self.nearest_at_centres {
            let by = uv_y.floor() as i32;
            let ty = self.lo[1] + wrap_texel(by, self.dim[1], self.wrap);
            return Some(ImageRow {
                dy,
                row0: self.row_slice(ty),
                row1: None,
                fy: 0.0,
            });
        }
        let local_y = uv_y - 0.5;
        let base_y = local_y.floor();
        let fy = local_y - base_y;
        let by = base_y as i32;
        let ty0 = self.lo[1] + wrap_texel(by, self.dim[1], self.wrap);
        let ty1 = self.lo[1] + wrap_texel(by.saturating_add(1), self.dim[1], self.wrap);
        let row0 = self.row_slice(ty0);
        let row1 = if ty1 == ty0 { row0 } else { self.row_slice(ty1) };
        Some(ImageRow { dy, row0, row1, fy })
    }
}

impl<'p> ImageRow<'p> {
    #[inline]
    fn sample_texel(&self, prep: &PreparedImage<'p>, px: f32) -> [f32; 4] {
        if prep.wrap <= 1 {
            let uv_x = (px - prep.rect[0]) * prep.uv[2] / prep.rect[2];
            if !uv_x.is_finite() {
                return [0.0; 4];
            }
            if prep.nearest_at_centres {
                let tx = prep
                    .lo[0]
                    .saturating_add(uv_x.floor() as i32)
                    .clamp(prep.lo[0], prep.hi[0]);
                return prep.texel_from_row(self.row0, tx);
            }
            let local_x = uv_x - 0.5;
            let base_x = local_x.floor();
            let fx = local_x - base_x;
            let bx = prep.lo[0].saturating_add(base_x as i32);
            let tx0 = bx.clamp(prep.lo[0], prep.hi[0]);
            let tx1 = bx.saturating_add(1).clamp(prep.lo[0], prep.hi[0]);
            let top = mix4(
                prep.texel_from_row(self.row0, tx0),
                prep.texel_from_row(self.row0, tx1),
                fx,
            );
            let bottom = mix4(
                prep.texel_from_row(self.row1, tx0),
                prep.texel_from_row(self.row1, tx1),
                fx,
            );
            return mix4(top, bottom, self.fy);
        }
        let mut uv_x = (px - prep.border[0]) * prep.uv[2] / prep.border[2];
        if !uv_x.is_finite() {
            return [0.0; 4];
        }
        if prep.wrap == shader_consts::IMAGE_WRAP_EXTEND {
            uv_x = uv_x.clamp(-1.0, prep.dim[0] as f32 + 1.0);
        } else if uv_x.abs() > 1_048_576.0 {
            uv_x -= prep.period[0] * (uv_x / prep.period[0]).floor();
        }
        if prep.nearest_at_centres {
            let bx = uv_x.floor() as i32;
            let tx = prep.lo[0] + wrap_texel(bx, prep.dim[0], prep.wrap);
            return prep.texel_from_row(self.row0, tx);
        }
        let local_x = uv_x - 0.5;
        let base_x = local_x.floor();
        let fx = local_x - base_x;
        let bx = base_x as i32;
        let tx0 = prep.lo[0] + wrap_texel(bx, prep.dim[0], prep.wrap);
        let tx1 = prep.lo[0] + wrap_texel(bx.saturating_add(1), prep.dim[0], prep.wrap);
        let top = mix4(
            prep.texel_from_row(self.row0, tx0),
            prep.texel_from_row(self.row0, tx1),
            fx,
        );
        let bottom = mix4(
            prep.texel_from_row(self.row1, tx0),
            prep.texel_from_row(self.row1, tx1),
            fx,
        );
        mix4(top, bottom, self.fy)
    }

    /// Samples an interior pixel where box coverage is guaranteed `1.0` (skips `sd_rounded`).
    #[inline]
    pub(crate) fn sample_interior(
        &self,
        prep: &PreparedImage<'p>,
        px: f32,
    ) -> [f32; 4] {
        let c = self.sample_texel(prep, px);
        let c = if prep.invert && !prep.tinted {
            [(c[3] - c[0]).max(0.0), (c[3] - c[1]).max(0.0), (c[3] - c[2]).max(0.0), c[3]]
        } else {
            c
        };
        if prep.tinted {
            scale4(prep.fill, c[3])
        } else if prep.fill[3] == 1.0 {
            c
        } else {
            scale4(c, prep.fill[3])
        }
    }

    /// Samples a contiguous interior span `x0..x0 + out.len()` into `out`, returning the count
    /// of non-zero (`!= [0.0; 4]`) pixels written. Hoists mode/bounds checks for the common
    /// clamped bilinear sRGB untinted path while keeping exact bit-for-bit parity with
    /// [`Self::sample_interior`].
    #[inline]
    pub(crate) fn sample_interior_row(
        &self,
        prep: &PreparedImage<'p>,
        x0: u32,
        out: &mut [[f32; 4]],
    ) -> u64 {
        if prep.wrap <= 1
            && !prep.nearest_at_centres
            && !prep.linear
            && prep.gamut == 0
            && !prep.tinted
            && !prep.invert
            && prep.lo[0] >= 0
            && (prep.hi[0] as u32) < prep.page_width
            && let (Some(r0), Some(r1)) = (self.row0, self.row1)
        {
            let (r0, r1) = (r0.as_chunks::<4>().0, r1.as_chunks::<4>().0);
            let end_px = (prep.hi[0] as usize).saturating_add(1);
            if r0.len() >= end_px && r1.len() >= end_px {
                let (rect_x, uv_w, rect_w) = (prep.rect[0], prep.uv[2], prep.rect[2]);
                let (lo, hi) = (prep.lo[0], prep.hi[0]);
                let (fy, alpha, pm, tables) = (self.fy, prep.fill[3], prep.premultiplied, prep.tables);
                let mut non_zero = 0u64;
                for (k, dst) in out.iter_mut().enumerate() {
                    let px = (x0 + k as u32) as f32 + 0.5;
                    let uv_x = (px - rect_x) * uv_w / rect_w;
                    if !uv_x.is_finite() {
                        *dst = [0.0; 4];
                        continue;
                    }
                    let local_x = uv_x - 0.5;
                    let base_x = local_x.floor();
                    let fx = local_x - base_x;
                    let bx = lo.saturating_add(base_x as i32);
                    let tx0 = bx.clamp(lo, hi) as usize;
                    let tx1 = bx.saturating_add(1).clamp(lo, hi) as usize;
                    let (c00, c10, c01, c11) = (r0[tx0], r0[tx1], r1[tx0], r1[tx1]);
                    let c = if (c00[3] & c10[3] & c01[3] & c11[3]) == 255 {
                        let dec = |b: [u8; 4]| {
                            [b[0] as f32 / 255.0, b[1] as f32 / 255.0, b[2] as f32 / 255.0, 1.0]
                        };
                        mix4(mix4(dec(c00), dec(c10), fx), mix4(dec(c01), dec(c11), fx), fy)
                    } else {
                        let top = mix4(
                            decode_texel_bytes(c00, pm, 0, tables),
                            decode_texel_bytes(c10, pm, 0, tables),
                            fx,
                        );
                        let bottom = mix4(
                            decode_texel_bytes(c01, pm, 0, tables),
                            decode_texel_bytes(c11, pm, 0, tables),
                            fx,
                        );
                        mix4(top, bottom, fy)
                    };
                    let c = if alpha == 1.0 { c } else { scale4(c, alpha) };
                    non_zero += u64::from(c != [0.0; 4]);
                    *dst = c;
                }
                return non_zero;
            }
        }
        let mut non_zero = 0u64;
        for (k, dst) in out.iter_mut().enumerate() {
            let c = self.sample_interior(prep, (x0 + k as u32) as f32 + 0.5);
            non_zero += u64::from(c != [0.0; 4]);
            *dst = c;
        }
        non_zero
    }

    /// Samples an edge/corner pixel with exact `sd_rounded` coverage.
    #[inline]
    pub(crate) fn sample_edge(
        &self,
        prep: &PreparedImage<'p>,
        px: f32,
    ) -> [f32; 4] {
        let d = sd_rounded(
            [px - prep.rect[0] - prep.half[0], self.dy],
            prep.half,
            prep.radii,
        );
        let cov = clamp01(0.5 - d);
        if cov == 0.0 && prep.fill_finite {
            return [0.0; 4];
        }
        let c = self.sample_texel(prep, px);
        let c = if prep.invert && !prep.tinted {
            [(c[3] - c[0]).max(0.0), (c[3] - c[1]).max(0.0), (c[3] - c[2]).max(0.0), c[3]]
        } else {
            c
        };
        if prep.tinted {
            scale4(prep.fill, c[3] * cov)
        } else {
            scale4(c, prep.fill[3] * cov)
        }
    }
}

/// Conservative corner radii for `Solid` interior detection: zero radii stay zero (100% interior
/// on unrounded integer rects); non-zero radii gain a tiny outward safety margin and mirror
/// continuous-corner extent vertically per side so odd-height asymmetric midpoint rows never
/// misclassify an AA edge pixel.
#[inline]
fn conservative_solid_radii(radii: [f32; 4]) -> [f32; 4] {
    if radii == [0.0; 4] {
        return [0.0; 4];
    }
    let mut padded = radii.map(|r| {
        if r > 0.0 {
            r + ROUNDED_SOLID_PAD
        } else if r < 0.0 {
            r - ROUNDED_SOLID_PAD
        } else {
            0.0
        }
    });
    if padded[0] < 0.0 || padded[3] < 0.0 {
        let left = padded[0].min(padded[3]);
        padded[0] = left;
        padded[3] = left;
    }
    if padded[1] < 0.0 || padded[2] < 0.0 {
        let right = padded[1].min(padded[2]);
        padded[1] = right;
        padded[2] = right;
    }
    padded
}

/// Returns `true` when every pixel in `src` has opaque alpha (`255`).
///
/// Operates strictly on the active tile span (`<= TILE_W` pixels already loaded for blitting),
/// never scanning an atlas page.
#[inline]
pub(crate) fn is_span_opaque(src: &[[u8; 4]]) -> bool {
    src.iter().fold(0xffu8, |acc, px| acc & px[3]) == 0xff
}

/// Copies a verified-opaque RGBA8 span into a BGRA8 destination span in one tight swizzle loop.
#[inline]
pub(crate) fn swizzle_opaque_rgba_to_bgra(
    dst: &mut [[u8; 4]],
    src: &[[u8; 4]],
) {
    for (d, s) in dst.iter_mut().zip(src.iter()) {
        *d = [s[2], s[1], s[0], 255];
    }
}

#[cfg(test)]
#[path = "image_sample_tests.rs"]
mod tests;
