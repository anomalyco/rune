//! CICP (`colr` `nclx` and AV1 sequence-header) colour metadata, MIAF/AVIF precedence, wide-gamut
//! `ColorGamut` routing, and HDR PQ/HLG (plus linear) SDR tone mapping for native AVIF decoding.
//!
//! Compiles unconditionally whenever `avif` is built (including test builds with `avif` disabled
//! and builds with `icc` disabled) with zero `unsafe` code and zero external dependencies.
#![forbid(unsafe_code)]

use crate::ColorGamut;
use crate::color_info::{
    DEFAULT_HDR_PEAK_NITS, PQ_PEAK_NITS, SDR_REFERENCE_WHITE_NITS, pq_eotf, pq_inv_eotf,
};

/// ITU-T H.273 `Unspecified` code point shared by primaries, transfer, and matrix fields.
pub(super) const CICP_UNSPECIFIED: u16 = 2;

/// ITU-T H.273 colour primaries codes supported natively.
pub(super) const CICP_CP_BT709: u16 = 1;
pub(super) const CICP_CP_BT2020: u16 = 9;
pub(super) const CICP_CP_DISPLAY_P3: u16 = 12;

/// ITU-T H.273 transfer characteristics codes handled by AVIF decoding.
pub(super) const CICP_TC_BT709: u16 = 1;
pub(super) const CICP_TC_BT601: u16 = 6;
pub(super) const CICP_TC_LINEAR: u16 = 8;
pub(super) const CICP_TC_SRGB: u16 = 13;
pub(super) const CICP_TC_BT2020_10: u16 = 14;
pub(super) const CICP_TC_BT2020_12: u16 = 15;
pub(super) const CICP_TC_PQ: u16 = 16;
pub(super) const CICP_TC_HLG: u16 = 18;

/// ITU-T H.273 identity (GBR) matrix coefficients code.
const CICP_MC_IDENTITY: u16 = 0;

/// Maximum number of AV1 OBUs scanned before giving up on locating a sequence header.
const MAX_AV1_OBUS: usize = 4_096;

/// Scale factor matching `rune-media-surface`'s BT.2100 1000 `cd/m²` nominal display HLG OOTF
/// (`γ = 1.2`) so neutral 75% HLG equals linear EDR `1.0` (`203 cd/m²`).
const HLG_PEAK_SCALE: f32 = 4.922_419;
const HLG_A: f32 = 0.178_832_77;
const HLG_B: f32 = 0.284_668_92;
const HLG_C: f32 = 0.559_910_7;

/// Coding-independent code points (CICP, ITU-T H.273 / ISO/IEC 23091-4) from a container `colr`
/// `nclx` box or an AV1 sequence header `color_config`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct NclxColor {
    pub(super) color_primaries: u16,
    pub(super) transfer_characteristics: u16,
    pub(super) matrix_coefficients: u16,
    pub(super) full_range: bool,
}

impl Default for NclxColor {
    fn default() -> Self {
        Self::UNSPECIFIED
    }
}

impl NclxColor {
    /// Unspecified CICP descriptor (`2/2/2`, limited range).
    pub(super) const UNSPECIFIED: Self = Self {
        color_primaries: CICP_UNSPECIFIED,
        transfer_characteristics: CICP_UNSPECIFIED,
        matrix_coefficients: CICP_UNSPECIFIED,
        full_range: false,
    };

