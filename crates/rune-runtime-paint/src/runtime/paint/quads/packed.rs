//! Packing and replay of cached glyph instances.

use super::{CachedQuads, QuadMeta};
use crate::render::{Instance, KIND_GLYPH, Kind};
use crate::runtime::HashMap;
use crate::runtime::paint::keep::cycle::CyclePaint;

/// Per-glyph `(fill, coverage)` style deduplicated per entry (`base_style` inline on `Entry`,
/// additional styles in `extra_styles`), compared by raw `f32::to_bits` for bit-exact parity.
#[derive(Clone, Copy, Default)]
#[doc(hidden)] pub struct QuadStyle {
    #[doc(hidden)] pub fill: [f32; 4],
    coverage: f32,
}

const _: () = assert!(size_of::<QuadStyle>() == 20);

impl QuadStyle {
    #[inline]
    fn of(i: &Instance) -> Self {
        Self {
            fill: i.fill,
            coverage: i.params[3],
        }
    }
    #[inline]
    fn bits(self) -> ([u32; 4], u32) {
        (self.fill.map(f32::to_bits), self.coverage.to_bits())
    }
}

/// Low 14 bits of `GlyphQuad::meta`: `0` = `base_style`, `1..=16383` = `extra_styles[i - 1]`.
const STYLE_IDX_MASK: u16 = 0x3FFF;
#[doc(hidden)] pub const MAX_EXTRA_STYLES: usize = STYLE_IDX_MASK as usize;
const META_LCD_BIT: u16 = 1 << 14;
const META_EXTRA_UV_BIT: u16 = 1 << 15;
const STYLE_MAP_THRESHOLD: usize = 8;

/// Compact cached rasterized glyph quad (24 B vs 128 B `Instance`). Omitted `Instance` fields
/// are constant for atlas glyphs (`radii[1..] == 0`, `border == 0`, `params[0] == 0`,
/// `kind() == Some(Kind::Glyph)`), hoisted per entry (`base_style`, `extra_styles`, `extra_uvs`),
/// or overwritten on emit (`clip`, `fade`).
#[derive(Clone, Copy)]
#[repr(C)]
#[doc(hidden)] pub struct GlyphQuad {
    #[doc(hidden)] pub rect: [f32; 4],      // 16 B
    uv_or_idx: [u16; 2], // 4 B: integer (u0, v0) OR u32 index into extra_uvs
    #[doc(hidden)] pub page: u16,           // 2 B
    meta: u16,           // 2 B: bits 0..14 = style_idx, bit 14 = lcd, bit 15 = has_extra_uv
}

const _: () = assert!(size_of::<GlyphQuad>() == 24);

/// Returns `Some([u0, v0])` iff `uv` round-trips bit-identically as `[u0 as f32, v0 as f32, 0.0, 0.0]`.
#[inline]
fn pack_inline_uv(uv: [f32; 4]) -> Option<[u16; 2]> {
    let (u, v, lim) = (uv[0], uv[1], u16::MAX as f32);
    if uv[2].to_bits() != 0
        || uv[3].to_bits() != 0
        || !(0.0..=lim).contains(&u)
        || !(0.0..=lim).contains(&v)
    {
        return None;
    }
    let (iu, iv) = (u as u16, v as u16);
    let ok = (iu as f32).to_bits() == u.to_bits() && (iv as f32).to_bits() == v.to_bits();
    ok.then_some([iu, iv])
}

impl GlyphQuad {
    #[inline]
    fn pack(inst: &Instance, style_idx: u16, uv_or_idx: [u16; 2], extra_uv: bool) -> Self {
        let (page, lcd) = (inst.params[2] as u16, inst.radii[0] != 0.0);
        debug_assert!(style_idx <= STYLE_IDX_MASK);
        let want_radii = [lcd as u8 as f32, 0.0, 0.0, 0.0].map(f32::to_bits);
        debug_assert_eq!(inst.radii.map(f32::to_bits), want_radii);
        debug_assert_eq!(inst.border.map(f32::to_bits), [0u32; 4]);
        debug_assert_eq!(inst.params[0].to_bits(), 0);
        debug_assert_eq!(inst.kind(), Some(Kind::Glyph));
        debug_assert_eq!(inst.params[2].to_bits(), (page as f32).to_bits());
        let flags =
            if lcd { META_LCD_BIT } else { 0 } | if extra_uv { META_EXTRA_UV_BIT } else { 0 };
        Self {
            rect: inst.rect,
            uv_or_idx,
            page,
            meta: style_idx | flags,
        }
    }
}

