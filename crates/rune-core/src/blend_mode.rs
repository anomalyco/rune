//! Hardware-expressible compositing and blend modes ([`BlendMode`]) shared by Rune's GPU
//! fixed-function `wgpu::BlendState` pipelines and `cpu_boot` premultiplied software blender.
//!
//! All equations operate on premultiplied RGBA `(Sr, Sg, Sb, Sa)` over premultiplied destination
//! `(Dr, Dg, Db, Da)`. Every variant maps directly to a portable WebGPU/Vulkan/Metal/DX12
//! fixed-function `BlendState` without custom shaders.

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
    /// Premultiplied multiply (`S * D + D * (1 - Sa)` on colour, source-over on alpha).
    /// Matches CSS `mix-blend-mode: multiply` over opaque backdrops while leaving transparent
    /// source pixels unchanged (`S = 0 => D`).
    Multiply = 2,
    /// Premultiplied screen (`S + D * (1 - S)` on colour, source-over on alpha).
    /// Algebraically exact for all source and destination opacities.
    Screen = 3,
    /// Channel-wise minimum (`min(S, D)` on colour via `BlendOperation::Min`, source-over on
    /// alpha). Because fixed-function `Min` compares raw channel values across the layer's bounds,
    /// transparent source pixels (`S = 0`) evaluate `min(0, D) = 0`.
    Darken = 4,
    /// Channel-wise maximum (`max(S, D)` on colour via `BlendOperation::Max`, source-over on
    /// alpha).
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
    /// Total number of defined [`BlendMode`] variants.
    pub const COUNT: usize = 19;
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
            _ => None,
        }
    }

    /// Returns `true` for [`Self::Normal`] (zero layer-isolation overhead).
    #[inline]
    pub const fn is_normal(self) -> bool {
        matches!(self, Self::Normal)
    }

    /// Returns `true` when exact GPU compositing needs a copy of the backdrop behind the layer
    /// (currently [`Self::Difference`]).
    #[inline]
    pub const fn reads_backdrop(self) -> bool {
        matches!(self, Self::Difference)
    }

    /// Returns `true` when compositing a fully transparent source pixel (`[0, 0, 0, 0]`) always
    /// leaves any non-negative destination pixel unchanged.
    ///
    /// Returns `false` for [`Self::Darken`] (hardware `BlendOperation::Min` evaluates
    /// `min(0, dst) = 0` on RGB channels) and for the destination-clearing modes
    /// ([`Self::SrcIn`], [`Self::DstIn`], [`Self::Clear`], [`Self::Src`], [`Self::SrcOut`],
    /// [`Self::DstAtop`], and [`Self::Modulate`]).
    #[inline]
    pub const fn preserves_transparent_source(self) -> bool {
        !matches!(
            self,
            Self::Darken
                | Self::SrcIn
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
                sr * dr + dr * inv_sa,
                sg * dg + dg * inv_sa,
                sb * db + db * inv_sa,
                sa + da * inv_sa,
            ],
            Self::Screen => [
                sr + dr * (1.0 - sr),
                sg + dg * (1.0 - sg),
                sb + db * (1.0 - sb),
                sa + da * inv_sa,
            ],
            Self::Darken => [sr.min(dr), sg.min(dg), sb.min(db), sa + da * inv_sa],
            Self::Lighten => [sr.max(dr), sg.max(dg), sb.max(db), sa + da * inv_sa],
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
                    dst[ch] = quantize_u8(s[ch] * (d[ch] / 255.0) + d[ch] * inv_sa);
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
                for ch in 0..3 {
                    dst[ch] = quantize_u8(s[ch].min(d[ch]));
                }
                dst[3] = quantize_u8(s[3] + d[3] * inv_sa);
            }
            Self::Lighten => {
                for ch in 0..3 {
                    dst[ch] = quantize_u8(s[ch].max(d[ch]));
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
        }
    }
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