    /// Converts a container-parsed [`rune_avif_parse::NclxColor`].
    #[cfg(all(
        feature = "avif",
        not(any(
            target_arch = "arm",
            all(target_arch = "wasm32", target_os = "unknown")
        ))
    ))]
    #[inline]
    pub(super) const fn from_parsed(n: rune_avif_parse::NclxColor) -> Self {
        Self {
            color_primaries: n.color_primaries,
            transfer_characteristics: n.transfer_characteristics,
            matrix_coefficients: n.matrix_coefficients,
            full_range: n.full_range,
        }
    }

    /// Maps sRGB-transfer (or unspecified-transfer) primaries to a [`ColorGamut`] via
    /// `icc::cicp_gamut` when stored samples can be preserved without transfer normalization.
    ///
    /// Expects decoded full-range RGB (after YCbCr conversion), so `matrix = 0` and
    /// `full_range = true` are passed to `icc::cicp_gamut`, matching HEIF `nclx` handling.
    /// BT.709/BT.601/BT.2020 transfers (`1`/`6`/`14`/`15`) return `None` here so [`Self::action`]
    /// normalizes them to the sRGB transfer required by [`ColorGamut`].
    #[inline]
    pub(super) fn sdr_gamut(self) -> Option<ColorGamut> {
        let primaries = u8::try_from(self.color_primaries).ok()?;
        match self.transfer_characteristics {
            CICP_TC_SRGB | CICP_UNSPECIFIED => crate::icc::cicp_gamut(primaries, 13, 0, true),
            _ => None,
        }
    }

    /// Returns `true` when this descriptor names the exact sRGB transfer (`13`) with a wide gamut
    /// (`DisplayP3` or `Bt2020`) that Rune preserves without CPU gamut conversion.
    #[cfg(any(test, target_vendor = "apple"))]
    #[inline]
    pub(super) fn is_preserved_srgb_transfer_wide_gamut(self) -> bool {
        self.transfer_characteristics == CICP_TC_SRGB
            && matches!(
                self.sdr_gamut(),
                Some(ColorGamut::DisplayP3 | ColorGamut::Bt2020)
            )
    }

    /// Selects the colour-handling action when no embedded ICC profile (`prof`/`rICC`) is present.
    #[inline]
    pub(super) fn action(self) -> ColorAction {
        let transfer = match self.transfer_characteristics {
            CICP_TC_PQ => Some(TransferKind::Pq),
            CICP_TC_HLG => Some(TransferKind::Hlg),
            CICP_TC_LINEAR => Some(TransferKind::Linear),
            CICP_TC_BT709 | CICP_TC_BT601 | CICP_TC_BT2020_10 | CICP_TC_BT2020_12 => {
                Some(TransferKind::Bt709)
            }
            _ => None,
        };
        if let Some(transfer) = transfer {
            let primaries = match self.color_primaries {
                CICP_CP_DISPLAY_P3 => ColorGamut::DisplayP3,
                CICP_CP_BT2020 => ColorGamut::Bt2020,
                _ => ColorGamut::Srgb,
            };
            return ColorAction::Transform(ColorTransform::new(primaries, transfer));
        }
        match self.sdr_gamut() {
            Some(gamut @ (ColorGamut::DisplayP3 | ColorGamut::Bt2020)) => {
                ColorAction::PreserveGamut(gamut)
            }
            Some(ColorGamut::Srgb) | None => ColorAction::SrgbFastPath,
        }
    }

    /// Applies this CICP descriptor in place to straight-alpha full-range RGBA8 pixels and returns
    /// their resulting [`ColorGamut`]. Used for backends that decode to 8-bit RGB without running
    /// colour management (such as `libheif`, WIC, or re-tagged Apple `CGImage` outputs).
    pub(super) fn apply_rgba8(self, rgba: &mut [u8]) -> ColorGamut {
        match self.action() {
            ColorAction::SrgbFastPath => ColorGamut::Srgb,
            ColorAction::PreserveGamut(gamut) => gamut,
            ColorAction::Transform(tf) => {
                tf.apply_rgba8_in_place(rgba);
                tf.output_gamut()
            }
        }
    }
}

/// Colour-handling plan derived from resolved CICP code points when no ICC profile is present.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum ColorAction {
    /// Keep the existing integer sRGB RGBA8 path with zero extra per-pixel work.
    SrgbFastPath,
    /// Keep sRGB-transfer RGBA8 bytes and tag them with their wide [`ColorGamut`].
    PreserveGamut(ColorGamut),
    /// Evaluate transfer (normalizing BT.709-family transfers to sRGB while preserving SDR
    /// primaries, or tone-mapping HDR/linear to SDR sRGB) in float before 8-bit quantization.
    Transform(ColorTransform),
}

/// Non-sRGB transfer function requiring floating-point evaluation before 8-bit quantization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TransferKind {
    Bt709,
    Linear,
    Pq,
    Hlg,
}