#[inline(always)]
fn stamp_uniform_glyph(mut inst: Instance, q: GlyphQuad, dx: f32, dy: f32) -> Instance {
    let [u, v] = q.uv_or_idx;
    inst.rect = [(q.rect[0] + dx) + 0.0, (q.rect[1] + dy) + 0.0, q.rect[2], q.rect[3]];
    inst.radii[0] = ((q.meta & META_LCD_BIT) != 0) as u8 as f32;
    inst.params[2] = q.page as f32;
    inst.uv[0] = u as f32;
    inst.uv[1] = v as f32;
    inst
}

impl CachedQuads<'_> {
    #[inline]
    fn uniform_template(&self, clip: [f32; 4], fade: [u32; 4], kind_param: f32) -> Instance {
        Instance {
            rect: [0.0; 4],
            radii: [0.0; 4],
            fill: self.base_style.fill,
            border: [0.0; 4],
            params: [0.0, kind_param, 0.0, self.base_style.coverage],
            uv: [0.0; 4],
            clip,
            fade,
        }
    }

    #[inline]
    fn to_inst_kind(&self, q: GlyphQuad, dx: f32, dy: f32, clip: [f32; 4], fade: [u32; 4], kind_param: f32) -> Instance {
        let mut rect = q.rect;
        rect[0] = (rect[0] + dx) + 0.0;
        rect[1] = (rect[1] + dy) + 0.0;
        let sidx = (q.meta & STYLE_IDX_MASK) as usize;
        let style = if sidx == 0 { self.base_style } else { self.extra_styles[sidx - 1] };
        let lcd = (q.meta & META_LCD_BIT) != 0;
        let [u, v] = q.uv_or_idx;
        let uv = if (q.meta & META_EXTRA_UV_BIT) == 0 {
            [u as f32, v as f32, 0.0, 0.0]
        } else {
            self.extra_uvs[(u32::from(u) | (u32::from(v) << 16)) as usize]
        };
        Instance {
            rect,
            radii: [lcd as u8 as f32, 0.0, 0.0, 0.0],
            fill: style.fill,
            border: [0.0; 4],
            params: [0.0, kind_param, q.page as f32, style.coverage],
            uv,
            clip,
            fade,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn to_inst(&self, q: GlyphQuad, dx: f32, dy: f32, clip: [f32; 4], fade: [u32; 4]) -> Instance {
        self.to_inst_kind(q, dx, dy, clip, fade, KIND_GLYPH)
    }

    /// Appends the cached piece's visible instances translated by `self.delta` under `clip` and
    /// `packed_fade`, returning the number of emitted glyphs.
    #[inline]
    #[doc(hidden)] pub fn emit_into(&self, out: &mut Vec<Instance>, cycles: &mut CyclePaint, clip: [f32; 4], packed_fade: [u32; 4]) -> usize {
        self.emit_into_culled(out, cycles, clip, clip, packed_fade, KIND_GLYPH)
    }

    /// Like [`Self::emit_into`], culling against `cull_clip` while stamping `Instance::clip` with
    /// `clip` (e.g. `NO_CLIP` inside a spatial scope clipped by `SpatialNode::clip`) and
    /// `Instance::params[1]` with `kind_param`.
    #[doc(hidden)] pub fn emit_into_culled(&self, out: &mut Vec<Instance>, cycles: &mut CyclePaint, clip: [f32; 4], cull_clip: [f32; 4], packed_fade: [u32; 4], kind_param: f32) -> usize {
        let [dx, dy] = self.delta;
        let all_within = |c: [f32; 4]| {
            self.cull[2] + dx <= c[2] && self.cull[0] + dx >= c[0] && self.cull[3] + dy <= c[3] && self.cull[1] + dy >= c[1]
        };
        if cycles.open.is_none() {
            if cull_clip[2] < cull_clip[0] || cull_clip[3] < cull_clip[1] {
                return 0;
            }
            let uniform = self.extra_styles.is_empty() && self.extra_uvs.is_empty();
            if all_within(cull_clip) {
                // `slice::Iter::map` implements `TrustedLen` + `ExactSizeIterator`, so
                // `Vec::extend` reserves once and writes directly into `out.spare_capacity_mut()`
                // with zero per-glyph capacity checks and zero `unsafe`.
                if uniform {
                    let base = self.uniform_template(clip, packed_fade, kind_param);
                    out.extend(self.instances.iter().map(|&q| stamp_uniform_glyph(base, q, dx, dy)));
                } else {
                    out.extend(self.instances.iter().map(|&q| self.to_inst_kind(q, dx, dy, clip, packed_fade, kind_param)));
                }
                return self.instances.len();
            }
            let before = out.len();
            out.reserve(self.instances.len());
            if uniform {
                let base = self.uniform_template(clip, packed_fade, kind_param);
                for &q in self.instances {
                    let (x0, y0) = (q.rect[0] + dx, q.rect[1] + dy);
                    let (x1, y1) = (x0 + q.rect[2], y0 + q.rect[3]);
                    if !(y0 > cull_clip[3] || y1 < cull_clip[1] || x0 > cull_clip[2] || x1 < cull_clip[0]) {
                        out.push(stamp_uniform_glyph(base, q, dx, dy));
                    }
                }
            } else {
                for &q in self.instances {
                    let (x0, y0) = (q.rect[0] + dx, q.rect[1] + dy);
                    let (x1, y1) = (x0 + q.rect[2], y0 + q.rect[3]);
                    if !(y0 > cull_clip[3] || y1 < cull_clip[1] || x0 > cull_clip[2] || x1 < cull_clip[0]) {
                        out.push(self.to_inst_kind(q, dx, dy, clip, packed_fade, kind_param));
                    }
                }
            }
            return out.len() - before;
        }
        let counter_cull = cycles
            .open_counter_outer_clip(self.instances.len())
            .map(|outer| [outer[0], clip[1], outer[2], clip[3]]);
        let cull_clip = counter_cull.unwrap_or(cull_clip);
        let outer_culled = counter_cull.is_some();
        if all_within(cull_clip) {
            out.reserve(self.instances.len());
            for &q in self.instances {
                let inst = self.to_inst_kind(q, dx, dy, clip, packed_fade, kind_param);
                let [x0, y0, w, h] = inst.rect;
                cycles.glyph_with([x0, y0, x0 + w, y0 + h], true, outer_culled);
                out.push(inst);
            }
            return self.instances.len();
        }
        let before = out.len();
        for &q in self.instances {
            let (x0, y0) = (q.rect[0] + dx, q.rect[1] + dy);
            let (x1, y1) = (x0 + q.rect[2], y0 + q.rect[3]);
            let clipped = y0 > cull_clip[3] || y1 < cull_clip[1] || x0 > cull_clip[2] || x1 < cull_clip[0];
            cycles.glyph_with([x0, y0, x1, y1], !clipped, outer_culled);
            if !clipped {
                out.push(self.to_inst_kind(q, dx, dy, clip, packed_fade, kind_param));
            }
        }
        out.len() - before
    }
}

