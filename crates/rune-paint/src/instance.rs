//! The per-instance and per-frame GPU ABI shared by the uber shader, layer planner, CPU
//! boot painter and Windows damage planner.

use std::mem::{offset_of, size_of};

use bytemuck::Zeroable;
use rune_core::{Blend, BlendMode, Color};

mod pack;

pub use pack::{
    STOP_FADE_BIAS, pack_clip_radii, pack_fade, pack_u64_f32, unpack_clip_radii, unpack_fade,
    unpack_u64_f32,
};

use crate::layer::{ClipCurve, LayerFilter, LayerSpec, encode_signed_clip_radius, layer_blur_sigma};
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
            crate::spatial::unpack_tagged_kind(bits)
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

macro_rules! impl_pod_zeroable {
    ($name:ident { $($field:ident : $ty:ty),+ $(,)? }) => {
        const _: () = {
            const fn assert_pod<T: bytemuck::Pod>() {}
            $(assert_pod::<$ty>();)+
            const fn _check_fields(v: &$name) {
                let $name { $($field),+ } = v;
                $(let _: &$ty = $field;)+
            }
            let _ = _check_fields;
            assert!(
                core::mem::size_of::<$name>() == 0 $(+ core::mem::size_of::<$ty>())+
            );
        };
        // SAFETY: `#[repr(C)]` struct whose fields are exhaustively matched with exact types above,
        // every field implements `bytemuck::Pod` (hence `Zeroable`), and `size_of` equals the sum
        // of field sizes so there are zero implicit padding bytes.
        #[allow(unsafe_code)]
        unsafe impl bytemuck::Zeroable for $name {}
        // SAFETY: Every bit pattern is valid for every `Pod` field and zero padding bytes exist.
        #[allow(unsafe_code)]
        unsafe impl bytemuck::Pod for $name {}
    };
}
pub(crate) use impl_pod_zeroable;

/// Uniform block bound at `@group(0) @binding(0)` by `shader.wgsl` and `backdrop_composite.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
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
impl_pod_zeroable!(Globals { viewport: [f32; 2], pad: [f32; 2], flags: [f32; 4] });

/// One instance, in device pixels.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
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

const _: () = {
    assert!(size_of::<Instance>() == 128);
    assert!(offset_of!(Instance, rect) == 0);
    assert!(offset_of!(Instance, radii) == 16);
    assert!(offset_of!(Instance, fill) == 32);
    assert!(offset_of!(Instance, border) == 48);
    assert!(offset_of!(Instance, params) == 64);
    assert!(offset_of!(Instance, uv) == 80);
    assert!(offset_of!(Instance, clip) == 96);
    assert!(offset_of!(Instance, fade) == 112);
};
impl_pod_zeroable!(Instance {
    rect: [f32; 4], radii: [f32; 4], fill: [f32; 4], border: [f32; 4],
    params: [f32; 4], uv: [f32; 4], clip: [f32; 4], fade: [u32; 4],
});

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
    pub const RECT_X: usize = RECT;
    pub const RECT_Y: usize = RECT + 1;
    pub const RADII: usize = word_of(offset_of!(Instance, radii));
    pub const FILL: Range<usize> = word_of(offset_of!(Instance, fill))..word_of(offset_of!(Instance, fill)) + 4;
    pub const BORDER: Range<usize> = word_of(offset_of!(Instance, border))..word_of(offset_of!(Instance, border)) + 4;
    pub const PARAMS: usize = word_of(offset_of!(Instance, params));
    pub const PARAMS_W: usize = PARAMS + 3;
    pub const UV: usize = word_of(offset_of!(Instance, uv));
    pub const CLIP: usize = word_of(offset_of!(Instance, clip));
    pub const CLIP_X0: usize = CLIP;
    pub const CLIP_Y0: usize = CLIP + 1;
    pub const CLIP_X1: usize = CLIP + 2;
    pub const CLIP_Y1: usize = CLIP + 3;
}

pub const NO_CLIP: [f32; 4] = [-1e6, -1e6, 1e6, 1e6];

/// Sentinel placed in `Instance::params[3]` on a `Kind::Layer` marker whose composite evaluates
/// `clip_alpha_stops` with its own packed explicit stop curve (`fill[0..2]`) instead of the
/// frame-wide `Globals::flags[2..4]` (distinct from `0.0` plain, `1.0` `El::cache`, `2.0`
/// `El::shader`, `3.0` affine, `4.0` linear mask, `5.0` perspective, `6.0` motion blur,
/// `7.0` scroll-fade blur, and `8.0` drop shadow).
pub const LAYER_FADE_STOPS_PARAM: f32 = 9.0;