/// Resolves effective CICP metadata under MIAF/AVIF precedence: container `colr` `nclx` overrides
/// the AV1 sequence header, falling back per field when `nclx` specifies `2` (`Unspecified`).
#[inline]
pub(super) fn resolve_cicp(nclx: Option<NclxColor>, seq_hdr: Option<NclxColor>) -> NclxColor {
    let pick = |primary: u16, fallback: Option<u16>| -> u16 {
        if primary != CICP_UNSPECIFIED {
            primary
        } else {
            fallback.unwrap_or(CICP_UNSPECIFIED)
        }
    };
    match nclx {
        Some(n) => NclxColor {
            color_primaries: pick(n.color_primaries, seq_hdr.map(|s| s.color_primaries)),
            transfer_characteristics: pick(
                n.transfer_characteristics,
                seq_hdr.map(|s| s.transfer_characteristics),
            ),
            matrix_coefficients: pick(
                n.matrix_coefficients,
                seq_hdr.map(|s| s.matrix_coefficients),
            ),
            full_range: n.full_range,
        },
        None => seq_hdr.unwrap_or(NclxColor::UNSPECIFIED),
    }
}

/// Precomputed ITU-R BT.2390-10 §5.4.1 Hermite spline EETF parameters for mapping linear EDR
/// (`1.0 == 203 cd/m²`) to SDR (`1.0`) at a fixed nominal content peak luminance.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Bt2390Sdr {
    src_max_pq: f32,
    max_lum: f32,
    ks: f32,
}

impl Bt2390Sdr {
    const UNUSED: Self = Self {
        src_max_pq: 0.0,
        max_lum: 1.0,
        ks: 1.0,
    };

    fn new(content_peak_nits: f32) -> Self {
        let peak = if content_peak_nits.is_finite() && content_peak_nits > 0.0 {
            content_peak_nits.clamp(SDR_REFERENCE_WHITE_NITS, PQ_PEAK_NITS)
        } else {
            DEFAULT_HDR_PEAK_NITS
        };
        let src_max_pq = pq_inv_eotf((peak / PQ_PEAK_NITS).min(1.0));
        let dst_max_pq = pq_inv_eotf((SDR_REFERENCE_WHITE_NITS / PQ_PEAK_NITS).min(1.0));
        let max_lum = if src_max_pq > 0.0 {
            dst_max_pq / src_max_pq
        } else {
            0.0
        };
        let ks = (1.5 * max_lum - 0.5).max(0.0);
        Self {
            src_max_pq,
            max_lum,
            ks,
        }
    }

    #[inline]
    fn map_edr(self, e_edr: f32) -> f32 {
        if e_edr <= 0.0 || e_edr.is_nan() || self.src_max_pq <= 0.0 {
            return 0.0;
        }
        let e_pq = pq_inv_eotf((e_edr * (SDR_REFERENCE_WHITE_NITS / PQ_PEAK_NITS)).min(1.0));
        let e_norm = (e_pq / self.src_max_pq).min(1.0);
        let e2 = if e_norm <= self.ks || self.ks >= 1.0 {
            e_norm
        } else {
            let t = (e_norm - self.ks) / (1.0 - self.ks);
            let t2 = t * t;
            let t3 = t2 * t;
            (2.0 * t3 - 3.0 * t2 + 1.0) * self.ks
                + (t3 - 2.0 * t2 + t) * (1.0 - self.ks)
                + (-2.0 * t3 + 3.0 * t2) * self.max_lum
        };
        (pq_eotf(e2 * self.src_max_pq) * (PQ_PEAK_NITS / SDR_REFERENCE_WHITE_NITS)).min(1.0)
    }

    /// Evaluates the EETF on `max(r, g, b)` to preserve hue/chromaticity before gamut conversion.
    #[inline]
    fn map_rgb_edr(self, rgb: [f32; 3]) -> [f32; 3] {
        let [r, g, b] = rgb.map(|c| {
            if c.is_nan() || c <= 0.0 {
                0.0
            } else {
                c.min(f32::MAX)
            }
        });
        let peak = r.max(g).max(b);
        if peak <= 0.0 {
            return [0.0; 3];
        }
        let mapped = self.map_edr(peak);
        [
            (r / peak) * mapped,
            (g / peak) * mapped,
            (b / peak) * mapped,
        ]
    }
}

