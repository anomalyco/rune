//! The per-instance and per-frame GPU ABI shared by the uber shader, layer planner, CPU
//! boot painter and Windows damage planner.

use std::mem::{offset_of, size_of};

use bytemuck::{Pod, Zeroable};

use rune_core::{Blend, BlendMode, Color};

use crate::layer::{ClipCurve, LayerSpec, encode_signed_clip_radius, layer_blur_sigma};
use crate::shader_consts;

/// Primitive kind stored in [`Instance::params`]`[1]`.
///
/// The `KIND_*` float constants derive from these discriminants so every Rust consumer shares one
/// numeric table with `shader.wgsl`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Rounded rect in `fill` with a `params.x`-wide `border` ring over it (`KIND_RECT`).
    Rect = shader_consts::KIND_RECT_U8,
    /// Analytic Gaussian rounded-rect shadow (`KIND_SHADOW`).
    Shadow = shader_consts::KIND_SHADOW_U8,
    /// Glyph-atlas or outline text (`KIND_GLYPH`).
    Glyph = shader_consts::KIND_GLYPH_U8,
    /// Inset shadow inside a rounded rect (`KIND_INSET`).
    Inset = shader_consts::KIND_INSET_U8,
    /// Rounded rect or border with a vertical gradient (`KIND_GRADIENT`).
    Gradient = shader_consts::KIND_GRADIENT_U8,
    /// Antialiased stroke segment (`KIND_SEGMENT`).
    Segment = shader_consts::KIND_SEGMENT_U8,
    /// Filled triangle (`KIND_TRIANGLE`).
    Triangle = shader_consts::KIND_TRIANGLE_U8,
    /// RGBA image from the image atlas (`KIND_IMAGE`).
    Image = shader_consts::KIND_IMAGE_U8,
    /// Isolated layer scope open / composite quad (`KIND_LAYER`).
    Layer = shader_consts::KIND_LAYER_U8,
    /// Isolated layer scope close (`KIND_LAYER_END`).
    LayerEnd = shader_consts::KIND_LAYER_END_U8,
    /// Dashed border ring (`KIND_DASHED`).
    Dashed = shader_consts::KIND_DASHED_U8,
    /// Radial, conic or angled linear gradient stop segment (`KIND_RADIAL`).
    Radial = shader_consts::KIND_RADIAL_U8,
    /// Compositor effect slot (`KIND_EFFECT`).
    Effect = 12,
    /// In-window backdrop blur (`KIND_BACKDROP_BLUR`).
    BackdropBlur = 13,
}

/// Which fields of an [`Instance`] carry premultiplied colour or opacity and therefore scale
/// with enclosing layer opacity ([`Kind::opacity_fields`], [`Instance::scale_opacity`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpacityFields {
    /// `Instance::fill` holds premultiplied colour or opacity (`fill[3]`).
    pub fill: bool,
    /// `Instance::border` holds a premultiplied colour (never outline records, wrapped-image
    /// placement rects, layer pivots, or effect marks).
    pub border: bool,
    /// `Instance::uv` holds a premultiplied colour (`Kind::Gradient` bottom colour).
    pub uv: bool,
    /// `Instance::params[3]` holds the opacity the colours already carry (`border_over` on
    /// `Kind::Rect` and `Kind::Gradient`).
    pub params_w: bool,
}

const _: () = {
    assert!(size_of::<Option<Kind>>() == 1);
    assert!(Kind::Radial.as_f32() < shader_consts::UBER_MAX_KIND_THRESHOLD);
    assert!(Kind::Effect.as_f32() > shader_consts::UBER_MAX_KIND_THRESHOLD);
    assert!(Kind::BackdropBlur.as_f32() > shader_consts::UBER_MAX_KIND_THRESHOLD);
    assert!(shader_consts::OUTLINE_HINT_REACH > 0.0);
};

impl Kind {
    /// Number of defined primitive kinds.
    pub const COUNT: usize = 14;

    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    #[inline]
    pub const fn as_u32(self) -> u32 {
        self as u32
    }

    #[inline]
    pub const fn as_f32(self) -> f32 {
        self as u8 as f32
    }

    /// Which fields of an [`Instance`] of this kind carry colour or opacity and scale when
    /// flattened into an enclosing layer's opacity.
    ///
    /// Every variant is matched explicitly with no wildcard arm so adding a new `Kind` forces
    /// declaring which fields are colours before it can corrupt non-colour payloads.
    #[inline]
    #[doc(hidden)]
    pub const fn opacity_fields(self) -> OpacityFields {
        match self {
            Kind::Rect => OpacityFields { fill: true, border: true, uv: false, params_w: true },
            Kind::Gradient => OpacityFields { fill: true, border: true, uv: true, params_w: true },
            Kind::Dashed | Kind::Radial => OpacityFields { fill: true, border: true, uv: false, params_w: false },
            // Primitives whose only colour/alpha is `fill`: `Glyph` stores Windfoil outline
            // record metadata in `border`, `Image` stores its wrapped placement rect in `border`
            // and wrap mode in `params[3]`, `Layer` stores turned-layer rotation/pivot in
            // `border`, and `Shadow`/`Inset`/`Segment`/`Triangle`/`BackdropBlur` carry no
            // colour in `border`.
            Kind::Shadow
            | Kind::Glyph
            | Kind::Inset
            | Kind::Segment
            | Kind::Triangle
            | Kind::Image
            | Kind::Layer
            | Kind::BackdropBlur => OpacityFields { fill: true, border: false, uv: false, params_w: false },
            // Scope sentinel (`LayerEnd`) and compositor slot (`Effect`, whose `fill[3]` is
            // always 1, `border[0..2]` holds `EffectSite::mark`, `uv` holds `EffectSite::data`,
            // and faded slots stay inside isolated layers).
            Kind::LayerEnd | Kind::Effect => OpacityFields { fill: false, border: false, uv: false, params_w: false },
        }
    }