#[doc(hidden)] pub type StyleMap = HashMap<([u32; 4], u32), u16>;

/// Quantized glide phase bucket and whole-pixel floor carry for `TextQuads` reuse across
/// `Emit::Atlas` subpixel glides (`GLIDE_PHASES = 4`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct GlideKey {
    #[doc(hidden)] pub phase: u8,
    #[doc(hidden)] pub carry: [i8; 2],
}

impl GlideKey {
    #[doc(hidden)] pub const REST: Self = Self {
        phase: 0,
        carry: [0, 0],
    };
}

/// Upper bound on `GlideKey::phase` values (`0..GLIDE_PHASE_SLOTS`).
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[doc(hidden)] pub const GLIDE_PHASE_SLOTS: u8 =
    crate::text::GLIDE_PHASES * crate::text::GLIDE_PHASES;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[doc(hidden)] pub const GLIDE_PHASE_SLOTS: u8 = 25;

/// Quantizes an `Emit::Atlas` subpixel glide (device px) into its `GLIDE_PHASES` phase bucket
/// and whole-pixel carry, matching `rune_text::atlas::glyph_emit::place`. Returns `None` on
/// non-finite or out-of-range inputs.
#[inline]
#[doc(hidden)] pub fn quantize_glide(glide: [f32; 2]) -> Option<GlideKey> {
    if !glide[0].is_finite() || !glide[1].is_finite() {
        return None;
    }
    let n = crate::text::GLIDE_PHASES as f32;
    let (qx_f, qy_f) = ((glide[0] * n).round(), (glide[1] * n).round());
    if qx_f.abs() > 64.0 || qy_f.abs() > 64.0 {
        return None;
    }
    let (qx, qy) = (qx_f as i32, qy_f as i32);
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        let steps = i32::from(crate::text::GLIDE_PHASES);
        let (cx, cy) = (qx.div_euclid(steps) as i8, qy.div_euclid(steps) as i8);
        let (px, py) = (qx.rem_euclid(steps) as u8, qy.rem_euclid(steps) as u8);
        Some(GlideKey {
            phase: (py << 2) | px,
            carry: [cx, cy],
        })
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        // Browser `platform_face` glyphs ignore `glide`, so keep `carry == [0, 0]` and key
        // directly on `q ∈ -2..=2` (5 buckets per axis, 0 for rest).
        let map_q = |q: i32| match q {
            0 => Some(0u8),
            1 => Some(1),
            2 => Some(2),
            -1 => Some(3),
            -2 => Some(4),
            _ => None,
        };
        Some(GlideKey {
            phase: map_q(qy)? * 5 + map_q(qx)?,
            carry: [0, 0],
        })
    }
}