impl Instance {
    /// Decodes the primitive kind stored in `params[1]`.
    #[inline(always)]
    pub const fn kind(&self) -> Option<Kind> {
        Kind::from_f32(self.params[1])
    }

    /// Returns the `spatial_id` tagged into `params[1]` (`0` for the identity spatial node).
    #[inline(always)]
    pub const fn spatial_id(&self) -> u16 {
        crate::spatial::unpack_spatial_id(self.params[1])
    }

    /// Returns a copy of this instance tagged with `spatial_id` in `params[1]`.
    ///
    /// Keeps `spatial_id == 0` bit-identical to `kind.as_f32()`, and leaves `params[1]` unchanged
    /// when `self.kind()` is `None`.
    #[inline(always)]
    pub const fn with_spatial_id(mut self, spatial_id: u16) -> Self {
        if let Some(kind) = self.kind() {
            self.params[1] = crate::spatial::pack_kind_spatial(kind, spatial_id);
        }
        self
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
        let mut instance = Self { rect: bounds, clip, fill: [0.0, 0.0, 0.0, sanitize_unit_opacity(spec.opacity)],
            params: [if spec.blend == Blend::PlusLighter { shader_consts::LAYER_ADDITIVE_PARAM } else { 0.0 }, KIND_LAYER,
                layer_blur_sigma(spec.blur), 0.0], ..Self::zeroed() };
        instance.round_clip(spec.clip_radius, spec.clip_curve);
        instance
    }

    /// Turn this scope's composite `angle` radians clockwise about `pivot` (device pixels).
    /// The contents draw upright; the layer's clip applies after the turn. Layer records keep
    /// it in `border[1..4]` as `[angle, pivot.x, pivot.y]`.
    pub fn turned(mut self, angle: f32, pivot: [f32; 2]) -> Self {
        if self.is_perspective_layer() {
            self.params[3] = 0.0;
            self.uv[..2].fill(0.0);
            self.fill[..3].fill(0.0);
        } else if self.is_affine_layer() {
            self.params[3] = 0.0;
            self.uv[..2].fill(0.0);
        }
        self.border = [0.0, angle, pivot[0], pivot[1]];
        self
    }

    pub fn end_layer() -> Self {
        Self { params: [0.0, KIND_LAYER_END, 0.0, 0.0], ..Self::zeroed() }
    }

    #[inline]
    fn layer_flags(&self) -> Option<u32> {
        let p = self.params[0];
        (matches!(self.kind(), Some(Kind::Layer)) && p.is_finite() && (0.0..=65535.0).contains(&p) && p.fract() == 0.0)
            .then_some(p as u32)
    }

    /// Decodes the inner dissolve [`Blend`] (`params[0]` bit 0) from a `Kind::Layer` record.
    #[inline]
    pub fn layer_blend(&self) -> Blend {
        if self.layer_flags().is_some_and(|f| f & 1 != 0) { Blend::PlusLighter } else { Blend::SourceOver }
    }

    /// Decodes the composite [`BlendMode`] (`params[0]` bits `1..=7`) from a `Kind::Layer` record.
    #[inline]
    pub fn layer_blend_mode(&self) -> BlendMode {
        self.layer_flags()
            .and_then(|f| BlendMode::from_u8(((f >> 1) & LAYER_BLEND_MODE_MASK) as u8))
            .unwrap_or(BlendMode::Normal)
    }

    /// Attaches a composite [`BlendMode`] to a `Kind::Layer` record, preserving inner `PlusLighter`
    /// and explicit isolation flags.
    #[inline]
    pub fn with_blend_mode(mut self, mode: BlendMode) -> Self {
        if matches!(self.kind(), Some(Kind::Layer)) {
            let preserve = self.layer_flags().unwrap_or(0) & (1 | LAYER_ISOLATE_BIT | (LAYER_FILTER_MASK << LAYER_FILTER_SHIFT) | LAYER_MIPS_BIT | crate::dither::LAYER_DITHER_MASK);
            self.params[0] = (preserve | (u32::from(mode.as_u8()) << 1)) as f32;
        }
        self
    }

