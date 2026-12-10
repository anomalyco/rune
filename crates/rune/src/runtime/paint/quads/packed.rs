//! Packing and replay of cached glyph instances.

use super::{CachedQuads, QuadMeta};
use crate::render::{Instance, KIND_GLYPH};
use crate::runtime::HashMap;
use crate::runtime::paint::keep::cycle::CyclePaint;

/// Per-glyph `(fill, coverage)` style deduplicated per entry (`base_style` inline on `Entry`,
/// additional styles in `extra_styles`), compared by raw `f32::to_bits` for bit-exact parity.
#[derive(Clone, Copy, Default)]
pub(in crate::runtime::paint) struct QuadStyle {
    fill: [f32; 4],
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
pub(super) const MAX_EXTRA_STYLES: usize = STYLE_IDX_MASK as usize;
const META_LCD_BIT: u16 = 1 << 14;
const META_EXTRA_UV_BIT: u16 = 1 << 15;
const STYLE_MAP_THRESHOLD: usize = 8;

/// Compact cached rasterized glyph quad (24 B vs 128 B `Instance`). Omitted `Instance` fields
/// are constant for atlas glyphs (`radii[1..] == 0`, `border == 0`, `params[0] == 0`,
/// `params[1] == KIND_GLYPH`), hoisted per entry (`base_style`, `extra_styles`, `extra_uvs`),
/// or overwritten on emit (`clip`, `fade`).
#[derive(Clone, Copy)]
#[repr(C)]
pub(in crate::runtime::paint) struct GlyphQuad {
    rect: [f32; 4],      // 16 B
    uv_or_idx: [u16; 2], // 4 B: integer (u0, v0) OR u32 index into extra_uvs
    page: u16,           // 2 B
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
        debug_assert_eq!(inst.params[1].to_bits(), KIND_GLYPH.to_bits());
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

impl CachedQuads<'_> {
    #[inline]
    fn to_inst(&self, q: GlyphQuad, dx: f32, dy: f32, clip: [f32; 4], fade: [u32; 4]) -> Instance {
        let mut rect = q.rect;
        if dx != 0.0 {
            rect[0] += dx;
        }
        if dy != 0.0 {
            rect[1] += dy;
        }
        let sidx = (q.meta & STYLE_IDX_MASK) as usize;
        let style = if sidx == 0 {
            self.base_style
        } else {
            self.extra_styles[sidx - 1]
        };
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
            params: [0.0, KIND_GLYPH, q.page as f32, style.coverage],
            uv,
            clip,
            fade,
        }
    }

    /// Appends the cached piece's visible instances translated by `self.delta` under `clip` and
    /// `packed_fade`, returning the number of emitted glyphs.
    pub(in crate::runtime) fn emit_into(
        &self,
        out: &mut Vec<Instance>,
        cycles: &mut CyclePaint,
        clip: [f32; 4],
        packed_fade: [u32; 4],
    ) -> usize {
        let [dx, dy] = self.delta;
        let all_in = self.cull[2] + dx <= clip[2]
            && self.cull[0] + dx >= clip[0]
            && self.cull[3] + dy <= clip[3]
            && self.cull[1] + dy >= clip[1];
        if all_in {
            out.reserve(self.instances.len());
            for &q in self.instances {
                let inst = self.to_inst(q, dx, dy, clip, packed_fade);
                let [x0, y0, w, h] = inst.rect;
                cycles.glyph([x0, y0, x0 + w, y0 + h], true);
                out.push(inst);
            }
            return self.instances.len();
        }
        let before = out.len();
        for &q in self.instances {
            let (x0, y0) = (q.rect[0] + dx, q.rect[1] + dy);
            let (x1, y1) = (x0 + q.rect[2], y0 + q.rect[3]);
            let clipped = y0 > clip[3] || y1 < clip[1] || x0 > clip[2] || x1 < clip[0];
            cycles.glyph([x0, y0, x1, y1], !clipped);
            if !clipped {
                out.push(self.to_inst(q, dx, dy, clip, packed_fade));
            }
        }
        out.len() - before
    }
}

type StyleMap = HashMap<([u32; 4], u32), u16>;
type PackedSides = (QuadStyle, Box<[QuadStyle]>, Box<[[f32; 4]]>);