    #[inline]
    pub const fn from_u8(v: u8) -> Option<Kind> {
        match v {
            shader_consts::KIND_RECT_U8 => Some(Kind::Rect),
            shader_consts::KIND_SHADOW_U8 => Some(Kind::Shadow),
            shader_consts::KIND_GLYPH_U8 => Some(Kind::Glyph),
            shader_consts::KIND_INSET_U8 => Some(Kind::Inset),
            shader_consts::KIND_GRADIENT_U8 => Some(Kind::Gradient),
            shader_consts::KIND_SEGMENT_U8 => Some(Kind::Segment),
            shader_consts::KIND_TRIANGLE_U8 => Some(Kind::Triangle),
            shader_consts::KIND_IMAGE_U8 => Some(Kind::Image),
            shader_consts::KIND_LAYER_U8 => Some(Kind::Layer),
            shader_consts::KIND_LAYER_END_U8 => Some(Kind::LayerEnd),
            shader_consts::KIND_DASHED_U8 => Some(Kind::Dashed),
            shader_consts::KIND_RADIAL_U8 => Some(Kind::Radial),
            12 => Some(Kind::Effect),
            13 => Some(Kind::BackdropBlur),
            _ => None,
        }
    }

    /// Lossless conversion from the `f32` stored in `Instance::params[1]`.
    ///
    /// Matches IEEE-754 bit patterns directly so per-instance loops compile to integer ops with
    /// no float-to-int saturating cast, and non-integer or out-of-range values return `None`.
    /// All non-zero kinds (`1.0..=13.0`) have zero low 20 bits and span `0..=29` after
    /// `(bits - 1.0_f32.to_bits()).rotate_left(12)`, indexing directly into `KIND_SLOT_LUT`.
    #[inline(always)]
    pub const fn from_f32(v: f32) -> Option<Kind> {
        let bits = v.to_bits();
        if (bits << 1) == 0 {
            return Some(Kind::Rect);
        }
        let slot = kind_slot(bits);
        if slot < KIND_SLOT_LUT.len() as u32 {
            KIND_SLOT_LUT[slot as usize]
        } else {
            None
        }
    }
}

/// Maps non-zero IEEE-754 `f32` bits for `1.0..=13.0` into dense slot indices `0..30`.
#[inline(always)]
pub(crate) const fn kind_slot(bits: u32) -> u32 {
    bits.wrapping_sub(KIND_SHADOW.to_bits()).rotate_left(12)
}

/// Maps `kind_slot(bits)` in `0..30` to `Some(Kind)` or `None`. Derived solely from
/// [`Kind::from_u8`] and [`Kind::as_f32`]; `size_of::<Option<Kind>>() == 1`.
pub(crate) const KIND_SLOT_LUT: [Option<Kind>; 30] = {
    let mut table = [None; 30];
    let mut k = 1u8;
    while (k as usize) < Kind::COUNT {
        let Some(kind) = Kind::from_u8(k) else { panic!("dense Kind discriminants") };
        let slot = kind_slot(kind.as_f32().to_bits()) as usize;
        assert!(slot < 30);
        assert!(table[slot].is_none());
        table[slot] = Some(kind);
        k += 1;
    }
    table
};