/// Compiled floating-point HDR/linear transfer, BT.2390 SDR tone-map, and gamut-to-sRGB transform.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ColorTransform {
    primaries: ColorGamut,
    transfer: TransferKind,
    tonemap: Bt2390Sdr,
}

impl ColorTransform {
    pub(super) fn new(primaries: ColorGamut, transfer: TransferKind) -> Self {
        Self {
            primaries,
            transfer,
            tonemap: match transfer {
                TransferKind::Pq | TransferKind::Hlg => Bt2390Sdr::new(DEFAULT_HDR_PEAK_NITS),
                TransferKind::Bt709 | TransferKind::Linear => Bt2390Sdr::UNUSED,
            },
        }
    }

    /// Resulting [`ColorGamut`] of the sRGB-transfer RGBA8 output produced by this transform.
    #[inline]
    pub(super) const fn output_gamut(self) -> ColorGamut {
        match self.transfer {
            TransferKind::Bt709 => self.primaries,
            TransferKind::Linear | TransferKind::Pq | TransferKind::Hlg => ColorGamut::Srgb,
        }
    }

    /// Maps normalized non-linear (or linear) RGB channels in `[0, 1]` to sRGB-transfer `u8`
    /// triples (in [`Self::output_gamut`]). Non-finite and out-of-range inputs are clamped safely
    /// (`NaN` / `-Inf` -> `0`, `+Inf` -> `1`).
    #[inline]
    pub(super) fn map_rgb_to_srgb_u8(self, rgb: [f32; 3]) -> [u8; 3] {
        let clamped = rgb.map(clamp_unit);
        let mapped = match self.transfer {
            TransferKind::Bt709 => return clamped.map(bt709_to_srgb_u8),
            TransferKind::Linear => clamped,
            TransferKind::Pq => self.tonemap.map_rgb_edr(clamped.map(pq_to_linear_edr)),
            TransferKind::Hlg => self
                .tonemap
                .map_rgb_edr(hlg_to_linear_edr_rgb(clamped, self.primaries)),
        };
        let srgb_lin = match self.primaries {
            ColorGamut::Srgb => mapped,
            ColorGamut::DisplayP3 => rune_core::color::linear_p3_to_srgb(mapped),
            ColorGamut::Bt2020 => rune_core::color::linear_bt2020_to_srgb(mapped),
        };
        srgb_lin.map(linear_to_srgb_u8)
    }

    /// Unpremultiplies a premultiplied normalized RGB triple with floating-point `alpha` in
    /// `[0, 1]` before evaluating this transform, zeroing RGB when `alpha` rounds to `0` and
    /// clamping out-of-range or non-finite values.
    #[cfg(any(test, target_vendor = "apple"))]
    #[inline]
    pub(super) fn map_premul_f32_to_rgba8(self, rgb: [f32; 3], alpha: f32) -> [u8; 4] {
        let a = clamp_unit(alpha);
        let a_u8 = (a * 255.0).round() as u8;
        self.map_premul_with_alpha_u8(rgb, a, a_u8)
    }