/// Half of `f32::EPSILON` (`2^-24`), bounding `0.5 * ULP(v) <= |v| * 2^-24` for normal `f32`.
const HALF_F32_EPS: f64 = (f32::EPSILON as f64) * 0.5;
/// Pen coordinate ceiling for exact `min_half_dist` analysis (`32_768 * 256 = 2^23`, keeping
/// `x * 256.0` exact in `f32`'s 24-bit significand and `q0 * 256` far from `i64` overflow).
const MAX_PEN_COORD: f32 = 32_768.0;

#[inline]
fn shrink_side<T>(v: &mut Vec<T>) {
    if v.is_empty() {
        if v.capacity() > 16 {
            *v = Vec::new();
        }
    } else if v.capacity() > v.len().saturating_mul(2).max(16) {
        v.shrink_to(v.len().max(8));
    }
}

fn intern_style(
    style: QuadStyle,
    bits: ([u32; 4], u32),
    extra: &mut Vec<QuadStyle>,
    map: &mut StyleMap,
    map_active: &mut bool,
) -> Option<u16> {
    if let Some(idx) = if *map_active {
        map.get(&bits).copied()
    } else {
        extra
            .iter()
            .position(|s| s.bits() == bits)
            .map(|p| (p + 1) as u16)
    } {
        return Some(idx);
    }
    if extra.len() >= MAX_EXTRA_STYLES {
        return None;
    }
    extra.push(style);
    let idx = extra.len() as u16;
    if *map_active {
        map.insert(bits, idx);
    } else if extra.len() >= STYLE_MAP_THRESHOLD {
        map.clear();
        map.reserve(extra.len());
        for (i, s) in extra.iter().enumerate() {
            map.insert(s.bits(), (i + 1) as u16);
        }
        *map_active = true;
    }
    Some(idx)
}

/// Packs `src` into 24 B `GlyphQuad`s and copies `src_pages`, reusing `insts`, `pages`, `styles`,
/// `uvs`, and `style_map` storage in place. Returns `None` if `src` exceeds 16,383 extra styles or
/// `u32::MAX` UVs.
#[doc(hidden)] pub fn fill_bufs(
    insts: &mut Vec<GlyphQuad>,
    pages: &mut Vec<(u16, u32)>,
    styles: &mut Vec<QuadStyle>,
    uvs: &mut Vec<[f32; 4]>,
    style_map: &mut StyleMap,
    src: &[Instance],
    src_pages: &[(u16, u32)],
) -> Option<QuadStyle> {
    insts.clear();
    pages.clear();
    styles.clear();
    uvs.clear();
    if insts.capacity() > src.len().saturating_mul(4).max(64) {
        insts.shrink_to(src.len().saturating_mul(2).max(16));
    }
    if pages.capacity() > src_pages.len().saturating_mul(4).max(16) {
        pages.shrink_to(src_pages.len().saturating_mul(2).max(8));
    }
    let Some(first) = src.first() else {
        shrink_side(styles);
        shrink_side(uvs);
        pages.extend_from_slice(src_pages);
        return Some(QuadStyle::default());
    };

    let base_style = QuadStyle::of(first);
    let base_bits = base_style.bits();
    let (mut last_bits, mut last_idx) = (base_bits, 0u16);
    let mut map_active = false;

    insts.reserve(src.len());
    for inst in src {
        let style = QuadStyle::of(inst);
        let bits = style.bits();
        let style_idx = if bits == last_bits {
            last_idx
        } else if bits == base_bits {
            (last_bits, last_idx) = (base_bits, 0);
            0
        } else {
            let Some(idx) = intern_style(style, bits, styles, style_map, &mut map_active) else {
                insts.clear();
                styles.clear();
                uvs.clear();
                if map_active {
                    style_map.clear();
                }
                return None;
            };
            (last_bits, last_idx) = (bits, idx);
            idx
        };
        let (uv_or_idx, extra_uv) = match pack_inline_uv(inst.uv) {
            Some(uv) => (uv, false),
            None => {
                let Ok(idx) = u32::try_from(uvs.len()) else {
                    insts.clear();
                    styles.clear();
                    uvs.clear();
                    if map_active {
                        style_map.clear();
                    }
                    return None;
                };
                uvs.push(inst.uv);
                ([idx as u16, (idx >> 16) as u16], true)
            }
        };
        insts.push(GlyphQuad::pack(inst, style_idx, uv_or_idx, extra_uv));
    }
    if map_active {
        style_map.clear();
    }
    shrink_side(styles);
    shrink_side(uvs);
    pages.extend_from_slice(src_pages);
    Some(base_style)
}

