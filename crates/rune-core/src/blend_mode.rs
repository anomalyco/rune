//! Compositing and blend modes ([`BlendMode`]) shared by Rune's GPU layer compositor and
//! `cpu_boot` premultiplied software blender, covering all 29 Skia / CSS blend modes.
//!
//! All equations operate on premultiplied RGBA `(Sr, Sg, Sb, Sa)` over premultiplied destination
//! `(Dr, Dg, Db, Da)`. Fixed-function variants map directly to a portable
//! WebGPU/Vulkan/Metal/DX12 `BlendState`; programmable variants ([`BlendMode::reads_backdrop`])
//! composite via a bounded backdrop copy and lazily compiled runtime WGSL shader on splittable
//! GPU layers, including specialized composite layers (with documented fixed-function fast paths
//! and fallbacks otherwise).

use std::mem::{align_of, size_of};

use crate::Blend;

/// Adding `1.5 * 2^23` rounds a float in `[0.0, 255.0]` to the nearest integer (ties to even)
/// in the default IEEE 754 rounding mode, matching GPU `UNORM8` quantization and `cpu_boot`.
const ROUND_MAGIC: f32 = 12_582_912.0;

/// Quantizes a float in `0.0..=255.0` to the byte a GPU `UNORM8` target stores.
#[inline]
fn quantize_u8(v: f32) -> u8 {
    if !v.is_finite() {
        return 0;
    }
    (v.clamp(0.0, 255.0) + ROUND_MAGIC).to_bits() as u8
}

/// Quantizes a normalized channel in `0.0..=1.0` to its `UNORM8` step as a float in `0.0..=255.0`.
#[inline]
fn steps_u8(v: f32) -> f32 {
    if !v.is_finite() {
        return 0.0;
    }
    ((v * 255.0).clamp(0.0, 255.0) + ROUND_MAGIC) - ROUND_MAGIC
}

