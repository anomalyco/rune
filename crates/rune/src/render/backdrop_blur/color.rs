//! Explicit color-space, transfer-encoding, extended-linear range, premultiplied-alpha, and
//! painter-order prefix contracts for in-window backdrop snapshots (`El::backdrop_blur`).
//!
//! Every backdrop snapshot is tagged with its exact [`PainterPrefixKey`] and
//! [`ColorTransferPolicy`] (`BackdropPrefixSpec`). Snapshots are shared only across records that
//! observe the same painter-order prefix and color contract, preventing stale reads across
//! intervening draws, accidental SDR clamping on float/HDR (`Rgba16Float`) surfaces, and
//! double-gamma encoding on sRGB surfaces.

use crate::render::instance::shader_consts;

/// Premultiplied-alpha contract of texels stored inside a backdrop snapshot and its blur pyramid.
///
/// Rune always stores premultiplied RGBA in render passes so bilinear and Jimenez 13-tap
/// filtering conserve energy without darkening translucent edges.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AlphaContract {
    /// RGB channels are premultiplied by alpha (`[r * a, g * a, b * a, a]`, `a` in `0.0..=1.0`).
    /// Translucent targets composite with two-pass destination attenuation (`erase` + `add`) for
    /// exact `mix(dst, blurred, cov)`.
    #[default]
    Premultiplied,
    /// RGB channels are premultiplied and every destination pixel is guaranteed to have `a == 1.0`,
    /// allowing single-pass `SourceOver` compositing.
    PremultipliedOpaque,
}

impl AlphaContract {
    /// Whether every pixel in the source snapshot is guaranteed to have `alpha == 1.0`.
    #[inline]
    pub const fn is_opaque(self) -> bool {
        matches!(self, Self::PremultipliedOpaque)
    }

    /// Always `true`: Rune backdrop snapshots always store premultiplied RGB channels.
    #[inline]
    pub const fn is_premultiplied(self) -> bool {
        true
    }
}

/// Primaries and display color-space family of a backdrop snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BackdropColorSpace {
    /// Standard sRGB / Rec. 709 D65 primaries bounded to SDR `[0.0, 1.0]`.
    Srgb,
    /// Extended sRGB D65 primaries in linear light (`ExtendedSrgbLinear` / scRGB): preserves
    /// negative wide-gamut values (Display P3 / Rec. 2020) and `> 1.0` EDR highlights.
    ExtendedSrgbLinear,
    /// Extended sRGB D65 primaries with sign-preserving IEC 61966-2-1 gamma transfer
    /// (`ExtendedSrgb` / `WideColorBlend::Srgb`): preserves negative wide-gamut values and
    /// `> 1.0` EDR highlights while blending in gamma space.
    ExtendedSrgb,
}

/// Transfer encoding of texels inside a backdrop source texture when sampled and written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TransferEncoding {
    /// Hardware-decoded `*Srgb` 8-bit unorm (`Rgba8UnormSrgb` / `Bgra8UnormSrgb`): stored
    /// gamma-encoded in `[0, 1]`, decoded to linear on sample and encoded back to sRGB on write.
    SrgbHardwareLinear,
    /// Software gamma-encoded sRGB in normalized non-sRGB storage (`Rgba8Unorm` / `Bgra8Unorm`
    /// with `srgb_blend == true`): filtering runs directly in gamma space, matching CSS and Core
    /// Animation SDR appearance verbatim.
    SrgbGamma,
    /// Linear light stored directly in normalized non-sRGB storage (`*Unorm` with
    /// `srgb_blend == false` or `Rgb10a2Unorm`) bounded to `[0, 1]`.
    NormalizedLinear,
    /// Extended-range linear light in floating-point storage (`Rgba16Float` / `Rgba32Float` with
    /// `srgb_blend == false`): negative wide-gamut primaries and `> 1.0` EDR highlights pass
    /// through unclamped.
    ExtendedLinear,
    /// Extended-range sign-preserving gamma sRGB in floating-point storage (`Rgba16Float` /
    /// `Rgba32Float` with `srgb_blend == true`): negative wide-gamut primaries and `> 1.0` EDR
    /// highlights pass through unclamped.
    ExtendedSrgbGamma,
}

impl TransferEncoding {
    /// Whether shader samples and weighted filter sums operate in linear light.
    #[inline]
    pub const fn is_linear_light(self) -> bool {
        matches!(
            self,
            Self::SrgbHardwareLinear | Self::NormalizedLinear | Self::ExtendedLinear
        )
    }