/// Rounded rect in `fill` with a `params.x`-wide `border` ring drawn over it, as CSS paints a
/// border over its background. `params.w` is the opacity the colours already carry (1 when not
/// faded), so the ring hides the fill by `border.a / params.w`. `uv = [tan, 0.0, 0.0, -1.0]`
/// marks a slanted box (`El::slant`, positive leaning the top edge right); otherwise non-zero `uv`
/// with `uv.z >= 0` gives per-side widths `[top, right, bottom, left]` (with `params.x` the
/// widest) and `uv.z < 0` gives a band window (`[x0, y0, -x1, y1]`).
pub const KIND_RECT: f32 = Kind::Rect.as_f32();
pub const KIND_SHADOW: f32 = Kind::Shadow.as_f32();
pub const KIND_GLYPH: f32 = Kind::Glyph.as_f32();
/// Inset shadow inside a rounded rect: `params.x` spread, `params.z` sigma, `uv.xy` offset.
pub const KIND_INSET: f32 = Kind::Inset.as_f32();
/// Rounded rect with a vertical gradient: `fill` at the top, `uv` (premultiplied) at the bottom.
/// With a border width in `params.x` it is a `KIND_RECT` whose ring runs from `border` to `uv`,
/// over the fill, with the same `params.w`.
pub const KIND_GRADIENT: f32 = Kind::Gradient.as_f32();
/// A stroke segment: `radii` = x0, y0, x1, y1; `params.x` half width, `params.z` 1 for round caps.
pub const KIND_SEGMENT: f32 = Kind::Segment.as_f32();
/// A filled triangle: `radii` = ax, ay, bx, by; `uv.xy` = cx, cy; `params.x` the antialiased-edge
/// mask (a→b, b→c, c→a as bits 0, 1, 2; other edges are hard so neighbours meet without seams).
pub const KIND_TRIANGLE: f32 = Kind::Triangle.as_f32();
/// An RGBA image (`El::pixels`): `uv.xy` its origin in the image atlas, `uv.zw` its size in
/// texels, drawn scaled into `rect` with the element's corner `radii`; `fill.a` is the opacity.
pub const KIND_IMAGE: f32 = Kind::Image.as_f32();
/// Balanced scope records in the painter stream. They occupy instance indices but are never
/// rasterized as ordinary quads. Keep scopes intact when partitioning compositor lists.
pub const KIND_LAYER: f32 = Kind::Layer.as_f32();
pub const KIND_LAYER_END: f32 = Kind::LayerEnd.as_f32();
/// A dashed border ring (`El::border_dash`, `uv.w == 0.0`) or an analytic 1-quad text
/// decoration line (`El::text_decoration` / spellcheck, `uv.w > 0.5`).
/// - Dashed border (`uv.w <= 0.5`): `params.x` wide inside the rounded rect; colour runs from
///   `fill` (top) to `border` (bottom); `uv.xyz` = dash, gap, phase in device pixels.
/// - Text decoration (`uv.w > 0.5`): premultiplied `fill`, stroke thickness `params.x`,
///   `uv` = `[period, aux, phase, mode]` in device pixels (`1.0` dotted, `2.0` dashed with
///   `aux` = dash length, `3.0` wavy with `aux` = peak amplitude).
pub const KIND_DASHED: f32 = Kind::Dashed.as_f32();
/// A radial (`uv.z > 0`: `uv` = `[cx, cy, rx, ry]` in rect-local device pixels), conic
/// (`uv.z < 0`: `uv` = `[cx, cy, -1.0, from_angle]` in rect-local device pixels and radians) or
/// angled linear (`uv.z == 0`: `uv.xy` = gradient vector per device pixel, `uv.w` = `El::slant` tangent) stop segment from
/// `fill` at `t0` (`params.x`) to `border` at `t1` (`params.w`), with `+ 2.0` marking an open
/// interior stop edge.
pub const KIND_RADIAL: f32 = Kind::Radial.as_f32();
/// An effect slot (`El::effect`). It rasterizes no pixels but keeps its place in the painter
/// stream, so `Renderer::draw_range_with` or `Renderer::draw_with` can hand the compositor the pass
/// at exactly this point, inside the enclosing isolated layer if there is one. `rect` is the
/// element, `clip`/`fade` (and the rounded-clip radius in `fade[3]`) its clip, `params.x` `1.0`
/// when the slot requests a backdrop copy (`El::effect_backdrop(true)`), `params.z` the bleed past
/// `rect` in device pixels and `params.w` the slot's scale in device pixels per point (`Env::scale`
/// times any element or ancestor `scale` / `live_scale`). `fill[3]` is `1.0` by default (a faded
/// slot is drawn in an isolated layer that applies its opacity), or the slot's own paint opacity
/// (`EffectSite::opacity`) when `El::effect_applies_opacity(true)` is set. `border[0]` and `border[1]` hold the low
/// and high 16 bits of its `El::effect` tag as exact floats (`EffectSite::mark`), `border[2]` holds
/// the horizontal box slant tangent (`El::slant(radians).tan()`, `EffectSite::slant`), and `uv` its
/// `El::effect_data` payload, bit for bit (`EffectSite::data`). When `El::effect_fallback` or
/// `El::effect_fallback_border` specifies a visible CPU fallback paint, `fill[0..3]` hold tagged
/// exact 24-bit integer sRGB RGBA8 values and `border[3]` holds the snapped border width in device
/// pixels (all `0.0` when unset); ignored by the GPU uber shader and compositor hook.
pub const KIND_EFFECT: f32 = Kind::Effect.as_f32();
/// A backdrop blur (`El::backdrop_blur`). Like an effect slot it rasterizes nothing itself in
/// the uber shader; the renderer stops there, copies and blurs what is below, and draws the blur
/// inside `rect` with signed corner `radii`, cut by `clip`/`fade`, at opacity `fill[3]`.
/// `params.x` is the blur's standard deviation in device pixels and `params.w` the scale in
/// device pixels per point.
pub const KIND_BACKDROP_BLUR: f32 = Kind::BackdropBlur.as_f32();

/// Uniform block bound at `@group(0) @binding(0)` by `shader.wgsl` and `backdrop_composite.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct Globals {
    pub viewport: [f32; 2],
    /// Padding to 16-byte alignment for `flags`.
    pub pad: [f32; 2],
    /// `[srgb_blend, byte_source, 0.0, 0.0]`.
    pub flags: [f32; 4],
}

const _: () = {
    assert!(size_of::<Globals>() == 32);
    assert!(offset_of!(Globals, viewport) == 0);
    assert!(offset_of!(Globals, pad) == 8);
    assert!(offset_of!(Globals, flags) == 16);
};

