//! Pixel/video colour-space metadata ([`ColorInfo`], [`Matrix`], [`Transfer`]) and SMPTE ST 2084
//! (PQ) transfer constants and scalar EOTF / inverse EOTF helpers.
//!
//! Shared between `rune`'s headless capture / HDR encode tooling and `rune-media`'s zero-copy
//! native surface pipeline so builds with `rune`'s `media` feature disabled keep the full
//! `ColorInfo` and headless capture API without linking `rune-media`.

use crate::ColorGamut;

/// ITU-R BT.2408 Table 1 diffuse reference white luminance in `cd/m²` (nits), mapped to linear `1.0`.
pub const SDR_REFERENCE_WHITE_NITS: f32 = 203.0;

/// SMPTE ST 2084 (PQ) nominal peak luminance in `cd/m²` (nits); `10_000 / 203 ≈ 49.2611` linear EDR.
pub const PQ_PEAK_NITS: f32 = 10_000.0;

/// Default HDR content peak luminance in `cd/m²` (nits) when neither MaxCLL nor mastering display
/// peak luminance metadata is present (per ITU-R BT.2408 / Chromium convention).
pub const DEFAULT_HDR_PEAK_NITS: f32 = 1000.0;

// Exact rational constants from SMPTE ST 2084-2014 / ITU-R BT.2100 Table 4.
const PQ_M1: f32 = 2610.0 / 16_384.0;
const PQ_M2: f32 = (2523.0 / 4096.0) * 128.0;
const PQ_C1: f32 = 3424.0 / 4096.0;
const PQ_C2: f32 = (2413.0 / 4096.0) * 32.0;
const PQ_C3: f32 = (2392.0 / 4096.0) * 32.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Matrix {
    Bt601,
    Bt709,
    /// ITU-R BT.2020 non-constant luminance (`Kr = 0.2627`, `Kb = 0.0593`).
    Bt2020,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transfer {
    Srgb,
    /// BT.709 SDR video transfer, decoded for display with the 1.961 gamma of Apple's
    /// CoreMedia709 ICC profile (H.273 transfer code 1/14).
    Bt709,
    Linear,
    /// SMPTE ST 2084 / ITU-R BT.2100 Perceptual Quantizer (H.273 code 16).
    /// Decodes to display-referred linear EDR normalized so `1.0 == 203 cd/m²` (BT.2408).
    Pq,
    /// ARIB STD-B67 / ITU-R BT.2100 Hybrid Log-Gamma (H.273 code 18).
    /// Decodes via the BT.2100 inverse OETF and 1000 `cd/m²` nominal OOTF (`γ = 1.2`),
    /// normalized so 75% HLG equals `1.0`.
    Hlg,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColorInfo {
    pub matrix: Matrix,
    pub transfer: Transfer,
    pub gamut: ColorGamut,
}

impl Default for ColorInfo {
    fn default() -> Self {
        Self {
            matrix: Matrix::Bt709,
            transfer: Transfer::Srgb,
            gamut: ColorGamut::Srgb,
        }
    }
}

/// SMPTE ST 2084 (PQ) EOTF: non-linear signal `e ∈ [0, 1]` → normalized luminance `[0, 1]` where
/// `1.0` equals [`PQ_PEAK_NITS`] (`10_000 cd/m²`).
#[inline]
pub fn pq_eotf(e: f32) -> f32 {
    if e <= 0.0 || e.is_nan() {
        return 0.0;
    }
    if e >= 1.0 {
        return 1.0;
    }
    let p = e.powf(1.0 / PQ_M2);
    let num = (p - PQ_C1).max(0.0);
    let den = (PQ_C2 - PQ_C3 * p).max(1e-30);
    if num <= 0.0 {
        0.0
    } else {
        (num / den).powf(1.0 / PQ_M1)
    }
}

/// SMPTE ST 2084 (PQ) inverse EOTF: normalized luminance `y ∈ [0, 1]` (`1.0 == 10_000 cd/m²`) →
/// non-linear PQ signal `[0, 1]`.
#[inline]
pub fn pq_inv_eotf(y: f32) -> f32 {
    if y <= 0.0 || y.is_nan() {
        return 0.0;
    }
    if y >= 1.0 {
        return 1.0;
    }
    let ym = y.powf(PQ_M1);
    ((PQ_C1 + PQ_C2 * ym) / (1.0 + PQ_C3 * ym)).powf(PQ_M2)
}