    /// Whether values outside `[0.0, 1.0]` (negative wide-gamut and `> 1.0` EDR) are preserved.
    #[inline]
    pub const fn is_extended_range(self) -> bool {
        matches!(self, Self::ExtendedLinear | Self::ExtendedSrgbGamma)
    }

    /// Whether the GPU texture format applies hardware sRGB decode on sample and encode on write.
    #[inline]
    pub const fn is_hardware_srgb(self) -> bool {
        matches!(self, Self::SrgbHardwareLinear)
    }
}

/// Complete color-space, transfer-encoding, numeric-range, and alpha contract for a backdrop
/// snapshot and its blur pyramid.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ColorTransferPolicy {
    /// Pixel format of the copied backdrop source texture.
    pub source_format: wgpu::TextureFormat,
    /// Color-space family of the snapshot's D65 primaries.
    pub color_space: BackdropColorSpace,
    /// Transfer encoding of stored texels.
    pub transfer: TransferEncoding,
    /// Premultiplied-alpha contract of stored texels.
    pub alpha: AlphaContract,
    /// Renderer's `srgb_blend` flag recorded explicitly so mismatched overrides (such as
    /// `srgb_blend == true` with an `*Srgb` format) never alias distinct contracts.
    pub srgb_blend: bool,
    /// Whether channels outside `[0.0, 1.0]` must flow through filtering unclamped.
    pub extended_range: bool,
}

impl ColorTransferPolicy {
    /// Derives the canonical [`ColorTransferPolicy`] for a pass targeting `source_format` under
    /// `srgb_blend` and destination opacity `opaque`.
    #[inline]
    pub const fn from_format(
        source_format: wgpu::TextureFormat,
        srgb_blend: bool,
        opaque: bool,
    ) -> Self {
        use wgpu::TextureFormat as F;
        let alpha = if opaque {
            AlphaContract::PremultipliedOpaque
        } else {
            AlphaContract::Premultiplied
        };
        let (color_space, transfer) = match source_format {
            F::Rgba16Float | F::Rgba32Float => {
                if srgb_blend {
                    (
                        BackdropColorSpace::ExtendedSrgb,
                        TransferEncoding::ExtendedSrgbGamma,
                    )
                } else {
                    (
                        BackdropColorSpace::ExtendedSrgbLinear,
                        TransferEncoding::ExtendedLinear,
                    )
                }
            }
            F::Rgba8UnormSrgb | F::Bgra8UnormSrgb => (
                BackdropColorSpace::Srgb,
                TransferEncoding::SrgbHardwareLinear,
            ),
            _ => {
                if srgb_blend {
                    (BackdropColorSpace::Srgb, TransferEncoding::SrgbGamma)
                } else {
                    (BackdropColorSpace::Srgb, TransferEncoding::NormalizedLinear)
                }
            }
        };
        Self {
            source_format,
            color_space,
            transfer,
            alpha,
            srgb_blend,
            extended_range: transfer.is_extended_range(),
        }
    }

    /// Derives the canonical [`ColorTransferPolicy`] for a configured native surface whose
    /// explicit [`wgpu::SurfaceColorSpace`] is known.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub const fn from_surface(
        source_format: wgpu::TextureFormat,
        surface_color_space: wgpu::SurfaceColorSpace,
        srgb_blend: bool,
        opaque: bool,
    ) -> Self {
        if matches!(
            source_format,
            wgpu::TextureFormat::Rgba16Float | wgpu::TextureFormat::Rgba32Float
        ) {
            match surface_color_space {
                wgpu::SurfaceColorSpace::ExtendedSrgbLinear => {
                    return Self::from_format(source_format, false, opaque);
                }
                wgpu::SurfaceColorSpace::ExtendedSrgb => {
                    return Self::from_format(source_format, true, opaque);
                }
                _ => {}
            }
        }
        Self::from_format(source_format, srgb_blend, opaque)
    }

    /// Returns whether two policies describe the exact same snapshot contract and may share one
    /// backdrop copy and encoded blur pyramid.
    #[inline]
    pub fn can_share_snapshot(self, other: Self) -> bool {
        self == other
    }

    /// Ensures extended-range policies always resolve to a floating-point pyramid format
    /// (`Rgba16Float`) rather than truncating to 8-bit SDR; SDR policies keep
    /// `fallback_layer_format` so 4 B/px residency stays unchanged.
    #[inline]
    pub const fn pyramid_format(
        self,
        fallback_layer_format: wgpu::TextureFormat,
    ) -> wgpu::TextureFormat {
        if self.extended_range
            && !matches!(
                fallback_layer_format,
                wgpu::TextureFormat::Rgba16Float | wgpu::TextureFormat::Rgba32Float
            )
        {
            wgpu::TextureFormat::Rgba16Float
        } else {
            fallback_layer_format
        }
    }

    /// Nominal SDR diffuse reference white level in linear EDR units (`1.0`).
    #[inline]
    pub const fn sdr_reference_white(self) -> f32 {
        1.0
    }

    /// Whether negative wide-gamut channels (such as out-of-sRGB Display P3 primaries) survive
    /// without clamping.
    #[inline]
    pub const fn preserves_negative_gamut(self) -> bool {
        self.extended_range
    }

    /// Whether extended highlights above `1.0` (EDR/HDR) survive without SDR clamping.
    #[inline]
    pub const fn preserves_edr_highlights(self) -> bool {
        self.extended_range
    }
}