    /// Unpremultiplies a premultiplied normalized RGB triple by `alpha` (`[0, 1]`) with a
    /// pre-rounded 8-bit `alpha_u8` before evaluating this transform.
    #[cfg_attr(
        not(any(
            test,
            all(
                feature = "avif",
                any(target_vendor = "apple", unix, windows),
                not(target_arch = "arm")
            )
        )),
        allow(dead_code)
    )]
    #[inline]
    pub(super) fn map_premul_with_alpha_u8(
        self,
        rgb: [f32; 3],
        alpha: f32,
        alpha_u8: u8,
    ) -> [u8; 4] {
        if alpha <= 0.0 || alpha.is_nan() || alpha_u8 == 0 {
            return [0, 0, 0, 0];
        }
        let straight = if alpha < 1.0 {
            rgb.map(|c| clamp_unit(c / alpha))
        } else {
            rgb
        };
        let [r, g, b] = self.map_rgb_to_srgb_u8(straight);
        [r, g, b, alpha_u8]
    }

    /// Unpremultiplies a premultiplied normalized monochrome sample by `alpha` (`[0, 1]`) with a
    /// pre-rounded 8-bit `alpha_u8` before evaluating this transform.
    #[cfg_attr(
        not(any(
            test,
            all(
                feature = "avif",
                any(unix, windows),
                not(any(target_vendor = "apple", target_arch = "arm"))
            )
        )),
        allow(dead_code)
    )]
    #[inline]
    pub(super) fn map_premul_mono_with_alpha_u8(
        self,
        luma: f32,
        alpha: f32,
        alpha_u8: u8,
    ) -> [u8; 4] {
        if alpha <= 0.0 || alpha.is_nan() || alpha_u8 == 0 {
            return [0, 0, 0, 0];
        }
        let straight = if alpha < 1.0 {
            clamp_unit(luma / alpha)
        } else {
            luma
        };
        let g = self.map_mono_to_srgb_u8(straight);
        [g, g, g, alpha_u8]
    }

    /// Maps a single normalized achromatic sample in `[0, 1]` to an SDR sRGB `u8` value.
    #[cfg_attr(
        not(any(
            test,
            all(
                feature = "avif",
                any(unix, windows),
                not(any(target_vendor = "apple", target_arch = "arm"))
            )
        )),
        allow(dead_code)
    )]
    #[inline]
    pub(super) fn map_mono_to_srgb_u8(self, luma: f32) -> u8 {
        let x = clamp_unit(luma);
        let mapped = match self.transfer {
            TransferKind::Bt709 => return bt709_to_srgb_u8(x),
            TransferKind::Linear => x,
            TransferKind::Pq => self.tonemap.map_edr(pq_to_linear_edr(x)),
            TransferKind::Hlg => {
                let scene = hlg_inv_oetf(x);
                let edr = if scene <= 0.0 {
                    0.0
                } else {
                    scene.powf(1.2) * HLG_PEAK_SCALE
                };
                self.tonemap.map_edr(edr)
            }
        };
        linear_to_srgb_u8(mapped)
    }

    /// Applies this transform in place to straight-alpha RGBA8 pixels, preserving alpha.
    pub(super) fn apply_rgba8_in_place(self, rgba: &mut [u8]) {
        const INV_255: f32 = 1.0 / 255.0;
        for px in rgba.as_chunks_mut::<4>().0 {
            let [r, g, b] = self.map_rgb_to_srgb_u8([
                f32::from(px[0]) * INV_255,
                f32::from(px[1]) * INV_255,
                f32::from(px[2]) * INV_255,
            ]);
            px[0] = r;
            px[1] = g;
            px[2] = b;
        }
    }
}

/// Applies the ITU-R BT.2390 SDR tone map to linear EDR RGB (`1.0 == 203 cd/m²`) at
/// [`DEFAULT_HDR_PEAK_NITS`], exposed for unit testing non-finite clamping and hue preservation.
#[cfg(test)]
pub(super) fn tone_map_edr_to_sdr(rgb_edr: [f32; 3]) -> [f32; 3] {
    tone_map_edr_to_sdr_at_peak(rgb_edr, DEFAULT_HDR_PEAK_NITS)
}

/// Applies the ITU-R BT.2390 SDR tone map to linear EDR RGB (`1.0 == 203 cd/m²`) at
/// `content_peak_nits`, exposed for unit testing equal-peak and peak-clamping boundaries.
#[cfg(test)]
pub(super) fn tone_map_edr_to_sdr_at_peak(rgb_edr: [f32; 3], content_peak_nits: f32) -> [f32; 3] {
    Bt2390Sdr::new(content_peak_nits).map_rgb_edr(rgb_edr)
}

#[inline]
fn clamp_unit(v: f32) -> f32 {
    if v.is_nan() || v <= 0.0 {
        0.0
    } else {
        v.min(1.0)
    }
}