    /// Returns `true` when this `Kind::Layer` record explicitly opts into offscreen isolation
    /// (`params[0]` bit 8, equivalent to CSS `isolation: isolate`), preventing the planner from
    /// flattening an otherwise integer-aligned opaque scope into its parent pass.
    #[inline]
    pub fn layer_isolated(&self) -> bool {
        self.layer_flags().is_some_and(|f| f & LAYER_ISOLATE_BIT != 0)
    }

    /// Sets or clears explicit offscreen isolation (`params[0]` bit 8, CSS `isolation: isolate`)
    /// on a `Kind::Layer` record, preserving inner `PlusLighter` and composite [`BlendMode`].
    #[inline]
    pub fn with_isolated(mut self, isolated: bool) -> Self {
        if matches!(self.kind(), Some(Kind::Layer)) {
            let flags = self.layer_flags().unwrap_or(0);
            let next = if isolated { flags | LAYER_ISOLATE_BIT } else { flags & !LAYER_ISOLATE_BIT };
            self.params[0] = next as f32;
        }
        self
    }

    /// Opts this `Kind::Layer` record into explicit offscreen isolation (shorthand for
    /// [`Self::with_isolated(true)`](Self::with_isolated)).
    #[inline]
    pub fn isolated(self) -> Self {
        self.with_isolated(true)
    }

    /// Decodes the composite [`LayerFilter`] (`params[0]` bits `9..=10`) from a `Kind::Layer` record.
    #[inline]
    pub fn layer_filter(&self) -> LayerFilter {
        self.layer_flags()
            .and_then(|f| LayerFilter::from_u8(((f >> LAYER_FILTER_SHIFT) & LAYER_FILTER_MASK) as u8))
            .unwrap_or(LayerFilter::Linear)
    }

    /// Sets the composite [`LayerFilter`] (`params[0]` bits `9..=10`) on a `Kind::Layer` record,
    /// preserving inner `PlusLighter`, composite [`BlendMode`], isolation, and mip flags.
    #[inline]
    pub fn with_layer_filter(mut self, filter: LayerFilter) -> Self {
        if matches!(self.kind(), Some(Kind::Layer)) {
            let flags = self.layer_flags().unwrap_or(0) & !(LAYER_FILTER_MASK << LAYER_FILTER_SHIFT);
            self.params[0] = (flags | (u32::from(filter.as_u8()) << LAYER_FILTER_SHIFT)) as f32;
        }
        self
    }

    /// Returns `true` when this `Kind::Layer` record opts into mip-chain generation (`params[0]` bit 11).
    #[inline]
    pub fn layer_mips(&self) -> bool {
        self.layer_flags().is_some_and(|f| f & LAYER_MIPS_BIT != 0)
    }

    /// Sets or clears opt-in mip-chain generation (`params[0]` bit 11) on a `Kind::Layer` record,
    /// preserving inner `PlusLighter`, composite [`BlendMode`], isolation, and [`LayerFilter`] flags.
    #[inline]
    pub fn with_layer_mips(mut self, mips: bool) -> Self {
        if matches!(self.kind(), Some(Kind::Layer)) {
            let flags = self.layer_flags().unwrap_or(0);
            self.params[0] = (if mips { flags | LAYER_MIPS_BIT } else { flags & !LAYER_MIPS_BIT }) as f32;
        }
        self
    }

    /// Attaches an explicit per-layer `ScrollFade::stops` curve (`fill[0..2]`) to a `Kind::Layer`
    /// marker so its composite evaluates `clip_alpha_stops` against `stops` independently of the
    /// frame-wide `Globals::flags[2..4]`.
    #[inline]
    pub fn with_fade_stops(mut self, stops: [f32; 2]) -> Self {
        if matches!(self.kind(), Some(Kind::Layer)) {
            if self.is_affine_layer() || self.is_perspective_layer() {
                self.border = [0.0; 4];
                self.uv[..2].fill(0.0);
                self.fill[2] = 0.0;
            }
            self.params[3] = LAYER_FADE_STOPS_PARAM;
            self.fill[0] = stops[0];
            self.fill[1] = stops[1];
        }
        self
    }