/// One instance, in device pixels.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct Instance {
    pub rect: [f32; 4],
    pub radii: [f32; 4],
    pub fill: [f32; 4],
    pub border: [f32; 4],
    /// border width, kind, shadow sigma, glyph coverage exponent
    pub params: [f32; 4],
    pub uv: [f32; 4],
    /// x0, y0, x1, y1
    pub clip: [f32; 4],
    /// Attribute 7 is Uint32x4; the instance ABI stays 128 bytes (8 × vec4).
    /// `[0]` = pack2x16float(left, top), `[1]` = pack2x16float(right, bottom) widths; a negative
    /// width ramps linearly, a positive one on smoothstep.
    /// `[2]` = pack4x8unorm(clamp(inward origin→clip distance / width, 0, 1)), LTRB.
    /// `[3]` = signed uniform f32 clip-radius bits or tagged mixed radii (`pack_clip_radii`).
    /// The rounded rectangle is `clip`; fade widths never occupy this word.
    /// Layer records may leave all four words zero. See `pack_fade`.
    pub fade: [u32; 4],
}

const _: () = assert!(size_of::<Instance>() == 128);

/// Word count of [`Instance`] when viewed as `[u32; INSTANCE_WORDS]`.
pub const INSTANCE_WORDS: usize = size_of::<Instance>() / 4;

const fn word_of(byte_offset: usize) -> usize {
    assert!(byte_offset.is_multiple_of(4), "Instance field offset must be a multiple of 4 bytes");
    byte_offset / 4
}

/// 32-bit word indices into [`Instance`] (viewed as `[u32; INSTANCE_WORDS]`), derived from
/// `offset_of!` so word-level comparisons cannot drift from the struct layout.
pub mod word {
    use std::mem::{offset_of, size_of};
    use std::ops::Range;

    use super::{Instance, shader_consts, word_of};

    const _: () = {
        assert!(size_of::<Instance>() == shader_consts::UBER_ATTR_COUNT * 16);
        assert!(word_of(offset_of!(Instance, rect)) == shader_consts::ATTR_RECT_LOC as usize * 4);
        assert!(word_of(offset_of!(Instance, radii)) == shader_consts::ATTR_RADII_LOC as usize * 4);
        assert!(word_of(offset_of!(Instance, fill)) == shader_consts::ATTR_FILL_LOC as usize * 4);
        assert!(word_of(offset_of!(Instance, border)) == shader_consts::ATTR_BORDER_LOC as usize * 4);
        assert!(word_of(offset_of!(Instance, params)) == shader_consts::ATTR_PARAMS_LOC as usize * 4);
        assert!(word_of(offset_of!(Instance, uv)) == shader_consts::ATTR_UV_LOC as usize * 4);
        assert!(word_of(offset_of!(Instance, clip)) == shader_consts::ATTR_CLIP_LOC as usize * 4);
        assert!(word_of(offset_of!(Instance, fade)) == shader_consts::ATTR_FADE_LOC as usize * 4);
    };

    pub const RECT: usize = word_of(offset_of!(Instance, rect));
    pub const RECT_Y: usize = RECT + 1;
    pub const RADII: usize = word_of(offset_of!(Instance, radii));
    pub const FILL: Range<usize> = word_of(offset_of!(Instance, fill))..word_of(offset_of!(Instance, fill)) + 4;
    pub const BORDER: Range<usize> = word_of(offset_of!(Instance, border))..word_of(offset_of!(Instance, border)) + 4;
    pub const PARAMS: usize = word_of(offset_of!(Instance, params));
    pub const PARAMS_W: usize = PARAMS + 3;
    pub const UV: usize = word_of(offset_of!(Instance, uv));
    pub const CLIP: usize = word_of(offset_of!(Instance, clip));
    pub const CLIP_Y0: usize = CLIP + 1;
    pub const CLIP_Y1: usize = CLIP + 3;
}

/// Bias added to a fade width in `Inh::fade` / `pack_fade` to tag an edge as using the frame's
/// piecewise-linear explicit stops (`ScrollFade::stops`) rather than smoothstep or pure linear.
/// Strictly above `f16::MAX` (`65504.0`) so any normal smoothstep width passes through untouched.
pub const STOP_FADE_BIAS: f32 = 131_072.0;

/// Pure-integer IEEE-754 binary32 → binary16 conversion (round to nearest, ties to even).
/// Always compiled so cross-platform unit tests verify it bit-for-bit against `half::f16`;
/// dispatched at runtime on Android `x86_64`, where QEMU (`-cpu qemu64`) falsely advertises
/// `F16C` via CPUID and traps with `SIGILL` inside `half`'s `vcvtps2ph` path (Ref #4059).
#[cfg_attr(not(any(all(target_os = "android", target_arch = "x86_64"), test)), allow(dead_code))]
#[inline]
fn f32_to_f16_bits_scalar(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let mant = bits & 0x007f_ffff;
    if exp == 0xff {
        return if mant == 0 {
            sign | 0x7c00
        } else {
            // Set quiet bit (0x0200) so signaling NaNs with payload only in dropped low bits stay NaN.
            sign | 0x7e00 | ((mant >> 13) as u16)
        };
    }
    let h_exp = exp - 112; // rebias from binary32 (127) to binary16 (15)
    if h_exp >= 31 {
        return sign | 0x7c00;
    }
    if h_exp <= 0 {
        if h_exp < -10 {
            return sign;
        }
        let sig = mant | 0x0080_0000;
        let shift = (14 - h_exp) as u32; // 14..=24
        let q = sig >> shift;
        let rem = sig & ((1u32 << shift) - 1);
        let half = 1u32 << (shift - 1);
        let rounded = q + u32::from(rem > half || (rem == half && (q & 1) != 0));
        // Carry out of 0x03ff lands directly on 0x0400 (minimum normal).
        return sign | (rounded as u16);
    }
    let q = mant >> 13;
    let rem = mant & 0x1fff;
    let mut rounded_mant = q + u32::from(rem > 0x1000 || (rem == 0x1000 && (q & 1) != 0));
    let mut out_exp = h_exp as u32;
    if rounded_mant == 0x0400 {
        rounded_mant = 0;
        out_exp += 1;
        if out_exp >= 31 {
            return sign | 0x7c00;
        }
    }
    sign | ((out_exp << 10) as u16) | (rounded_mant as u16)
}