/// Whether `text`'s active smoothing pipeline places glyphs on Skia/DirectWrite/Windfoil quarter-px
/// pens (`Some(true)`), CoreGraphics `quantisation_steps(ppem)` (`Some(false)`), or an unknown
/// future mode (`None`, failing closed to the exact dyadic check).
#[inline]
#[doc(hidden)] pub fn quarter_pens_mode(
    text: &mut crate::text::TextSystem,
) -> Option<bool> {
    use crate::text::FontSmoothing;
    match text.smoothing {
        FontSmoothing::Windfoil
        | FontSmoothing::WindfoilChromium
        | FontSmoothing::Slug
        | FontSmoothing::HintedGpu
        | FontSmoothing::Hinted
        | FontSmoothing::WindfoilRgb => Some(true),
        FontSmoothing::DirectWrite | FontSmoothing::ClearType => Some(text.direct_write()),
        FontSmoothing::On | FontSmoothing::Off => Some(false),
        _ => None,
    }
}

/// Ceiling division `ceil(a / b)` for positive `b` (avoids unstable signed `i64::div_ceil`).
#[inline]
const fn div_ceil_i64(a: i64, b: i64) -> i64 {
    let d = a / b;
    let r = a % b;
    if r > 0 { d + 1 } else { d }
}

/// CoreGraphics horizontal subpixel step count, matching `rune_text`'s `quantisation_steps(ppem)`.
#[inline]
fn coretext_quantisation_steps(ppem: f32) -> f32 {
    if ppem > 0.0 {
        (1.0 + (100.0 / 3.0 / ppem).floor()).min(5.0)
    } else {
        5.0
    }
}

/// Device-pixel clearance of `sum` (`origin_y + baseline`) from the nearest `.5` rounding
/// boundary, net of `sum`'s `f32` addition rounding error (leaving only the `|d|` term for lookup).
#[inline]
fn y_half_dist(sum: f32) -> f64 {
    if !sum.is_finite() || sum.abs() > MAX_PEN_COORD {
        return 0.0;
    }
    let sf = f64::from(sum);
    let dist = 0.5 - (sf - sf.round()).abs();
    let ulp_old = (sf.abs() * 2.0 + 1.0) * HALF_F32_EPS;
    (dist - ulp_old).max(0.0)
}