/// Hardware-expressible compositing and blend mode applied when an isolated element layer
/// composites onto its backdrop (`El::blend_mode`).
///
/// Distinct from [`Blend`] (`El::dissolve`), which controls how sibling children combine *inside*
/// an isolated dissolve scope while compositing the finished scope normally onto its parent.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BlendMode {
    /// Standard premultiplied Porter-Duff source-over (`S + D * (1 - Sa)`).
    ///
    /// Default mode; adds zero layer isolation overhead when unset or reset to `Normal`.
    #[default]
    Normal = 0,
    /// Premultiplied additive / linear dodge (`S + D`, clamped to `[0, 1]` on UNORM targets).
    /// Matches [`Blend::PlusLighter`] (`One` / `One` / `Add` on colour and alpha).
    PlusLighter = 1,
    /// W3C/Skia premultiplied multiply (`S * D + S * (1 - Da) + D * (1 - Sa)` on colour,
    /// source-over on alpha). Uses the zero-copy fixed-function fast path when the root backdrop
    /// is provably opaque (`Da = 1`), and the backdrop-copy WGSL shader when `Da` may be `< 1`.
    Multiply = 2,
    /// Premultiplied screen (`S + D * (1 - S)` on colour, source-over on alpha).
    /// Algebraically exact for all source and destination opacities.
    Screen = 3,
    /// W3C/Skia premultiplied darken (`min(S * Da, D * Sa) + S * (1 - Da) + D * (1 - Sa)` on
    /// colour, source-over on alpha). Leaves destination pixels unchanged for transparent source
    /// (`S = 0 => D`). Falls back to fixed-function `min(S, D)` only when a GPU pass cannot split
    /// or runtime WGSL is unavailable.
    Darken = 4,
    /// W3C/Skia premultiplied lighten (`max(S * Da, D * Sa) + S * (1 - Da) + D * (1 - Sa)` on
    /// colour, source-over on alpha). Leaves destination pixels unchanged for transparent source
    /// (`S = 0 => D`). Falls back to fixed-function `max(S, D)` only when a GPU pass cannot split
    /// or runtime WGSL is unavailable.
    Lighten = 5,
    /// Porter-Duff destination-over (`S * (1 - Da) + D` on colour and alpha): paints behind
    /// opaque backdrop pixels.
    DstOver = 6,
    /// Porter-Duff source-atop (`S * Da + D * (1 - Sa)` on colour, preserving `Da` on alpha).
    SrcAtop = 7,
    /// Porter-Duff destination-out / erase (`D * (1 - Sa)` on colour and alpha): punches alpha
    /// holes out of the backdrop using the layer's alpha coverage.
    DstOut = 8,
    /// Porter-Duff exclusive-or (`S * (1 - Da) + D * (1 - Sa)` on colour and alpha).
    Xor = 9,
    /// Porter-Duff source-in (`S * Da` on colour and alpha): keeps source pixels masked by
    /// destination alpha coverage and clears pixels where `Da = 0`.
    SrcIn = 10,
    /// Porter-Duff destination-in (`D * Sa` on colour and alpha): keeps destination pixels
    /// masked by source alpha coverage and clears pixels where `Sa = 0`.
    DstIn = 11,
    /// Porter-Duff clear (`0` on colour and alpha): clears covered pixels to transparent.
    Clear = 12,
    /// Porter-Duff source (`S` on colour and alpha): replaces the destination with the source.
    Src = 13,
    /// Porter-Duff destination (`D` on colour and alpha): leaves the destination unchanged.
    Dst = 14,
    /// Porter-Duff source-out (`S * (1 - Da)` on colour and alpha): keeps source pixels where the
    /// destination is transparent and clears elsewhere.
    SrcOut = 15,
    /// Porter-Duff destination-atop (`S * (1 - Da) + D * Sa` on colour, `Sa` on alpha): keeps
    /// destination pixels over the source, masked by source alpha.
    DstAtop = 16,
    /// Component-wise premultiplied modulate (`S * D` on colour and alpha), matching Skia's
    /// `kModulate`.
    Modulate = 17,
    /// W3C premultiplied difference (`S + D - 2 * min(S * Da, D * Sa)` on colour, source-over on
    /// alpha), matching CSS `mix-blend-mode: difference` and Skia/Flutter `BlendMode.difference`.
    ///
    /// Exact on `cpu_boot` and on splittable, untransformed, unfiltered plain GPU layers (via a
    /// bounded backdrop copy and lazily compiled runtime WGSL shader). When a GPU pass cannot be
    /// split (such as a caller-borrowed render pass), runtime WGSL compilation is unavailable, or
    /// the layer uses a specialized composite path (transformed, masked, filtered, motion-blurred,
    /// or drop-shadowed), the GPU falls back to fixed-function exclusion (`S + D - 2 * S * D`),
    /// which equals difference wherever either side is black or white.
    Difference = 18,
    /// W3C/Skia premultiplied overlay (multiplies or screens depending on the backdrop, source-over
    /// on alpha). Exact on `cpu_boot` and on splittable, untransformed, unfiltered plain GPU
    /// layers; otherwise falls back to premultiplied source-over on the GPU.
    Overlay = 19,
    /// W3C/Skia premultiplied color-dodge (brightens the backdrop to reflect the source,
    /// source-over on alpha). Exact on `cpu_boot` and on splittable, untransformed, unfiltered
    /// plain GPU layers; otherwise falls back to premultiplied source-over on the GPU.
    ColorDodge = 20,
    /// W3C/Skia premultiplied color-burn (darkens the backdrop to reflect the source, source-over
    /// on alpha). Exact on `cpu_boot` and on splittable, untransformed, unfiltered plain GPU
    /// layers; otherwise falls back to premultiplied source-over on the GPU.
    ColorBurn = 21,
    /// W3C/Skia premultiplied hard-light (multiplies or screens depending on the source,
    /// source-over on alpha). Exact on `cpu_boot` and on splittable, untransformed, unfiltered
    /// plain GPU layers; otherwise falls back to premultiplied source-over on the GPU.
    HardLight = 22,
    /// W3C/Skia premultiplied soft-light (softly darkens or lightens depending on the source,
    /// source-over on alpha). Exact on `cpu_boot` and on splittable, untransformed, unfiltered
    /// plain GPU layers; otherwise falls back to premultiplied source-over on the GPU.
    SoftLight = 23,
    /// W3C/Skia premultiplied exclusion (`S + D - 2 * S * D` on colour, source-over on alpha).
    /// Algebraically exact in fixed-function GPU blending (`OneMinusDst` / `OneMinusSrc` / `Add`)
    /// for all source and destination opacities with no backdrop copy.
    Exclusion = 24,
    /// W3C/Skia non-separable hue (hue of the source with saturation and luminosity of the
    /// backdrop, source-over on alpha). Exact on `cpu_boot` and on splittable, untransformed,
    /// unfiltered plain GPU layers; otherwise falls back to premultiplied source-over on the GPU.
    Hue = 25,
    /// W3C/Skia non-separable saturation (saturation of the source with hue and luminosity of the
    /// backdrop, source-over on alpha). Exact on `cpu_boot` and on splittable, untransformed,
    /// unfiltered plain GPU layers; otherwise falls back to premultiplied source-over on the GPU.
    Saturation = 26,
    /// W3C/Skia non-separable color (hue and saturation of the source with luminosity of the
    /// backdrop, source-over on alpha). Exact on `cpu_boot` and on splittable, untransformed,
    /// unfiltered plain GPU layers; otherwise falls back to premultiplied source-over on the GPU.
    Color = 27,
    /// W3C/Skia non-separable luminosity (luminosity of the source with hue and saturation of the
    /// backdrop, source-over on alpha). Exact on `cpu_boot` and on splittable, untransformed,
    /// unfiltered plain GPU layers; otherwise falls back to premultiplied source-over on the GPU.
    Luminosity = 28,
}