/// Pure-integer IEEE-754 binary16 → binary32 conversion avoiding `F16C` (`vcvtph2ps`) on
/// Android `x86_64` emulators (Ref #4059).
#[cfg_attr(not(any(all(target_os = "android", target_arch = "x86_64"), test)), allow(dead_code))]
#[inline]
fn f16_bits_to_f32_scalar(bits: u16) -> f32 {
    let h = u32::from(bits);
    let sign = (h & 0x8000) << 16;
    let exp = (h >> 10) & 0x1f;
    let mant = h & 0x03ff;
    let out = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            let shift = mant.leading_zeros() - 21; // 1..=10
            sign | ((113 - shift) << 23) | (((mant << shift) & 0x03ff) << 13)
        }
    } else if exp == 31 {
        if mant == 0 { sign | 0x7f80_0000 } else { sign | 0x7fc0_0000 | (mant << 13) }
    } else {
        sign | ((exp + 112) << 23) | (mant << 13)
    };
    f32::from_bits(out)
}

#[inline]
fn f32_to_f16_bits(value: f32) -> u16 {
    #[cfg(all(target_os = "android", target_arch = "x86_64"))]
    { f32_to_f16_bits_scalar(value) }
    #[cfg(not(all(target_os = "android", target_arch = "x86_64")))]
    { half::f16::from_f32(value).to_bits() }
}

/// Decodes IEEE-754 binary16 bits to `f32`, bypassing `half`'s runtime `F16C` dispatch on
/// Android `x86_64` where emulators falsely advertise `F16C` and trap with `SIGILL`.
#[inline]
pub fn f16_bits_to_f32(bits: u16) -> f32 {
    #[cfg(all(target_os = "android", target_arch = "x86_64"))]
    { f16_bits_to_f32_scalar(bits) }
    #[cfg(not(all(target_os = "android", target_arch = "x86_64")))]
    { half::f16::from_bits(bits).to_f32() }
}

#[inline]
pub fn pack_fade(width: [f32; 4], origin: [f32; 4], clip: [f32; 4]) -> [u32; 4] {
    // A negative width is a linear ramp (`El::clip_fade_linear`); `width > STOP_FADE_BIAS` tags
    // an edge using explicit piecewise-linear stops (`ScrollFade::stops`, bit 7 of its offset byte).
    let mut halves = [0u32; 4];
    let mut offsets = 0u32;
    for edge in 0..4 {
        let is_stops = width[edge] > STOP_FADE_BIAS;
        let raw_w = if is_stops { width[edge] - STOP_FADE_BIAS } else { width[edge] };
        halves[edge] = u32::from(f32_to_f16_bits(raw_w.clamp(-65504.0, 65504.0)));
        let distance = if edge < 2 { clip[edge] - origin[edge] } else { origin[edge] - clip[edge] };
        let w = raw_w.abs();
        let offset = if w > 0.0 { (distance / w).clamp(0.0, 1.0) } else { 0.0 };
        let byte = ((offset * 127.0 + 0.5) as u32).min(127) | if is_stops { 0x80 } else { 0 };
        offsets |= byte << (edge * 8);
    }
    [halves[0] | (halves[1] << 16), halves[2] | (halves[3] << 16), offsets, 0]
}

/// Decode widths and normalized origin offsets for tools inspecting the instance stream. A
/// negative width is a linear ramp.
pub fn unpack_fade(fade: [u32; 4]) -> ([f32; 4], [f32; 4]) {
    (std::array::from_fn(|e| f16_bits_to_f32((fade[e / 2] >> ((e % 2) * 16)) as u16)),
     std::array::from_fn(|e| ((fade[2] >> (e * 8)) & 0x7f) as f32 / 127.0))
}

pub const NO_CLIP: [f32; 4] = [-1e6, -1e6, 1e6, 1e6];