/// Identifies the exact painter-order prefix captured by a backdrop snapshot inside a render pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PainterPrefixKey {
    /// `None` for the root frame pass, `Some(layer_idx)` for an isolated layer pass.
    pub target: Option<u32>,
    /// Instance index where the pass splits to snapshot everything painted before it.
    pub split_at: u32,
    /// Inclusive last member instance index whose optical region matches the snapshot at
    /// `split_at` (zero overlapping intervening writes).
    pub last_at: u32,
    /// Number of blur records sharing this prefix snapshot.
    pub member_count: u32,
}

/// Full immutable contract tagging one planned backdrop snapshot batch.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BackdropPrefixSpec {
    /// Exact painter-order prefix key captured at `prefix.split_at`.
    pub prefix: PainterPrefixKey,
    /// Source format, color space, transfer encoding, range, and premultiplied-alpha contract.
    pub color: ColorTransferPolicy,
    /// Union of clipped composite bounds (`[x0, y0, x1, y1]`) in window device pixels.
    pub clip_rect: [f32; 4],
    /// Union of copied source sample regions (`[x0, y0, x1, y1]`), expanded by each record's
    /// optical sample reach and clamped to the viewport.
    pub copy_region: [f32; 4],
    /// Maximum optical sample reach (`3σ + 2`, device pixels) across members of this batch.
    pub max_sample_reach: f32,
}

impl BackdropPrefixSpec {
    /// Returns `true` only when `self` and `other` share the exact same painter-order prefix AND
    /// color transfer contract.
    #[inline]
    pub fn can_share_with(&self, other: &Self) -> bool {
        self.prefix == other.prefix && self.color.can_share_snapshot(other.color)
    }
}

/// Runtime key stored on [`crate::render::pass::OpenPass`] identifying the snapshot currently
/// resident in the shared blur pyramid for that pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::render) struct BackdropSnapshotKey {
    pub(in crate::render) batch: u32,
    pub(in crate::render) prefix: PainterPrefixKey,
    pub(in crate::render) color: ColorTransferPolicy,
}

/// Optical sample reach (`3σ + 2` device pixels) around a blurred rect, clamped at `max_sigma`.
/// Negative `sigma` clamps cleanly to `2.0` px (bilinear edge guard).
#[inline]
pub(in crate::render) fn optical_reach(sigma: f32, max_sigma: f32) -> f32 {
    sigma.clamp(0.0, max_sigma.max(0.0)) * 3.0 + 2.0
}

/// Jimenez 13-tap downsample kernel (`backdrop_blur.wgsl::fs_down` and
/// `backdrop_blur_down.wgsl::cs_down`), summing with the exact weights derived into
/// `rune_paint::shader_consts` and preserving negative wide-gamut and `> 1.0` EDR values.
///
/// Tap order `[a, b, c, d, e, f, g, h, i, j, k, l, m]`:
/// - Row `-2`: `a (-2,-2)`, `b (0,-2)`, `c (+2,-2)`
/// - Row `-1`: `d (-1,-1)`, `e (+1,-1)`
/// - Row `0`:  `f (-2, 0)`, `g (0, 0)`, `h (+2, 0)`
/// - Row `+1`: `i (-1,+1)`, `j (+1,+1)`
/// - Row `+2`: `k (-2,+2)`, `l (0,+2)`, `m (+2,+2)`
#[inline]
pub(in crate::render) fn jimenez_down13(taps: [[f32; 4]; 13]) -> [f32; 4] {
    let [a, b, c, d, e, f, g, h, i, j, k, l, m] = taps;
    let inner = shader_consts::BACKDROP_DOWN_INNER_WEIGHT;
    let outer = shader_consts::BACKDROP_DOWN_OUTER_WEIGHT;
    std::array::from_fn(|ch| {
        (d[ch] + e[ch] + i[ch] + j[ch]) * inner
            + (a[ch] + b[ch] + g[ch] + f[ch]) * outer
            + (b[ch] + c[ch] + h[ch] + g[ch]) * outer
            + (f[ch] + g[ch] + l[ch] + k[ch]) * outer
            + (g[ch] + h[ch] + m[ch] + l[ch]) * outer
    })
}