const _: () = {
    assert!(size_of::<BlendMode>() == 1);
    assert!(align_of::<BlendMode>() == 1);
    assert!(size_of::<Option<BlendMode>>() == 1);
};

impl BlendMode {
    /// Porter-Duff alias for [`Self::Normal`] (premultiplied source-over).
    pub const SRC_OVER: Self = Self::Normal;
    /// Alias for [`Self::PlusLighter`] (premultiplied additive blending).
    pub const ADD: Self = Self::PlusLighter;
    /// Skia/Porter-Duff alias for [`Self::PlusLighter`] (`kPlus`, premultiplied `S + D`).
    pub const PLUS: Self = Self::PlusLighter;
    /// Total number of defined [`BlendMode`] variants.
    pub const COUNT: usize = 29;
    /// All defined [`BlendMode`] variants in discriminant order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::Normal,
        Self::PlusLighter,
        Self::Multiply,
        Self::Screen,
        Self::Darken,
        Self::Lighten,
        Self::DstOver,
        Self::SrcAtop,
        Self::DstOut,
        Self::Xor,
        Self::SrcIn,
        Self::DstIn,
        Self::Clear,
        Self::Src,
        Self::Dst,
        Self::SrcOut,
        Self::DstAtop,
        Self::Modulate,
        Self::Difference,
        Self::Overlay,
        Self::ColorDodge,
        Self::ColorBurn,
        Self::HardLight,
        Self::SoftLight,
        Self::Exclusion,
        Self::Hue,
        Self::Saturation,
        Self::Color,
        Self::Luminosity,
    ];

    /// Numeric discriminant (`0..Self::COUNT`).
    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Decodes a [`BlendMode`] from its numeric discriminant.
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Normal),
            1 => Some(Self::PlusLighter),
            2 => Some(Self::Multiply),
            3 => Some(Self::Screen),
            4 => Some(Self::Darken),
            5 => Some(Self::Lighten),
            6 => Some(Self::DstOver),
            7 => Some(Self::SrcAtop),
            8 => Some(Self::DstOut),
            9 => Some(Self::Xor),
            10 => Some(Self::SrcIn),
            11 => Some(Self::DstIn),
            12 => Some(Self::Clear),
            13 => Some(Self::Src),
            14 => Some(Self::Dst),
            15 => Some(Self::SrcOut),
            16 => Some(Self::DstAtop),
            17 => Some(Self::Modulate),
            18 => Some(Self::Difference),
            19 => Some(Self::Overlay),
            20 => Some(Self::ColorDodge),
            21 => Some(Self::ColorBurn),
            22 => Some(Self::HardLight),
            23 => Some(Self::SoftLight),
            24 => Some(Self::Exclusion),
            25 => Some(Self::Hue),
            26 => Some(Self::Saturation),
            27 => Some(Self::Color),
            28 => Some(Self::Luminosity),
            _ => None,
        }
    }

    /// Returns `true` for [`Self::Normal`] (zero layer-isolation overhead).
    #[inline]
    pub const fn is_normal(self) -> bool {
        matches!(self, Self::Normal)
    }

    /// Returns `true` when exact GPU compositing over arbitrary translucent `src`/`dst` needs a
    /// copy of the backdrop behind the layer (the programmable separable and non-separable
    /// W3C/Skia blend modes, including `Multiply`, `Darken`, and `Lighten`).
    #[inline]
    pub const fn reads_backdrop(self) -> bool {
        matches!(
            self,
            Self::Multiply
                | Self::Darken
                | Self::Lighten
                | Self::Difference
                | Self::Overlay
                | Self::ColorDodge
                | Self::ColorBurn
                | Self::HardLight
                | Self::SoftLight
                | Self::Hue
                | Self::Saturation
                | Self::Color
                | Self::Luminosity
        )
    }

    /// Returns `true` when compositing a fully transparent source pixel (`[0, 0, 0, 0]`) always
    /// leaves any non-negative destination pixel unchanged.
    ///
    /// Returns `false` only for the destination-clearing modes ([`Self::SrcIn`], [`Self::DstIn`],
    /// [`Self::Clear`], [`Self::Src`], [`Self::SrcOut`], [`Self::DstAtop`], and
    /// [`Self::Modulate`]).
    #[inline]
    pub const fn preserves_transparent_source(self) -> bool {
        !matches!(
            self,
            Self::SrcIn
                | Self::DstIn
                | Self::Clear
                | Self::Src
                | Self::SrcOut
                | Self::DstAtop
                | Self::Modulate
        )
    }

    /// Stable kebab-case identifier for diagnostics and snapshots.
    #[inline]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::PlusLighter => "plus-lighter",
            Self::Multiply => "multiply",
            Self::Screen => "screen",
            Self::Darken => "darken",
            Self::Lighten => "lighten",
            Self::DstOver => "dst-over",
            Self::SrcAtop => "src-atop",
            Self::DstOut => "dst-out",
            Self::Xor => "xor",
            Self::SrcIn => "src-in",
            Self::DstIn => "dst-in",
            Self::Clear => "clear",
            Self::Src => "src",
            Self::Dst => "dst",
            Self::SrcOut => "src-out",
            Self::DstAtop => "dst-atop",
            Self::Modulate => "modulate",
            Self::Difference => "difference",
            Self::Overlay => "overlay",
            Self::ColorDodge => "color-dodge",
            Self::ColorBurn => "color-burn",
            Self::HardLight => "hard-light",
            Self::SoftLight => "soft-light",
            Self::Exclusion => "exclusion",
            Self::Hue => "hue",
            Self::Saturation => "saturation",
            Self::Color => "color",
            Self::Luminosity => "luminosity",
        }
    }

    /// Evaluates this mode's unclamped premultiplied RGBA float equation (`src` over `dst`),
    /// matching fixed-function GPU blending on floating-point (`Rgba16Float`) targets.
    #[inline]
    pub fn blend_premul_f32(self, src: [f32; 4], dst: [f32; 4]) -> [f32; 4] {
        let [sr, sg, sb, sa] = src;
        let [dr, dg, db, da] = dst;
        let inv_sa = 1.0 - sa;
        let inv_da = 1.0 - da;
        match self {
            Self::Normal => [
                sr + dr * inv_sa,
                sg + dg * inv_sa,
                sb + db * inv_sa,
                sa + da * inv_sa,
            ],
            Self::PlusLighter => [sr + dr, sg + dg, sb + db, sa + da],
            Self::Multiply => [
                sr * dr + sr * inv_da + dr * inv_sa,
                sg * dg + sg * inv_da + dg * inv_sa,
                sb * db + sb * inv_da + db * inv_sa,
                sa + da * inv_sa,
            ],
            Self::Screen => [
                sr + dr * (1.0 - sr),
                sg + dg * (1.0 - sg),
                sb + db * (1.0 - sb),
                sa + da * inv_sa,
            ],
            Self::Darken => [
                (sr * da).min(dr * sa) + sr * inv_da + dr * inv_sa,
                (sg * da).min(dg * sa) + sg * inv_da + dg * inv_sa,
                (sb * da).min(db * sa) + sb * inv_da + db * inv_sa,
                sa + da * inv_sa,
            ],
            Self::Lighten => [
                (sr * da).max(dr * sa) + sr * inv_da + dr * inv_sa,
                (sg * da).max(dg * sa) + sg * inv_da + dg * inv_sa,
                (sb * da).max(db * sa) + sb * inv_da + db * inv_sa,
                sa + da * inv_sa,
            ],
            Self::DstOver => [
                sr * inv_da + dr,
                sg * inv_da + dg,
                sb * inv_da + db,
                sa * inv_da + da,
            ],
            Self::SrcAtop => [
                sr * da + dr * inv_sa,
                sg * da + dg * inv_sa,
                sb * da + db * inv_sa,
                da,
            ],
            Self::DstOut => [dr * inv_sa, dg * inv_sa, db * inv_sa, da * inv_sa],
            Self::Xor => [
                sr * inv_da + dr * inv_sa,
                sg * inv_da + dg * inv_sa,
                sb * inv_da + db * inv_sa,
                sa * inv_da + da * inv_sa,
            ],
            Self::SrcIn => [sr * da, sg * da, sb * da, sa * da],
            Self::DstIn => [dr * sa, dg * sa, db * sa, da * sa],
            Self::Clear => [0.0; 4],
            Self::Src => src,
            Self::Dst => dst,
            Self::SrcOut => [sr * inv_da, sg * inv_da, sb * inv_da, sa * inv_da],
            Self::DstAtop => [
                sr * inv_da + dr * sa,
                sg * inv_da + dg * sa,
                sb * inv_da + db * sa,
                sa,
            ],
            Self::Modulate => [sr * dr, sg * dg, sb * db, sa * da],
            Self::Difference => [
                sr + dr - 2.0 * (sr * da).min(dr * sa),
                sg + dg - 2.0 * (sg * da).min(dg * sa),
                sb + db - 2.0 * (sb * da).min(db * sa),
                sa + da * inv_sa,
            ],
            Self::Overlay => [
                overlay_ch(sr, sa, dr, da),
                overlay_ch(sg, sa, dg, da),
                overlay_ch(sb, sa, db, da),
                sa + da * inv_sa,
            ],
            Self::ColorDodge => [
                color_dodge_ch(sr, sa, dr, da),
                color_dodge_ch(sg, sa, dg, da),
                color_dodge_ch(sb, sa, db, da),
                sa + da * inv_sa,
            ],
            Self::ColorBurn => [
                color_burn_ch(sr, sa, dr, da),
                color_burn_ch(sg, sa, dg, da),
                color_burn_ch(sb, sa, db, da),
                sa + da * inv_sa,
            ],
            Self::HardLight => [
                overlay_ch(dr, da, sr, sa),
                overlay_ch(dg, da, sg, sa),
                overlay_ch(db, da, sb, sa),
                sa + da * inv_sa,
            ],
            Self::SoftLight => [
                soft_light_ch(sr, sa, dr, da),
                soft_light_ch(sg, sa, dg, da),
                soft_light_ch(sb, sa, db, da),
                sa + da * inv_sa,
            ],
            Self::Exclusion => [
                sr + dr - 2.0 * sr * dr,
                sg + dg - 2.0 * sg * dg,
                sb + db - 2.0 * sb * db,
                sa + da * inv_sa,
            ],
            Self::Hue => blend_hslc(src, dst, false, true),
            Self::Saturation => blend_hslc(src, dst, true, true),
            Self::Color => blend_hslc(src, dst, false, false),
            Self::Luminosity => blend_hslc(src, dst, true, false),
        }
    }

    /// Evaluates this mode's clamped `[0.0, 1.0]` premultiplied RGBA equation, matching GPU
    /// fixed-function blending on normalized (`UNORM`) targets. Non-finite inputs clamp to `0.0`.
    #[inline]
    pub fn blend_premul_unorm(self, src: [f32; 4], dst: [f32; 4]) -> [f32; 4] {
        let src = src.map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 });
        let dst = dst.map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 });
        self.blend_premul_f32(src, dst).map(|v| v.clamp(0.0, 1.0))
    }

    /// Blends premultiplied RGBA `src_rgba` (`0.0..=1.0`) over a `Bgra8Unorm` pixel `[b, g, r, a]`
    /// in-place, quantizing source and output to 8-bit steps (round to nearest, ties to even) to
    /// match GPU `Bgra8Unorm` fixed-function blending and `cpu_boot`.
    #[inline]
    pub fn blend_bgra_u8(self, dst: &mut [u8; 4], src_rgba: [f32; 4]) {
        let s = [
            steps_u8(src_rgba[2]),
            steps_u8(src_rgba[1]),
            steps_u8(src_rgba[0]),
            steps_u8(src_rgba[3]),
        ];
        let d = [dst[0] as f32, dst[1] as f32, dst[2] as f32, dst[3] as f32];
        let inv_sa = 1.0 - s[3] / 255.0;
        let da_n = d[3] / 255.0;
        let inv_da = 1.0 - da_n;
        match self {
            Self::Normal => {
                for ch in 0..4 {
                    dst[ch] = quantize_u8(s[ch] + d[ch] * inv_sa);
                }
            }
            Self::PlusLighter => {
                for ch in 0..4 {
                    dst[ch] = quantize_u8(s[ch] + d[ch]);
                }
            }
            Self::Multiply => {
                for ch in 0..3 {
                    dst[ch] = quantize_u8(s[ch] * (d[ch] / 255.0) + s[ch] * inv_da + d[ch] * inv_sa);
                }
                dst[3] = quantize_u8(s[3] + d[3] * inv_sa);
            }
            Self::Screen => {
                for ch in 0..3 {
                    dst[ch] = quantize_u8(s[ch] + d[ch] * (1.0 - s[ch] / 255.0));
                }
                dst[3] = quantize_u8(s[3] + d[3] * inv_sa);
            }
            Self::Darken => {
                let sa_n = s[3] / 255.0;
                for ch in 0..3 {
                    dst[ch] = quantize_u8((s[ch] * da_n).min(d[ch] * sa_n) + s[ch] * inv_da + d[ch] * inv_sa);
                }
                dst[3] = quantize_u8(s[3] + d[3] * inv_sa);
            }
            Self::Lighten => {
                let sa_n = s[3] / 255.0;
                for ch in 0..3 {
                    dst[ch] = quantize_u8((s[ch] * da_n).max(d[ch] * sa_n) + s[ch] * inv_da + d[ch] * inv_sa);
                }
                dst[3] = quantize_u8(s[3] + d[3] * inv_sa);
            }
            Self::DstOver => {
                for ch in 0..4 {
                    dst[ch] = quantize_u8(s[ch] * inv_da + d[ch]);
                }
            }
            Self::SrcAtop => {
                for ch in 0..3 {
                    dst[ch] = quantize_u8(s[ch] * da_n + d[ch] * inv_sa);
                }
            }
            Self::DstOut => {
                for ch in 0..4 {
                    dst[ch] = quantize_u8(d[ch] * inv_sa);
                }
            }
            Self::Xor => {
                for ch in 0..4 {
                    dst[ch] = quantize_u8(s[ch] * inv_da + d[ch] * inv_sa);
                }
            }
            Self::SrcIn => {
                for ch in 0..4 {
                    dst[ch] = quantize_u8(s[ch] * da_n);
                }
            }
            Self::DstIn => {
                let sa_n = s[3] / 255.0;
                for ch in 0..4 {
                    dst[ch] = quantize_u8(d[ch] * sa_n);
                }
            }
            Self::Clear => {
                *dst = [0; 4];
            }
            Self::Src => {
                for ch in 0..4 {
                    dst[ch] = quantize_u8(s[ch]);
                }
            }
            Self::Dst => {}
            Self::SrcOut => {
                for ch in 0..4 {
                    dst[ch] = quantize_u8(s[ch] * inv_da);
                }
            }
            Self::DstAtop => {
                let sa_n = s[3] / 255.0;
                for ch in 0..3 {
                    dst[ch] = quantize_u8(s[ch] * inv_da + d[ch] * sa_n);
                }
                dst[3] = quantize_u8(s[3]);
            }
            Self::Modulate => {
                for ch in 0..4 {
                    dst[ch] = quantize_u8(s[ch] * (d[ch] / 255.0));
                }
            }
            Self::Difference => {
                let sa_n = s[3] / 255.0;
                for ch in 0..3 {
                    dst[ch] = quantize_u8(s[ch] + d[ch] - 2.0 * (s[ch] * da_n).min(d[ch] * sa_n));
                }
                dst[3] = quantize_u8(s[3] + d[3] * inv_sa);
            }
            Self::Exclusion => {
                for ch in 0..3 {
                    dst[ch] = quantize_u8(s[ch] + d[ch] - 2.0 * s[ch] * (d[ch] / 255.0));
                }
                dst[3] = quantize_u8(s[3] + d[3] * inv_sa);
            }
            Self::Overlay
            | Self::ColorDodge
            | Self::ColorBurn
            | Self::HardLight
            | Self::SoftLight
            | Self::Hue
            | Self::Saturation
            | Self::Color
            | Self::Luminosity => {
                // Convert quantized BGRA steps to normalized RGBA (HSL luma weights are R/G/B-ordered).
                let inv = 1.0 / 255.0;
                let s_rgba = [s[2] * inv, s[1] * inv, s[0] * inv, s[3] * inv];
                let d_rgba = [d[2] * inv, d[1] * inv, d[0] * inv, da_n];
                let out = self.blend_premul_f32(s_rgba, d_rgba);
                dst[0] = quantize_u8(out[2] * 255.0);
                dst[1] = quantize_u8(out[1] * 255.0);
                dst[2] = quantize_u8(out[0] * 255.0);
                dst[3] = quantize_u8(out[3] * 255.0);
            }
        }
    }
}