/// Pack per-corner signed clip radii `[tl, tr, br, bl]` (negative = continuous corners)
/// into `Instance::fade[3]`, clamping each corner to half the shorter `clip` side.
/// Uniform corners stay an exact IEEE-754 `f32`; mixed corners use the `0x6000_0000`
/// high-exponent tag (`|r| >= 2^65` in IEEE-754) with 4 × 7-bit magnitudes.
/// Mixed radii round to 0.5 px through 63.5 px, otherwise 2 px, saturating at 254 px.
/// All nonzero radii must have the same sign (one curve style per clip). Uniform radii
/// saturate just below the tag's exponent range, far beyond device-pixel coordinates.
/// `NaN` corner radii and clips with non-positive or `NaN` extents clamp to `0.0`.
#[inline]
pub fn pack_clip_radii(clip: [f32; 4], radii: [f32; 4]) -> u32 {
    const UNIFORM_MAX: f32 = f32::from_bits(shader_consts::CLIP_RADII_MIXED_TAG - 1);
    const LANE_MAX: f32 = shader_consts::CLIP_RADII_LANE_MASK as f32;
    const FINE_MAX: f32 = LANE_MAX * shader_consts::CLIP_RADII_FINE_STEP;
    const INV_COARSE: f32 = 1.0 / shader_consts::CLIP_RADII_COARSE_STEP;
    const INV_FINE: f32 = 1.0 / shader_consts::CLIP_RADII_FINE_STEP;
    let w = (clip[2] - clip[0]).max(0.0);
    let h = (clip[3] - clip[1]).max(0.0);
    let half = (w.min(h) * 0.5).min(UNIFORM_MAX);
    let clamped = radii.map(|radius| {
        // Guard NaN before `.min(half)`: IEEE 754 `f32::min` returns the non-NaN operand (`half`).
        let r = if radius.is_nan() { 0.0 } else { radius.abs().min(half) };
        if r == 0.0 { 0.0 } else if radius < 0.0 { -r } else { r }
    });
    if clamped[0] == clamped[1] && clamped[1] == clamped[2] && clamped[2] == clamped[3] {
        return if clamped[0] == 0.0 { 0 } else { clamped[0].to_bits() };
    }
    let continuous = clamped.iter().any(|&r| r < 0.0);
    let max_r = clamped.iter().fold(0.0f32, |m, r| m.max(r.abs()));
    let coarse = max_r > FINE_MAX;
    let inv_step = if coarse { INV_COARSE } else { INV_FINE };
    let mut bits = shader_consts::CLIP_RADII_MIXED_TAG
        | if continuous { shader_consts::CLIP_RADII_CONTINUOUS_BIT } else { 0 }
        | if coarse { shader_consts::CLIP_RADII_COARSE_BIT } else { 0 };
    for (idx, r) in clamped.into_iter().enumerate() {
        let q = (r.abs() * inv_step).round().clamp(0.0, LANE_MAX) as u32;
        bits |= q << (idx as u32 * shader_consts::CLIP_RADII_LANE_BITS);
    }
    bits
}

/// Decode `Instance::fade[3]` into four signed corner radii `[tl, tr, br, bl]`.
#[inline]
pub fn unpack_clip_radii(w: u32) -> [f32; 4] {
    if w == 0 {
        return [0.0; 4];
    }
    if (w & shader_consts::CLIP_RADII_MIXED_TAG) != shader_consts::CLIP_RADII_MIXED_TAG {
        return [f32::from_bits(w); 4];
    }
    let step = if (w & shader_consts::CLIP_RADII_COARSE_BIT) != 0 {
        shader_consts::CLIP_RADII_COARSE_STEP
    } else {
        shader_consts::CLIP_RADII_FINE_STEP
    };
    let sign = if (w & shader_consts::CLIP_RADII_CONTINUOUS_BIT) != 0 { -1.0 } else { 1.0 };
    std::array::from_fn(|idx| {
        let q = (w >> (idx as u32 * shader_consts::CLIP_RADII_LANE_BITS)) & shader_consts::CLIP_RADII_LANE_MASK;
        if q == 0 { 0.0 } else { q as f32 * step * sign }
    })
}

impl Instance {
    /// Decodes the primitive kind stored in `params[1]`.
    #[inline(always)]
    pub const fn kind(&self) -> Option<Kind> {
        Kind::from_f32(self.params[1])
    }

    /// Rounded clipping shares the packed fade ABI across primitives and layer composites.
    /// Sanitizes `radius` (clamping negative and non-finite inputs to `0.0`) and encodes `curve`
    /// into the internal signed-radius word in `fade[3]` (negative = continuous corners,
    /// `corner_extent`).
    #[inline]
    #[doc(hidden)]
    pub fn round_clip(&mut self, radius: f32, curve: ClipCurve) {
        self.round_clip_corners([encode_signed_clip_radius(radius, curve); 4]);
    }

    #[inline]
    #[doc(hidden)]
    pub fn round_clip_corners(&mut self, radii: [f32; 4]) {
        self.fade[3] = pack_clip_radii(self.clip, radii);
    }

    /// Begin an isolated scope. `bounds` is a device-pixel `[x, y, w, h]` content bound, including
    /// native surfaces. Primitive bounds (including shadow support) expand it during prepare.
    #[inline]
    pub fn begin_layer(bounds: [f32; 4], clip: [f32; 4], spec: LayerSpec) -> Self {
        let mut instance = Self { rect: bounds, clip, fill: [0.0, 0.0, 0.0, spec.opacity.clamp(0.0, 1.0)],
            params: [if spec.blend == Blend::PlusLighter { shader_consts::LAYER_ADDITIVE_PARAM } else { 0.0 }, KIND_LAYER,
                layer_blur_sigma(spec.blur), 0.0], ..Self::zeroed() };
        instance.round_clip(spec.clip_radius, spec.clip_curve);
        instance
    }

    /// Turn this scope's composite `angle` radians clockwise about `pivot` (device pixels).
    /// The contents draw upright; the layer's clip applies after the turn. Layer records keep
    /// it in `border[1..4]` as `[angle, pivot.x, pivot.y]`.
    pub fn turned(mut self, angle: f32, pivot: [f32; 2]) -> Self {
        self.border = [0.0, angle, pivot[0], pivot[1]];
        self
    }

    pub fn end_layer() -> Self {
        Self { params: [0.0, KIND_LAYER_END, 0.0, 0.0], ..Self::zeroed() }
    }