#[inline]
fn pq_to_linear_edr(e: f32) -> f32 {
    pq_eotf(e) * (PQ_PEAK_NITS / SDR_REFERENCE_WHITE_NITS)
}

#[inline]
fn hlg_inv_oetf(e: f32) -> f32 {
    let x = clamp_unit(e);
    if x <= 0.5 {
        (x * x) / 3.0
    } else {
        (((x - HLG_C) / HLG_A).exp() + HLG_B) / 12.0
    }
}

#[inline]
const fn hlg_luma_weights(gamut: ColorGamut) -> [f32; 3] {
    match gamut {
        ColorGamut::Bt2020 => [0.2627, 0.6780, 0.0593],
        ColorGamut::DisplayP3 => [0.228_974_56, 0.691_738_52, 0.079_286_91],
        ColorGamut::Srgb => [0.2126, 0.7152, 0.0722],
    }
}

#[inline]
fn hlg_to_linear_edr_rgb(rgb: [f32; 3], gamut: ColorGamut) -> [f32; 3] {
    let scene = rgb.map(hlg_inv_oetf);
    let [wr, wg, wb] = hlg_luma_weights(gamut);
    let ys = wr * scene[0] + wg * scene[1] + wb * scene[2];
    if ys <= 0.0 || ys.is_nan() {
        return [0.0; 3];
    }
    let gain = ys.powf(0.2) * HLG_PEAK_SCALE;
    [scene[0] * gain, scene[1] * gain, scene[2] * gain]
}

/// ITU-R BT.709 / BT.601 / BT.2020 inverse OETF (H.273 transfers 1, 6, 14, 15), matching
/// `rune-media-surface`'s reference BT.709 decoder.
#[inline]
fn bt709_inv_oetf(e: f32) -> f32 {
    let x = clamp_unit(e);
    if x < 0.081 {
        x / 4.5
    } else {
        ((x + 0.099) / 1.099).powf(1.0 / 0.45)
    }
}

#[inline]
fn bt709_to_srgb_u8(e: f32) -> u8 {
    linear_to_srgb_u8(bt709_inv_oetf(e))
}

#[inline]
fn linear_to_srgb_u8(v: f32) -> u8 {
    let encoded = clamp_unit(rune_core::color::srgb_encode(clamp_unit(v)));
    (encoded * 255.0).round() as u8
}

/// Parses CICP colour metadata from the first `OBU_SEQUENCE_HEADER` in an AV1 bitstream
/// (AV1 specification §5.5.1–§5.5.2).
///
/// Returns `None` if no sequence header is present or any OBU header, LEB128 length, UVLC, or
/// bit-field is malformed, truncated, or exceeds [`MAX_AV1_OBUS`].
pub(super) fn parse_av1_seq_hdr_color(mut data: &[u8]) -> Option<NclxColor> {
    for _ in 0..MAX_AV1_OBUS {
        let (&b0, rest) = data.split_first()?;
        data = rest;
        if b0 & 0x80 != 0 {
            return None;
        }
        let obu_type = (b0 >> 3) & 0x0f;
        let has_extension = b0 & 0x04 != 0;
        let has_size = b0 & 0x02 != 0;
        if has_extension {
            let (_, after_ext) = data.split_first()?;
            data = after_ext;
        }
        let obu_size = if has_size {
            read_leb128(&mut data)?
        } else {
            data.len()
        };
        let (payload, remaining) = data.split_at_checked(obu_size)?;
        data = remaining;
        if obu_type == 1 {
            return parse_seq_hdr_color_payload(payload);
        }
        if data.is_empty() {
            return None;
        }
    }
    None
}