#[inline]
fn overlay_ch(s: f32, sa: f32, d: f32, da: f32) -> f32 {
    let b = if 2.0 * d <= da {
        2.0 * s * d
    } else {
        sa * da - 2.0 * (da - d) * (sa - s)
    };
    b + s * (1.0 - da) + d * (1.0 - sa)
}

#[inline]
fn color_dodge_ch(s: f32, sa: f32, d: f32, da: f32) -> f32 {
    if d <= 0.0 {
        s * (1.0 - da)
    } else if s >= sa {
        sa * da + s * (1.0 - da) + d * (1.0 - sa)
    } else {
        let delta = (d * sa / (sa - s)).min(da);
        delta * sa + s * (1.0 - da) + d * (1.0 - sa)
    }
}

#[inline]
fn color_burn_ch(s: f32, sa: f32, d: f32, da: f32) -> f32 {
    if d >= da {
        sa * da + s * (1.0 - da) + d * (1.0 - sa)
    } else if s <= 0.0 {
        d * (1.0 - sa)
    } else {
        let delta = da - ((da - d) * sa / s).min(da);
        delta * sa + s * (1.0 - da) + d * (1.0 - sa)
    }
}

#[inline]
fn soft_light_ch(s: f32, sa: f32, d: f32, da: f32) -> f32 {
    if da <= 0.0 {
        return s;
    }
    let cd = (d / da).max(0.0);
    let b = if 2.0 * s <= sa {
        d * (2.0 * s + (sa - 2.0 * s) * cd)
    } else {
        let g = if cd <= 0.25 {
            ((16.0 * cd - 12.0) * cd + 4.0) * cd
        } else {
            cd.sqrt()
        };
        sa * d + (2.0 * s - sa) * da * (g - cd)
    };
    b + s * (1.0 - da) + d * (1.0 - sa)
}