    /// Decodes the inner dissolve [`Blend`] (`params[0]` bit 0) from a `Kind::Layer` record.
    #[inline]
    pub fn layer_blend(&self) -> Blend {
        let p = self.params[0];
        if matches!(self.kind(), Some(Kind::Layer)) && p.is_finite() && (0.0..=65535.0).contains(&p) && p.fract() == 0.0 && ((p as u32) & 1) != 0 {
            Blend::PlusLighter
        } else { Blend::SourceOver }
    }

    /// Decodes the composite [`BlendMode`] (`params[0]` bits `1..`) from a `Kind::Layer` record.
    #[inline]
    pub fn layer_blend_mode(&self) -> BlendMode {
        let p = self.params[0];
        if matches!(self.kind(), Some(Kind::Layer)) && p.is_finite() && (0.0..=65535.0).contains(&p) && p.fract() == 0.0 {
            BlendMode::from_u8(((p as u32) >> 1) as u8).unwrap_or(BlendMode::Normal)
        } else { BlendMode::Normal }
    }

    /// Attaches a composite [`BlendMode`] to a `Kind::Layer` record, preserving inner `PlusLighter`.
    #[inline]
    pub fn with_blend_mode(mut self, mode: BlendMode) -> Self {
        if matches!(self.kind(), Some(Kind::Layer)) {
            let add = u32::from(self.layer_blend() == Blend::PlusLighter);
            self.params[0] = (add | (u32::from(mode.as_u8()) << 1)) as f32;
        }
        self
    }

    /// The `El::effect` tag carried by a `Kind::Effect` record (`EffectSite::mark`), or `None`
    /// for any other primitive kind.
    #[inline]
    pub const fn effect_mark(&self) -> Option<u32> {
        if !matches!(self.kind(), Some(Kind::Effect)) {
            return None;
        }
        Some(effect_mark(self))
    }

    /// The horizontal box slant tangent (`El::slant(radians).tan()`) carried by a `Kind::Effect`
    /// record (`EffectSite::slant`), or `0.0` when upright or for any other primitive kind.
    #[inline]
    pub const fn effect_slant(&self) -> f32 {
        if matches!(self.kind(), Some(Kind::Effect)) { self.border[2] } else { 0.0 }
    }

    /// Packs an effect slot's CPU fallback paint (`El::effect_fallback` /
    /// `El::effect_fallback_border`) into the unused `fill[0..3]` and `border[3]` fields of a
    /// `Kind::Effect` record as exact non-negative 24-bit integer floats (zero NaN/denormal
    /// hazards). Returns `([0.0; 3], 0.0)` when neither fill nor border is visible so plain
    /// effect slots stay byte-identical.
    #[doc(hidden)]
    pub fn pack_effect_fallback(
        fill: Color,
        border_width_px: f32,
        border_color: Color,
    ) -> ([f32; 3], f32) {
        let f = color_to_srgb_u8(fill);
        let bw = if border_width_px.is_finite() && border_width_px > 0.0 {
            border_width_px
        } else {
            0.0
        };
        let b = if bw > 0.0 { color_to_srgb_u8(border_color) } else { [0; 4] };
        let bw = if b[3] > 0 { bw } else { 0.0 };
        if f[3] == 0 && bw == 0.0 {
            return ([0.0; 3], 0.0);
        }
        let fill_rgb = u32::from(f[0]) | (u32::from(f[1]) << 8) | (u32::from(f[2]) << 16);
        let border_rgb = u32::from(b[0]) | (u32::from(b[1]) << 8) | (u32::from(b[2]) << 16);
        let alphas = EFFECT_FALLBACK_TAG | u32::from(f[3]) | (u32::from(b[3]) << 8);
        ([fill_rgb as f32, border_rgb as f32, alphas as f32], bw)
    }

    /// Reconstructs the `Kind::Rect` fallback instance for a `Kind::Effect` slot carrying a
    /// packed CPU fallback (`Self::pack_effect_fallback`), or `None` when unset, empty, or
    /// transparent. Colours are expanded to premultiplied sRGB scaled by the slot's paint opacity
    /// (`self.fill[3]`), preserving `rect`, signed `radii`, horizontal `slant`, `clip`, and
    /// `fade`.
    #[inline]
    #[doc(hidden)]
    pub fn effect_fallback_rect(&self) -> Option<Instance> {
        if !matches!(self.kind(), Some(Kind::Effect)) {
            return None;
        }
        if self.rect[2] <= 0.0 || self.rect[3] <= 0.0 {
            return None;
        }
        let tag_f = self.fill[2];
        if !tag_f.is_finite()
            || tag_f < EFFECT_FALLBACK_TAG as f32
            || tag_f > (EFFECT_FALLBACK_TAG | 0xFFFF) as f32
            || tag_f.fract() != 0.0
        {
            return None;
        }
        let alphas = tag_f as u32;
        if (alphas & EFFECT_FALLBACK_MASK) != EFFECT_FALLBACK_TAG {
            return None;
        }
        let opacity = self.fill[3].clamp(0.0, 1.0);
        if opacity <= 0.0 {
            return None;
        }
        let fa8 = alphas & 0xFF;
        let ba8 = (alphas >> 8) & 0xFF;
        let bw = if self.border[3].is_finite() && self.border[3] > 0.0 && ba8 > 0 {
            self.border[3]
        } else {
            0.0
        };
        if fa8 == 0 && bw == 0.0 {
            return None;
        }
        let decode = |rgb_f: f32, a8: u32| -> [f32; 4] {
            if a8 == 0 || !rgb_f.is_finite() || rgb_f < 0.0 {
                return [0.0; 4];
            }
            let rgb = (rgb_f as u32) & 0x00FF_FFFF;
            let a = (a8 as f32 / 255.0) * opacity;
            [
                ((rgb & 0xFF) as f32 / 255.0) * a,
                (((rgb >> 8) & 0xFF) as f32 / 255.0) * a,
                (((rgb >> 16) & 0xFF) as f32 / 255.0) * a,
                a,
            ]
        };
        let fill = decode(self.fill[0], fa8);
        let border = if bw > 0.0 { decode(self.fill[1], ba8) } else { [0.0; 4] };
        let slant = self.border[2];
        let uv = if slant.is_finite() && slant != 0.0 {
            let max_t = self.rect[2] / self.rect[3];
            [slant.clamp(-max_t, max_t), 0.0, 0.0, -1.0]
        } else {
            [0.0; 4]
        };
        Some(Instance {
            rect: self.rect,
            radii: self.radii,
            fill,
            border,
            params: [bw, KIND_RECT, 0.0, opacity],
            uv,
            clip: self.clip,
            fade: self.fade,
        })
    }