/// Device-pixel clearance of `((origin_x + rel) + gx)` from the nearest phase/pixel discontinuity
/// of `rune_text`'s `place()` (4-phase Skia/Windfoil, CoreGraphics `quantisation_steps`, and on
/// `wasm32` also `push_platform_glyph`'s `(x * 4.0).round()`), net of `old` `f32` addition error.
#[inline]
fn x_half_dist(origin_x: f32, rel: f32, gx: f32, ppem: f32, quarter_pens: bool) -> f64 {
    let t = origin_x + rel;
    let x = t + gx;
    if !t.is_finite() || !x.is_finite() || t.abs() > MAX_PEN_COORD || x.abs() > MAX_PEN_COORD {
        return 0.0;
    }
    let dist = if quarter_pens {
        // `windows::glyph_x(x)`: `(((x * 256).round() / 256 + 0.125) * 4).floor()` jumps at
        // `x = (64*m + 31.5) / 256`, i.e. `x * 4 + 0.5 / 64 = m + 0.5`.
        let u = f64::from(x) * 4.0 + (0.5 / 64.0);
        (0.5 - (u - u.round()).abs()) * 0.25
    } else {
        // `coretext_match::glyph_x(x, ppem)`: `q = ((x * 256).round() / 256 * steps).floor()`.
        let steps = coretext_quantisation_steps(ppem);
        let s = steps as i64;
        let n0 = (x * 256.0).round();
        let q0 = ((n0 / 256.0) * steps).floor() as i64;
        let n_lo = div_ceil_i64(q0 * 256, s);
        let n_hi_plus_1 = div_ceil_i64((q0 + 1) * 256, s);
        // Guard `s ∈ {3, 5}` non-integer boundaries where `|n * s| >= 2^24` rounds in `f32`.
        let n_lo_safe = if (s == 3 || s == 5) && q0.rem_euclid(s) != 0 {
            n_lo + 1
        } else {
            n_lo
        };
        let n_hi_safe = if (s == 3 || s == 5) && (q0 + 1).rem_euclid(s) != 0 {
            n_hi_plus_1 - 1
        } else {
            n_hi_plus_1
        };
        let x256 = f64::from(x) * 256.0;
        let lo_d = x256 - (n_lo_safe as f64 - 0.5);
        let hi_d = (n_hi_safe as f64 - 0.5) - x256;
        lo_d.min(hi_d).max(0.0) / 256.0
    };
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    let dist = {
        // Browser `platform_face` glyphs place via `(at[0] * 4.0).round()`.
        let up = f64::from(x) * 4.0;
        dist.min((0.5 - (up - up.round()).abs()) * 0.25)
    };
    let ulp_old = (f64::from(t.abs()) * 2.0 + f64::from(x.abs()) * 2.0 + 2.0) * HALF_F32_EPS;
    (dist - ulp_old).max(0.0)
}

/// Computes `(lead, min_half_dist, dyadic_pens)` across visual lines `lo..hi` of `layout` at
/// `origin`:
/// - `lead`: minimum `[x, y]` origin needed to keep every glyph pen in `lo..hi` non-negative;
/// - `min_half_dist`: minimum `[x, y]` device-pixel clearance from any subpixel or half-integer
///   rounding boundary (or `[0.0, 0.0]` when `tk != 1.0`, `raster != 1.0`, `quarter_pens` is
///   unknown, or no visible glyphs exist);
/// - `dyadic_pens`: whether every emitted pen on `[x, y]` sits strictly on the exact `1/256`
///   dyadic grid within safe magnitude so exact `1/256`-grid integer shifts have zero `f32`
///   addition rounding even if a pen lands on `.5`.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn band_pen_metrics(
    layout: &crate::text::BrokenParagraph,
    (lo, hi): (usize, usize),
    origin: [f32; 2],
    tk: f32,
    raster: f32,
    quarter_pens: Option<bool>,
) -> ([f32; 2], [f32; 2], [bool; 2]) {
    band_pen_metrics_in_x(layout, (lo, hi), origin, tk, raster, quarter_pens, None)
}