#[inline]
fn hsl_lum(c: [f32; 3]) -> f32 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

#[inline]
fn hsl_sat(c: [f32; 3]) -> f32 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}

#[inline]
fn hsl_set_sat(c: [f32; 3], sat: f32) -> [f32; 3] {
    let mn = c[0].min(c[1]).min(c[2]);
    let mx = c[0].max(c[1]).max(c[2]);
    let delta = mx - mn;
    if delta > 0.0 {
        let k = sat / delta;
        [(c[0] - mn) * k, (c[1] - mn) * k, (c[2] - mn) * k]
    } else {
        [0.0; 3]
    }
}

#[inline]
fn hsl_clip_color(mut c: [f32; 3], alpha: f32) -> [f32; 3] {
    let l = hsl_lum(c);
    let mn = c[0].min(c[1]).min(c[2]);
    let mx = c[0].max(c[1]).max(c[2]);
    if mn < 0.0 && l > mn {
        let k = l / (l - mn);
        c = [l + (c[0] - l) * k, l + (c[1] - l) * k, l + (c[2] - l) * k];
    }
    if mx > alpha && mx > l {
        let k = (alpha - l) / (mx - l);
        c = [l + (c[0] - l) * k, l + (c[1] - l) * k, l + (c[2] - l) * k];
    }
    c
}