    /// Whether this instance is a `Kind::Glyph` that writes `lcd_cov` under Windfoil's dual-source
    /// subpixel shader (`outline.wgsl` `outline_rgb` / `lcd_mask`, `build.rs` `OUTLINE_BRANCH`).
    ///
    /// Non-LCD primitives and grayscale/filtered/rotated glyphs leave `lcd_cov.w == 0.0`, so
    /// `DUAL_ENTRY` emits `DualOut(c, vec4(c.a))`, identical to `Blend::SourceOver`.
    #[inline]
    #[doc(hidden)]
    pub fn is_lcd_glyph(&self) -> bool {
        if self.kind() != Some(Kind::Glyph) {
            return false;
        }
        if self.radii[3] > 0.0 {
            (self.border[3] + 0.5) as u32 == shader_consts::OUTLINE_MODE_RGB
        } else {
            let filtered = self.uv[2] > 0.0 || self.params[0] != 0.0;
            self.radii[0] > shader_consts::FLAG_ON_THRESHOLD && !filtered
        }
    }

    /// Scales only the colour and opacity fields of this instance by `opacity`, leaving
    /// non-colour payloads (outline glyph records, wrapped-image placement rects, layer pivots,
    /// effect marks, wrap modes, etc.) untouched.
    #[doc(hidden)]
    pub fn scale_opacity(&mut self, opacity: f32) {
        if opacity == 1.0 {
            return;
        }
        let Some(kind) = self.kind() else {
            return;
        };
        if self.is_perspective_layer() {
            self.fill[3] *= opacity;
            return;
        }
        let f = kind.opacity_fields();
        if f.fill { self.fill = self.fill.map(|v| v * opacity); }
        if f.border { self.border = self.border.map(|v| v * opacity); }
        if f.uv { self.uv = self.uv.map(|v| v * opacity); }
        if f.params_w { self.params[3] *= opacity; }
    }
}

/// Sentinel tag in bits `16..24` of `fill[2]` on `KIND_EFFECT` records carrying a CPU fallback
/// (`0x00A5_0000..=0x00A5_FFFF < 2^24`, exact in `f32`). Prevents normalized `0.0..=1.0` floats
/// in synthetic `KIND_EFFECT` test fixtures from being misread as a fallback.
const EFFECT_FALLBACK_TAG: u32 = 0x00A5_0000;
const EFFECT_FALLBACK_MASK: u32 = 0x00FF_0000;

#[inline]
fn color_to_srgb_u8(c: Color) -> [u8; 4] {
    let enc = |v: f32| {
        if !v.is_finite() {
            return 0;
        }
        (rune_motion::srgb_encode(v.clamp(0.0, 1.0)) * 255.0).round() as u8
    };
    let a = if c.a.is_finite() { (c.a.clamp(0.0, 1.0) * 255.0).round() as u8 } else { 0 };
    [enc(c.r), enc(c.g), enc(c.b), a]
}

/// An effect slot's `El::effect` tag, from the two exact 16-bit floats in `border` (`KIND_EFFECT`).
#[inline]
pub const fn effect_mark(i: &Instance) -> u32 {
    (i.border[0] as u32 & 0xFFFF) | ((i.border[1] as u32 & 0xFFFF) << 16)
}

/// Pack a 64-bit integer into four exact non-negative 16-bit integer floats (`0.0..=65535.0`).
pub fn pack_u64_f32(v: u64) -> [f32; 4] {
    [
        (v & 0xFFFF) as f32,
        ((v >> 16) & 0xFFFF) as f32,
        ((v >> 32) & 0xFFFF) as f32,
        ((v >> 48) & 0xFFFF) as f32,
    ]
}

/// Unpack a 64-bit integer from [`pack_u64_f32`].
#[inline]
pub fn unpack_u64_f32(a: [f32; 4]) -> u64 {
    (a[0] as u64 & 0xFFFF)
        | ((a[1] as u64 & 0xFFFF) << 16)
        | ((a[2] as u64 & 0xFFFF) << 32)
        | ((a[3] as u64 & 0xFFFF) << 48)
}

#[cfg(test)]
#[path = "f16_tests.rs"]
mod f16_tests;
#[cfg(test)]
#[path = "clip_radii_tests.rs"]
mod clip_radii_tests;