/// 9-tap tent upsample kernel crossfaded with `fine` (`backdrop_blur.wgsl::fs_up`), preserving
/// extended-range channels without clamping.
///
/// Tap order `[tl, t, tr, l, c, r, bl, b, br]` around the sample position.
#[cfg(test)]
#[inline]
pub(super) fn tent_up9(taps: [[f32; 4]; 9], fine: [f32; 4], share: f32) -> [f32; 4] {
    let [tl, t, tr, l, c, r, bl, b, br] = taps;
    let cw = shader_consts::BACKDROP_UP_CENTER_WEIGHT;
    let aw = shader_consts::BACKDROP_UP_AXIAL_WEIGHT;
    let div = shader_consts::BACKDROP_UP_DIVISOR;
    std::array::from_fn(|ch| {
        let up = (c[ch] * cw
            + (r[ch] + l[ch] + b[ch] + t[ch]) * aw
            + (br[ch] + tl[ch] + tr[ch] + bl[ch]))
            / div;
        fine[ch] * (1.0 - share) + up * share
    })
}

/// Premultiplies straight RGBA without clamping negative wide-gamut or `> 1.0` EDR RGB channels.
/// Alpha clamps to `[0.0, 1.0]`; zero or non-positive alpha produces `[0.0; 4]`.
#[cfg(test)]
#[inline]
pub(super) fn premultiply([r, g, b, a]: [f32; 4]) -> [f32; 4] {
    let a = a.clamp(0.0, 1.0);
    if a <= 0.0 {
        [0.0; 4]
    } else {
        [r * a, g * a, b * a, a]
    }
}

/// Recovers straight RGBA from premultiplied RGBA without clamping extended RGB channels.
#[cfg(test)]
#[inline]
pub(super) fn unpremultiply([r, g, b, a]: [f32; 4]) -> [f32; 4] {
    if a <= 0.0 {
        [0.0; 4]
    } else {
        [r / a, g / a, b / a, a]
    }
}

/// Rounds an `f32` to IEEE-754 binary16 (round-to-nearest-even) and returns the reconstructed
/// `f32`, preserving negative wide-gamut values and `> 1.0` EDR highlights up to `65504.0`.
#[cfg(test)]
pub(super) fn quantize_f16(v: f32) -> f32 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let frac = bits & 0x007f_ffff;
    let h = if exp == 0xff {
        if frac == 0 {
            sign | 0x7c00
        } else {
            sign | 0x7e00 | ((frac >> 13) as u16)
        }
    } else {
        let h_exp = exp - 127 + 15;
        if h_exp >= 31 {
            sign | 0x7c00
        } else if h_exp <= 0 {
            if h_exp < -10 {
                sign
            } else {
                let sig = 0x0080_0000 | frac;
                let shift = (14 - h_exp) as u32;
                let mant = sig >> shift;
                let rem = sig & ((1u32 << shift) - 1);
                let half = 1u32 << (shift - 1);
                let round_up = rem > half || (rem == half && (mant & 1) != 0);
                sign | ((mant + u32::from(round_up)) as u16)
            }
        } else {
            let mant = frac >> 13;
            let rem = frac & 0x1fff;
            let round_up = rem > 0x1000 || (rem == 0x1000 && (mant & 1) != 0);
            let rounded = mant + u32::from(round_up);
            if rounded == 0x400 {
                sign | (((h_exp + 1) as u16) << 10)
            } else {
                sign | ((h_exp as u16) << 10) | (rounded as u16)
            }
        }
    };
    crate::render::f16_bits_to_f32(h)
}

#[cfg(test)]
#[inline]
fn quantize_unorm8(v: f32) -> f32 {
    (v.clamp(0.0, 1.0) * 255.0).round() / 255.0
}