fn parse_seq_hdr_color_payload(payload: &[u8]) -> Option<NclxColor> {
    let mut b = Bits::new(payload);
    let profile = b.read_u32(3)? as u8;
    if profile > 2 {
        return None;
    }
    let still_picture = b.read_bit()?;
    let reduced = b.read_bit()?;
    if reduced && !still_picture {
        return None;
    }

    if reduced {
        b.skip(5)?;
    } else {
        let mut decoder_model_info_present = false;
        let mut buffer_delay_length = 0usize;
        if b.read_bit()? {
            b.skip(64)?;
            if b.read_bit()? {
                b.skip_uvlc()?;
            }
            decoder_model_info_present = b.read_bit()?;
            if decoder_model_info_present {
                buffer_delay_length = b.read_u32(5)? as usize + 1;
                b.skip(32 + 5 + 5)?;
            }
        }
        let display_model_info_present = b.read_bit()?;
        let op_count = b.read_u32(5)? as usize + 1;
        for _ in 0..op_count {
            b.skip(12)?;
            let level = b.read_u32(5)? as u8;
            if level > 7 {
                b.skip(1)?;
            }
            if decoder_model_info_present && b.read_bit()? {
                b.skip(buffer_delay_length * 2 + 1)?;
            }
            if display_model_info_present && b.read_bit()? {
                b.skip(4)?;
            }
        }
    }

    let width_bits = b.read_u32(4)? as usize + 1;
    let height_bits = b.read_u32(4)? as usize + 1;
    b.skip(width_bits + height_bits)?;

    if !reduced && b.read_bit()? {
        b.skip(4 + 3)?;
    }
    b.skip(3)?;
    if !reduced {
        b.skip(4)?;
        let order_hint = b.read_bit()?;
        if order_hint {
            b.skip(2)?;
        }
        let force_sct = if b.read_bit()? { 2 } else { b.read_u32(1)? };
        if force_sct > 0 && !b.read_bit()? {
            b.skip(1)?;
        }
        if order_hint {
            b.skip(3)?;
        }
    }
    b.skip(3)?;

    let high_bit_depth = b.read_bit()?;
    if profile == 2 && high_bit_depth {
        b.skip(1)?;
    }
    let monochrome = if profile != 1 { b.read_bit()? } else { false };
    let color_desc_present = b.read_bit()?;
    let (color_primaries, transfer_characteristics, matrix_coefficients) = if color_desc_present {
        (
            b.read_u32(8)? as u16,
            b.read_u32(8)? as u16,
            b.read_u32(8)? as u16,
        )
    } else {
        (CICP_UNSPECIFIED, CICP_UNSPECIFIED, CICP_UNSPECIFIED)
    };
    let full_range = if monochrome {
        b.read_bit()?
    } else if color_primaries == CICP_CP_BT709
        && transfer_characteristics == CICP_TC_SRGB
        && matrix_coefficients == CICP_MC_IDENTITY
    {
        true
    } else {
        b.read_bit()?
    };
    Some(NclxColor {
        color_primaries,
        transfer_characteristics,
        matrix_coefficients,
        full_range,
    })
}

struct Bits<'a> {
    bytes: &'a [u8],
    bit_pos: usize,
}

impl<'a> Bits<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, bit_pos: 0 }
    }

    fn read_bit(&mut self) -> Option<bool> {
        let byte = *self.bytes.get(self.bit_pos / 8)?;
        let bit = (byte >> (7 - (self.bit_pos % 8))) & 1 != 0;
        self.bit_pos = self.bit_pos.checked_add(1)?;
        Some(bit)
    }

    fn read_u32(&mut self, n: u8) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            v = (v << 1) | u32::from(self.read_bit()?);
        }
        Some(v)
    }

    fn skip(&mut self, n: usize) -> Option<()> {
        let next = self.bit_pos.checked_add(n)?;
        let total_bits = self.bytes.len().checked_mul(8)?;
        if next > total_bits {
            return None;
        }
        self.bit_pos = next;
        Some(())
    }

    fn skip_uvlc(&mut self) -> Option<()> {
        let mut zeros = 0usize;
        while !self.read_bit()? {
            zeros += 1;
            if zeros >= 32 {
                return None;
            }
        }
        self.skip(zeros)
    }
}

fn read_leb128(data: &mut &[u8]) -> Option<usize> {
    let mut val = 0u64;
    for i in 0..8u32 {
        let (&b, rest) = data.split_first()?;
        *data = rest;
        val |= u64::from(b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            if val > u64::from(u32::MAX) {
                return None;
            }
            return usize::try_from(val).ok();
        }
    }
    None
}