    /// Per-layer explicit `ScrollFade::stops` curve carried by a `Kind::Layer` marker tagged with
    /// [`LAYER_FADE_STOPS_PARAM`], or `None` for layers using the frame-wide curve.
    #[inline]
    pub const fn layer_fade_stops(&self) -> Option<[f32; 2]> {
        if matches!(self.kind(), Some(Kind::Layer))
            && self.params[3].to_bits() == LAYER_FADE_STOPS_PARAM.to_bits()
        {
            Some([self.fill[0], self.fill[1]])
        } else {
            None
        }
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
        if !self.rect.iter().all(|v| v.is_finite()) || self.rect[2] <= 0.0 || self.rect[3] <= 0.0 {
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
        if !self.fill[3].is_finite() {
            return None;
        }
        let opacity = sanitize_unit_opacity(self.fill[3]);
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
            if max_t.is_finite() && max_t >= 0.0 {
                [slant.clamp(-max_t, max_t), 0.0, 0.0, -1.0]
            } else {
                [0.0; 4]
            }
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
            let mode = (self.border[3] + 0.5) as u32;
            mode == shader_consts::OUTLINE_MODE_RGB || mode == shader_consts::OUTLINE_MODE_BGR
        } else {
            let filtered = self.uv[2] > 0.0 || self.params[0] != 0.0;
            self.radii[0] > shader_consts::FLAG_ON_THRESHOLD && !filtered
        }
    }

    /// Scales only the colour and opacity fields of this instance by `opacity` (clamping finite
    /// positive factors to `1.0` and mapping non-finite or non-positive factors to `0.0`), leaving
    /// non-colour payloads (outline glyph records, wrapped-image placement rects, layer pivots,
    /// affine/perspective/fade-stops layer payloads, effect marks, wrap modes, etc.) untouched.
    #[doc(hidden)]
    pub fn scale_opacity(&mut self, opacity: f32) {
        let opacity = if opacity.is_finite() && opacity > 0.0 { opacity.min(1.0) } else { 0.0 };
        if opacity == 1.0 {
            return;
        }
        let Some(kind) = self.kind() else {
            return;
        };
        let scale_ch = |v: f32| if opacity == 0.0 { 0.0 } else { v * opacity };
        if self.is_affine_layer()
            || self.is_perspective_layer()
            || self.layer_fade_stops().is_some()
        {
            self.fill[3] = scale_ch(self.fill[3]);
            return;
        }
        let f = kind.opacity_fields();
        if f.fill { self.fill = self.fill.map(scale_ch); }
        if f.border { self.border = self.border.map(scale_ch); }
        if f.uv { self.uv = self.uv.map(scale_ch); }
        if f.params_w { self.params[3] = scale_ch(self.params[3]); }
    }
}

/// Mask for the 7-bit [`BlendMode`] discriminant stored in `Kind::Layer` `params[0]` bits `1..=7`.
const LAYER_BLEND_MODE_MASK: u32 = 0x7F;
/// Bit 8 of `Kind::Layer` `params[0]` marking explicit offscreen isolation (CSS `isolation: isolate`).
const LAYER_ISOLATE_BIT: u32 = 1 << 8;
const LAYER_FILTER_SHIFT: u32 = 9;
const LAYER_FILTER_MASK: u32 = 0x3;
const LAYER_MIPS_BIT: u32 = 1 << 11;

/// Sentinel tag in bits `16..24` of `fill[2]` on `KIND_EFFECT` records carrying a CPU fallback
/// (`0x00A5_0000..=0x00A5_FFFF < 2^24`, exact in `f32`). Prevents normalized `0.0..=1.0` floats
/// in synthetic `KIND_EFFECT` test fixtures from being misread as a fallback.
const EFFECT_FALLBACK_TAG: u32 = 0x00A5_0000;
const EFFECT_FALLBACK_MASK: u32 = 0x00FF_0000;

/// Clamps an opacity to canonical `0.0..=1.0`, mapping `NaN`, `-Inf`, and `-0.0` to `+0.0` and
/// `+Inf` to `1.0`.
#[allow(clippy::manual_clamp)]
#[inline]
fn sanitize_unit_opacity(v: f32) -> f32 {
    if !v.is_finite() {
        return if v > 0.0 { 1.0 } else { 0.0 };
    }
    if v <= 0.0 {
        return 0.0;
    }
    if v >= 1.0 {
        return 1.0;
    }
    v
}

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

#[cfg(test)]
#[path = "clip_radii_tests.rs"]
mod clip_radii_tests;
#[cfg(test)]
#[path = "instance_abi_tests.rs"]
mod instance_abi_tests;