/// CPU reference: encodes a straight extended-linear sRGB sample into the stored premultiplied
/// texel representation of `policy` (including hardware sRGB encoding / unorm8 or binary16
/// quantization).
#[cfg(test)]
pub(super) fn encode_for_policy(
    straight_linear: [f32; 4],
    policy: ColorTransferPolicy,
) -> [f32; 4] {
    use rune_core::color::{extended_srgb_encode, srgb_encode};
    let [r, g, b, a] = straight_linear;
    let a = a.clamp(0.0, 1.0);
    match policy.transfer {
        TransferEncoding::ExtendedLinear => premultiply([r, g, b, a]).map(quantize_f16),
        TransferEncoding::ExtendedSrgbGamma => premultiply([
            extended_srgb_encode(r),
            extended_srgb_encode(g),
            extended_srgb_encode(b),
            a,
        ])
        .map(quantize_f16),
        TransferEncoding::SrgbHardwareLinear => {
            let pm = premultiply([r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0), a]);
            [
                quantize_unorm8(srgb_encode(pm[0].clamp(0.0, 1.0))),
                quantize_unorm8(srgb_encode(pm[1].clamp(0.0, 1.0))),
                quantize_unorm8(srgb_encode(pm[2].clamp(0.0, 1.0))),
                quantize_unorm8(pm[3]),
            ]
        }
        TransferEncoding::SrgbGamma => {
            let enc = [r, g, b].map(|c| srgb_encode(c.clamp(0.0, 1.0)));
            premultiply([enc[0], enc[1], enc[2], a]).map(quantize_unorm8)
        }
        TransferEncoding::NormalizedLinear => {
            premultiply([r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0), a])
                .map(quantize_unorm8)
        }
    }
}

/// CPU reference: samples a stored texel the way `textureSampleLevel` returns it to a filter pass
/// (hardware-decodes `*Srgb` RGB while keeping alpha linear; leaves all other formats verbatim).
#[cfg(test)]
pub(super) fn sample_in_filter_space(stored: [f32; 4], policy: ColorTransferPolicy) -> [f32; 4] {
    match policy.transfer {
        TransferEncoding::SrgbHardwareLinear => [
            rune_core::color::srgb_decode(stored[0].clamp(0.0, 1.0)),
            rune_core::color::srgb_decode(stored[1].clamp(0.0, 1.0)),
            rune_core::color::srgb_decode(stored[2].clamp(0.0, 1.0)),
            stored[3].clamp(0.0, 1.0),
        ],
        _ => stored,
    }
}

/// CPU reference: writes a filtered premultiplied RGBA sample back into the storage format of
/// `policy` (without clamping extended float channels).
#[cfg(test)]
pub(super) fn store_from_filter_space(filtered: [f32; 4], policy: ColorTransferPolicy) -> [f32; 4] {
    match policy.transfer {
        TransferEncoding::ExtendedLinear | TransferEncoding::ExtendedSrgbGamma => {
            filtered.map(quantize_f16)
        }
        TransferEncoding::SrgbHardwareLinear => [
            quantize_unorm8(rune_core::color::srgb_encode(filtered[0].clamp(0.0, 1.0))),
            quantize_unorm8(rune_core::color::srgb_encode(filtered[1].clamp(0.0, 1.0))),
            quantize_unorm8(rune_core::color::srgb_encode(filtered[2].clamp(0.0, 1.0))),
            quantize_unorm8(filtered[3]),
        ],
        TransferEncoding::SrgbGamma | TransferEncoding::NormalizedLinear => {
            filtered.map(quantize_unorm8)
        }
    }
}

/// CPU reference: decodes a stored premultiplied texel back to straight extended-linear sRGB.
#[cfg(test)]
pub(super) fn decode_from_policy(stored: [f32; 4], policy: ColorTransferPolicy) -> [f32; 4] {
    use rune_core::color::{extended_srgb_decode, srgb_decode};
    match policy.transfer {
        TransferEncoding::ExtendedLinear | TransferEncoding::NormalizedLinear => {
            unpremultiply(stored)
        }
        TransferEncoding::SrgbHardwareLinear => {
            unpremultiply(sample_in_filter_space(stored, policy))
        }
        TransferEncoding::ExtendedSrgbGamma => {
            let [r, g, b, a] = unpremultiply(stored);
            [
                extended_srgb_decode(r),
                extended_srgb_decode(g),
                extended_srgb_decode(b),
                a,
            ]
        }
        TransferEncoding::SrgbGamma => {
            let [r, g, b, a] = unpremultiply(stored);
            [
                srgb_decode(r.clamp(0.0, 1.0)),
                srgb_decode(g.clamp(0.0, 1.0)),
                srgb_decode(b.clamp(0.0, 1.0)),
                a,
            ]
        }
    }
}

#[cfg(test)]
#[path = "color_tests.rs"]
mod tests;