/// Like `band_pen_metrics`, skipping `x_half_dist` and pen-metric updates for glyphs whose
/// horizontal pen falls outside `x_band` expanded by a conservative apron while still advancing
/// `rel += g.advance` sequentially.
#[doc(hidden)] pub fn band_pen_metrics_in_x(
    layout: &crate::text::BrokenParagraph,
    (lo, hi): (usize, usize),
    origin: [f32; 2],
    tk: f32,
    raster: f32,
    quarter_pens: Option<bool>,
    x_band: Option<&std::ops::Range<f32>>,
) -> ([f32; 2], [f32; 2], [bool; 2]) {
    let (mut min_x, mut min_y) = (0.0f32, 0.0f32);
    let track_dist = tk == 1.0 && raster == 1.0 && quarter_pens.is_some();
    let quarters = quarter_pens.unwrap_or(false);
    let (mut dist_x, mut dist_y) = (f64::INFINITY, f64::INFINITY);
    let (mut dyadic_x, mut dyadic_y) = (track_dist, track_dist);
    let mut any_glyph = false;
    let x_band = x_band.filter(|xb| !xb.start.is_nan() && !xb.end.is_nan());
    for li in lo..hi {
        let Some(line) = layout.get(li) else {
            continue;
        };
        for item in line.items() {
            let crate::text::PositionedItem::GlyphRun(gr) = item else {
                continue;
            };
            let ppem = gr.run().font_size();
            if crate::text::is_hidden_size(ppem) {
                continue;
            }
            let shift_x = gr.mono_shift_px();
            let base = gr.baseline();
            min_y = min_y.min(base - 0.5);
            let mut run_has_glyph = false;
            let mut rel = gr.offset();
            let baseline = (origin[1] + base).round();
            let ct_steps = if quarters {
                0.0
            } else {
                coretext_quantisation_steps(ppem)
            };
            if dyadic_x && ct_steps >= 5.0 {
                dyadic_x = false;
            }
            let max_dx_pen = if ct_steps == 3.0 { 4_096.0 } else { 16_384.0 };
            // 16.0 px covers the maximum quantized glide offset (64 / GLIDE_PHASES).
            let x_limits =
                x_band.and_then(|xb| crate::text::certified_run_x_limits(&gr, raster, 16.0, xb));
            for g in gr.glyphs() {
                let gx = g.x + shift_x;
                if let Some((xb_lo, xb_hi)) = x_limits {
                    let px = if raster == 1.0 {
                        origin[0] + rel + gx
                    } else {
                        origin[0] + (rel + gx) * raster
                    };
                    if px < xb_lo || px > xb_hi {
                        rel += g.advance;
                        continue;
                    }
                }
                min_x = min_x.min(rel + gx);
                min_y = min_y.min(base + g.y - 0.5);
                if track_dist {
                    run_has_glyph = true;
                    any_glyph = true;
                    if dist_x > 0.0 {
                        dist_x = dist_x.min(x_half_dist(origin[0], rel, gx, ppem, quarters));
                    }
                    if dyadic_x
                        && ((rel * 256.0).fract() != 0.0
                            || (gx * 256.0).fract() != 0.0
                            || rel.abs() >= max_dx_pen
                            || gx.abs() >= max_dx_pen)
                    {
                        dyadic_x = false;
                    }
                    if g.y != 0.0 && g.y.fract() != 0.0 {
                        if dist_y > 0.0 {
                            dist_y = dist_y.min(y_half_dist(baseline + g.y));
                        }
                        if dyadic_y && ((g.y * 256.0).fract() != 0.0 || g.y.abs() >= 16_384.0) {
                            dyadic_y = false;
                        }
                    }
                }
                rel += g.advance;
            }
            if track_dist && run_has_glyph {
                if dist_y > 0.0 {
                    dist_y = dist_y.min(y_half_dist(origin[1] + base));
                }
                if dyadic_y && ((base * 256.0).fract() != 0.0 || base.abs() >= 16_384.0) {
                    dyadic_y = false;
                }
            }
        }
    }
    let lead = [
        if min_x < 0.0 {
            -min_x + 1.0 / 256.0
        } else {
            0.0
        },
        (-min_y).max(0.0),
    ];
    let min_half_dist = if track_dist && any_glyph && dist_x.is_finite() && dist_y.is_finite() {
        [dist_x as f32, dist_y as f32]
    } else {
        [0.0, 0.0]
    };
    let dyadic_pens = [dyadic_x && any_glyph, dyadic_y && any_glyph];
    (lead, min_half_dist, dyadic_pens)
}

#[derive(Clone, Copy)]
enum AxisDelta {
    /// Proven strictly clear of every rounding/subpixel boundary via `min_half_dist`.
    Proven(f32),
    /// Exact `1/256`-grid integer shift across dyadic pens where a `.5` tie may still flip across
    /// `0.0`, so `translation_delta` enforces the full zero-crossing bearing guard.
    Dyadic(f32),
}