/// Premultiplied W3C/Skia non-separable HSL blend, evaluated in `alpha = sa * da`-scaled space
/// to avoid dividing by tiny alpha values.
#[inline]
fn blend_hslc(src: [f32; 4], dst: [f32; 4], flip_sat_or_lum: bool, keep_sat_from_other: bool) -> [f32; 4] {
    let sa = src[3];
    let da = dst[3];
    let alpha = sa * da;
    let sda = [src[0] * da, src[1] * da, src[2] * da];
    let dsa = [dst[0] * sa, dst[1] * sa, dst[2] * sa];
    let (base, lum_src) = if keep_sat_from_other {
        // Hue: SetLum(SetSat(src, Sat(dst)), Lum(dst))
        // Saturation: SetLum(SetSat(dst, Sat(src)), Lum(dst))
        let (hue_c, sat_c) = if flip_sat_or_lum { (dsa, sda) } else { (sda, dsa) };
        (hsl_set_sat(hue_c, hsl_sat(sat_c)), dsa)
    } else if flip_sat_or_lum {
        // Luminosity: SetLum(dst, Lum(src))
        (dsa, sda)
    } else {
        // Color: SetLum(src, Lum(dst))
        (sda, dsa)
    };
    let shift = hsl_lum(lum_src) - hsl_lum(base);
    let r = hsl_clip_color([base[0] + shift, base[1] + shift, base[2] + shift], alpha);
    let inv_sa = 1.0 - sa;
    let inv_da = 1.0 - da;
    [
        r[0] + dst[0] * inv_sa + src[0] * inv_da,
        r[1] + dst[1] * inv_sa + src[1] * inv_da,
        r[2] + dst[2] * inv_sa + src[2] * inv_da,
        sa + da * inv_sa,
    ]
}

impl From<Blend> for BlendMode {
    #[inline]
    fn from(blend: Blend) -> Self {
        match blend {
            Blend::SourceOver => Self::Normal,
            Blend::PlusLighter => Self::PlusLighter,
        }
    }
}

#[cfg(test)]
#[path = "blend_mode_tests.rs"]
mod blend_mode_tests;