fn intern_style(
    style: QuadStyle,
    bits: ([u32; 4], u32),
    extra: &mut Vec<QuadStyle>,
    map: &mut Option<StyleMap>,
) -> Option<u16> {
    if let Some(idx) = match map.as_ref() {
        Some(m) => m.get(&bits).copied(),
        None => extra
            .iter()
            .position(|s| s.bits() == bits)
            .map(|p| (p + 1) as u16),
    } {
        return Some(idx);
    }
    if extra.len() >= MAX_EXTRA_STYLES {
        return None;
    }
    extra.push(style);
    let idx = extra.len() as u16;
    if let Some(m) = map.as_mut() {
        m.insert(bits, idx);
    } else if extra.len() >= STYLE_MAP_THRESHOLD {
        *map = Some(
            extra
                .iter()
                .enumerate()
                .map(|(i, s)| (s.bits(), (i + 1) as u16))
                .collect(),
        );
    }
    Some(idx)
}

/// Packs `src` into 24 B `GlyphQuad`s and copies `src_pages`, returning inline `base_style` plus
/// exact-sized side slices. Returns `None` if `src` exceeds 16,383 extra styles or `u32::MAX` UVs.
pub(super) fn fill_bufs(
    insts: &mut Vec<GlyphQuad>,
    pages: &mut Vec<(u16, u32)>,
    src: &[Instance],
    src_pages: &[(u16, u32)],
) -> Option<PackedSides> {
    insts.clear();
    pages.clear();
    if insts.capacity() > src.len().saturating_mul(2).max(16) {
        insts.shrink_to(src.len().max(8));
    }
    if pages.capacity() > src_pages.len().saturating_mul(2).max(8) {
        pages.shrink_to(src_pages.len().max(4));
    }
    let Some(first) = src.first() else {
        pages.extend_from_slice(src_pages);
        return Some((QuadStyle::default(), Box::default(), Box::default()));
    };

    let base_style = QuadStyle::of(first);
    let base_bits = base_style.bits();
    let (mut last_bits, mut last_idx) = (base_bits, 0u16);
    let (mut styles, mut map, mut uvs) = (Vec::new(), None, Vec::new());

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
            let Some(idx) = intern_style(style, bits, &mut styles, &mut map) else {
                insts.clear();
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
                    return None;
                };
                uvs.push(inst.uv);
                ([idx as u16, (idx >> 16) as u16], true)
            }
        };
        insts.push(GlyphQuad::pack(inst, style_idx, uv_or_idx, extra_uv));
    }
    pages.extend_from_slice(src_pages);
    Some((
        base_style,
        styles.into_boxed_slice(),
        uvs.into_boxed_slice(),
    ))
}

#[inline]
fn valid_axis_delta(old: f32, new: f32) -> Option<f32> {
    const MAX_COORD: f32 = 16_384.0;
    let d = new - old;
    let ok = d.is_finite()
        && d != 0.0
        && d == d.trunc()
        && old + d == new
        && (new * 256.0).fract() == 0.0
        && new.abs() < MAX_COORD
        && old.abs() < MAX_COORD;
    ok.then_some(d)
}

pub(super) fn translation_delta(
    meta: &QuadMeta,
    instances: &[GlyphQuad],
    origin: [f32; 2],
    clip: [f32; 4],
    tk: f32,
    raster: f32,
) -> Option<[f32; 2]> {
    let same_x = origin[0].to_bits() == meta.origin[0].to_bits();
    let same_y = origin[1].to_bits() == meta.origin[1].to_bits();
    if same_x && same_y {
        return Some([0.0, 0.0]);
    }
    if instances.is_empty() || tk != 1.0 || raster != 1.0 {
        return None;
    }
    let m = meta.margin;
    let dx = if same_x {
        0.0
    } else {
        let d = valid_axis_delta(meta.origin[0], origin[0])?;
        let ltr =
            meta.ltr_unindented && meta.origin[0] >= meta.lead[0] && origin[0] >= meta.lead[0];
        let safe = ltr
            || (meta.bounds[0] > m && meta.bounds[0] + d > m)
            || (meta.bounds[2] < -m && meta.bounds[2] + d < -m);
        safe.then_some(d)?
    };
    let dy = if same_y {
        0.0
    } else {
        let d = valid_axis_delta(meta.origin[1], origin[1])?;
        let lead = meta.origin[1] >= meta.lead[1] && origin[1] >= meta.lead[1];
        let safe_fast = lead
            || (meta.bounds[1] > m && meta.bounds[1] + d > m)
            || (meta.bounds[3] < -m && meta.bounds[3] + d < -m);
        if !safe_fast
            && instances.iter().any(|q| {
                let (y0, y1) = (q.rect[1], q.rect[1] + q.rect[3]);
                y0.min(y0 + d) <= m
                    && y1.max(y1 + d) >= -m
                    && y1 + d + 1.0 >= clip[1]
                    && y0 + d - 1.0 <= clip[3]
            })
        {
            return None;
        }
        d
    };
    Some([dx, dy])
}