#[inline]
fn valid_axis_delta(
    old: f32,
    new: f32,
    min_half_dist: f32,
    dyadic_pens: bool,
) -> Option<AxisDelta> {
    const MAX_COORD: f32 = 16_384.0;
    const MIN_GUARD: f64 = 1e-6;
    if !old.is_finite() || !new.is_finite() || old.abs() >= MAX_COORD || new.abs() >= MAX_COORD {
        return None;
    }
    let diff = f64::from(new) - f64::from(old);
    if min_half_dist > 0.0 {
        let d = diff.round();
        if !(d == 0.0 && old == 0.0 && new == 0.0) {
            let eps = (diff - d).abs();
            // Guard against `new` ULP growth (`<= 2 * |d| * 2^-24 = |d| * f32::EPSILON`) plus
            // `f64 -> f32` rounding of `min_half_dist`.
            let ulp_guard = d.abs() * f64::from(f32::EPSILON) + MIN_GUARD;
            if eps + ulp_guard < f64::from(min_half_dist) {
                let d_f32 = if d == 0.0 { 0.0 } else { d as f32 };
                return Some(AxisDelta::Proven(d_f32));
            }
        }
    }
    // Exact dyadic fallback only when every pen AND both endpoints sit on the `1/256` grid with
    // zero precision loss in `new - old` (so crossing `f32` ULP boundaries introduces 0 error).
    if dyadic_pens {
        let d_raw = new - old;
        let ok = d_raw.is_finite()
            && d_raw != 0.0
            && d_raw == d_raw.trunc()
            && old + d_raw == new
            && diff == f64::from(d_raw)
            && (old * 256.0).fract() == 0.0
            && (new * 256.0).fract() == 0.0;
        if ok {
            return Some(AxisDelta::Dyadic(d_raw));
        }
    }
    None
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn valid_axis_delta_for_test(
    old: f32,
    new: f32,
    min_half_dist: f32,
    dyadic_pens: bool,
) -> Option<f32> {
    valid_axis_delta(old, new, min_half_dist, dyadic_pens).map(|d| match d {
        AxisDelta::Proven(v) | AxisDelta::Dyadic(v) => v,
    })
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn x_half_dist_for_test(
    origin_x: f32,
    rel: f32,
    gx: f32,
    ppem: f32,
    quarter_pens: bool,
) -> f64 {
    x_half_dist(origin_x, rel, gx, ppem, quarter_pens)
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn y_half_dist_for_test(sum: f32) -> f64 {
    y_half_dist(sum)
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn translation_delta(
    meta: &QuadMeta,
    entry_carry: [i8; 2],
    instances: &[GlyphQuad],
    origin: [f32; 2],
    carry: [i8; 2],
    clip: [f32; 4],
    tk: f32,
    raster: f32,
) -> Option<[f32; 2]> {
    let dc = [
        f32::from(i16::from(carry[0]) - i16::from(entry_carry[0])),
        f32::from(i16::from(carry[1]) - i16::from(entry_carry[1])),
    ];
    let same_x = origin[0].to_bits() == meta.origin[0].to_bits();
    let same_y = origin[1].to_bits() == meta.origin[1].to_bits();
    if same_x && same_y && dc == [0.0, 0.0] {
        return Some([0.0, 0.0]);
    }
    if instances.is_empty() || tk != 1.0 || raster != 1.0 {
        return None;
    }
    let m = meta.margin;
    let dx = if same_x {
        dc[0]
    } else {
        match valid_axis_delta(
            meta.origin[0],
            origin[0],
            meta.min_half_dist[0],
            meta.dyadic_pens[0],
        )? {
            AxisDelta::Proven(d) => d + dc[0],
            AxisDelta::Dyadic(d) => {
                let ltr = meta.ltr_unindented
                    && meta.origin[0] >= meta.lead[0]
                    && origin[0] >= meta.lead[0];
                let safe = ltr
                    || (meta.bounds[0] > m && meta.bounds[0] + d > m)
                    || (meta.bounds[2] < -m && meta.bounds[2] + d < -m);
                safe.then_some(d + dc[0])?
            }
        }
    };
    let dy = if same_y {
        dc[1]
    } else {
        match valid_axis_delta(
            meta.origin[1],
            origin[1],
            meta.min_half_dist[1],
            meta.dyadic_pens[1],
        )? {
            AxisDelta::Proven(d) => d + dc[1],
            AxisDelta::Dyadic(d) => {
                let dy = d + dc[1];
                let lead = meta.origin[1] >= meta.lead[1] && origin[1] >= meta.lead[1];
                let safe_fast = lead
                    || (meta.bounds[1] > m && meta.bounds[1] + dy > m)
                    || (meta.bounds[3] < -m && meta.bounds[3] + dy < -m);
                if !safe_fast
                    && instances.iter().any(|q| {
                        let (y0, y1) = (q.rect[1], q.rect[1] + q.rect[3]);
                        y0.min(y0 + dy) <= m
                            && y1.max(y1 + dy) >= -m
                            && y1 + dy + 1.0 >= clip[1]
                            && y0 + dy - 1.0 <= clip[3]
                    })
                {
                    return None;
                }
                dy
            }
        }
    };
    Some([dx, dy])
}
