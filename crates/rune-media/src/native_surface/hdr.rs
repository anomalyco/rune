//! HDR transfer functions (SMPTE ST 2084 PQ, ITU-R BT.2100 HLG), ITU-R BT.2390 EETF tone mapping,
//! and CoreVideo / HEVC SEI HDR10 metadata parsers.
//!
//! All equations mirror `video.wgsl` so CPU reference oracles (`nv12_reference`, `p010_reference`),
//! CPU SDR thumbnails (`video/nv12.rs`), and `SurfaceRenderer`'s GPU shader agree closely.

use super::{ColorGamut, Transfer};

/// ITU-R BT.2408 Table 1 diffuse reference white luminance in `cd/m²` (nits), mapped to linear `1.0`.
pub const SDR_REFERENCE_WHITE_NITS: f32 = 203.0;

/// SMPTE ST 2084 (PQ) nominal peak luminance in `cd/m²` (nits); `10_000 / 203 ≈ 49.2611` linear EDR.
pub const PQ_PEAK_NITS: f32 = 10_000.0;

/// Default HDR content peak luminance in `cd/m²` (nits) when neither MaxCLL nor mastering display
/// peak luminance metadata is present (per ITU-R BT.2408 / Chromium convention).
pub const DEFAULT_HDR_PEAK_NITS: f32 = 1000.0;

/// Scale factor mapping BT.2100 1000 `cd/m²` nominal display HLG OOTF (`γ = 1.2`) output so that
/// a 75% HLG signal equals `1.0` (`1.0 / hlg_inv_oetf(0.75).powf(1.2) ≈ 4.922419`; peak `100%`
/// HLG is `~999.25 cd/m²` when `1.0 == 203 cd/m²`).
pub(crate) const HLG_PEAK_SCALE: f32 = 4.922_419;

// Exact rational constants from SMPTE ST 2084-2014 / ITU-R BT.2100 Table 4.
const PQ_M1: f32 = 2610.0 / 16_384.0;
const PQ_M2: f32 = (2523.0 / 4096.0) * 128.0;
const PQ_C1: f32 = 3424.0 / 4096.0;
const PQ_C2: f32 = (2413.0 / 4096.0) * 32.0;
const PQ_C3: f32 = (2392.0 / 4096.0) * 32.0;

// ITU-R BT.2100-2 Table 5 HLG constants.
const HLG_A: f32 = 0.178_832_77;
const HLG_B: f32 = 0.284_668_92;
const HLG_C: f32 = 0.559_910_73;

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

/// Decodes a non-linear PQ signal `e ∈ [0, 1]` to display-referred linear EDR (`1.0 == 203 cd/m²`).
#[inline]
pub(crate) fn pq_to_linear_edr(e: f32) -> f32 {
    pq_eotf(e) * (PQ_PEAK_NITS / SDR_REFERENCE_WHITE_NITS)
}

/// ITU-R BT.2100 Table 5 HLG inverse OETF: non-linear signal `e ∈ [0, 1]` → scene-referred
/// linear light `[0, 1]`.
#[inline]
pub(crate) fn hlg_inv_oetf(e: f32) -> f32 {
    if e <= 0.0 || e.is_nan() {
        return 0.0;
    }
    let x = e.min(1.0);
    if x <= 0.5 {
        (x * x) / 3.0
    } else {
        (((x - HLG_C) / HLG_A).exp() + HLG_B) / 12.0
    }
}

/// Decodes a single achromatic HLG channel (`R = G = B = e`) through the BT.2100 inverse OETF and
/// 1000 `cd/m²` nominal display OOTF (`γ = 1.2`), normalized so `0.75` equals `1.0`.
#[inline]
pub(crate) fn hlg_to_linear_edr_scalar(e: f32) -> f32 {
    let scene = hlg_inv_oetf(e);
    if scene <= 0.0 {
        0.0
    } else {
        scene.powf(1.2) * HLG_PEAK_SCALE
    }
}

/// Source-gamut linear luminance row (D65 `Y` coefficients, summing to `1.0`) for the HLG OOTF.
#[inline]
pub(crate) const fn hlg_luma_weights(gamut: ColorGamut) -> [f32; 3] {
    match gamut {
        ColorGamut::Bt2020 => [0.2627, 0.6780, 0.0593],
        ColorGamut::DisplayP3 => [0.228_974_56, 0.691_738_52, 0.079_286_91],
        _ => [0.2126, 0.7152, 0.0722],
    }
}

/// Decodes non-linear HLG RGB (`[0, 1]`) via the BT.2100 inverse OETF and 1000 `cd/m²` nominal
/// display OOTF (`γ = 1.2`), scaled so neutral 75% HLG equals `[1.0, 1.0, 1.0]`.
#[inline]
pub fn hlg_to_linear_edr_rgb(rgb: [f32; 3], gamut: ColorGamut) -> [f32; 3] {
    let scene = rgb.map(hlg_inv_oetf);
    let [wr, wg, wb] = hlg_luma_weights(gamut);
    let ys = wr * scene[0] + wg * scene[1] + wb * scene[2];
    if ys <= 0.0 {
        return [0.0; 3];
    }
    let gain = ys.powf(0.2) * HLG_PEAK_SCALE;
    [scene[0] * gain, scene[1] * gain, scene[2] * gain]
}

/// Clamps non-finite or `< 1.0` EDR headroom factors to SDR (`1.0`).
#[inline]
pub(crate) fn sanitize_headroom(headroom: f32) -> f32 {
    if headroom.is_finite() && headroom >= 1.0 { headroom } else { 1.0 }
}

/// Clamps non-finite or non-positive peak luminance values to [`DEFAULT_HDR_PEAK_NITS`] and bounds
/// valid values to `[SDR_REFERENCE_WHITE_NITS, PQ_PEAK_NITS]`.
#[inline]
pub(crate) fn sanitize_peak_nits(peak_nits: f32) -> f32 {
    if peak_nits.is_finite() && peak_nits > 0.0 {
        peak_nits.clamp(SDR_REFERENCE_WHITE_NITS, PQ_PEAK_NITS)
    } else {
        DEFAULT_HDR_PEAK_NITS
    }
}

/// Scalar ITU-R BT.2390-10 §5.4.1 Hermite spline EETF in PQ-normalized space (`L_min = 0`).
///
/// Inputs and output are linear EDR values (`1.0 == 203 cd/m²`). When `content_edr <= target_edr`,
/// values pass through unattenuated up to `target_edr`.
#[inline]
pub(crate) fn bt2390_eetf_edr(e_edr: f32, content_edr: f32, target_edr: f32) -> f32 {
    if e_edr <= 0.0 || e_edr.is_nan() {
        return 0.0;
    }
    if content_edr <= target_edr {
        return e_edr.min(target_edr);
    }
    let src_max_pq = pq_inv_eotf((content_edr * (SDR_REFERENCE_WHITE_NITS / PQ_PEAK_NITS)).min(1.0));
    let dst_max_pq = pq_inv_eotf((target_edr * (SDR_REFERENCE_WHITE_NITS / PQ_PEAK_NITS)).min(1.0));
    if src_max_pq <= 0.0 {
        return 0.0;
    }
    let e_pq = pq_inv_eotf((e_edr * (SDR_REFERENCE_WHITE_NITS / PQ_PEAK_NITS)).min(1.0));
    let e_norm = (e_pq / src_max_pq).min(1.0);
    let max_lum = dst_max_pq / src_max_pq;
    let ks = (1.5 * max_lum - 0.5).max(0.0);
    let e2 = if e_norm <= ks || ks >= 1.0 {
        e_norm
    } else {
        let t = (e_norm - ks) / (1.0 - ks);
        let t2 = t * t;
        let t3 = t2 * t;
        (2.0 * t3 - 3.0 * t2 + 1.0) * ks
            + (t3 - 2.0 * t2 + t) * (1.0 - ks)
            + (-2.0 * t3 + 3.0 * t2) * max_lum
    };
    pq_to_linear_edr(e2 * src_max_pq).min(target_edr)
}

/// Tone-maps source-gamut linear EDR RGB (`1.0 == 203 cd/m²`) using the ITU-R BT.2390 Hermite
/// spline EETF on `max(r, g, b)` to preserve hue/chromaticity before gamut conversion.
///
/// Mirrors `tone_map_bt2390` in `video.wgsl`.
#[inline]
pub fn tone_map_bt2390(rgb: [f32; 3], content_peak_nits: f32, edr_headroom: f32) -> [f32; 3] {
    let target_edr = sanitize_headroom(edr_headroom);
    let content_edr = sanitize_peak_nits(content_peak_nits) / SDR_REFERENCE_WHITE_NITS;
    let r = rgb[0].max(0.0);
    let g = rgb[1].max(0.0);
    let b = rgb[2].max(0.0);
    let peak = r.max(g).max(b);
    if peak <= 0.0 {
        return [0.0; 3];
    }
    let mapped = bt2390_eetf_edr(peak, content_edr, target_edr);
    let scale = mapped / peak;
    [r * scale, g * scale, b * scale]
}

/// Packs `Uniforms.hdr = [content_edr, target_edr, src_max_pq, dst_max_pq]` for `video.wgsl`.
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-video"))]
#[inline]
pub(crate) fn hdr_uniform(transfer: Transfer, peak_nits: Option<f32>, effective_headroom: f32) -> [f32; 4] {
    if !matches!(transfer, Transfer::Pq | Transfer::Hlg) {
        return [1.0, 1.0, 0.0, 0.0];
    }
    let content_nits = sanitize_peak_nits(peak_nits.unwrap_or(DEFAULT_HDR_PEAK_NITS));
    let target_edr = sanitize_headroom(effective_headroom);
    let content_edr = content_nits / SDR_REFERENCE_WHITE_NITS;
    let src_max_pq = pq_inv_eotf((content_nits / PQ_PEAK_NITS).min(1.0));
    let dst_max_pq = pq_inv_eotf((target_edr * (SDR_REFERENCE_WHITE_NITS / PQ_PEAK_NITS)).min(1.0));
    [content_edr, target_edr, src_max_pq, dst_max_pq]
}

/// Decodes source-gamut RGB according to `transfer` (without tone mapping).
///
/// `Transfer::Linear` stays completely unclamped; `Transfer::Pq` and `Transfer::Hlg` clamp input
/// signal codes to `[0, 1]` and return unclamped linear EDR (`1.0 == 203 cd/m²`).
#[inline]
pub(crate) fn decode_rgb_linear(rgb: [f32; 3], transfer: Transfer, gamut: ColorGamut) -> [f32; 3] {
    match transfer {
        Transfer::Linear => rgb,
        Transfer::Hlg => hlg_to_linear_edr_rgb(rgb.map(|x| x.clamp(0.0, 1.0)), gamut),
        Transfer::Pq => rgb.map(|x| pq_to_linear_edr(x.clamp(0.0, 1.0))),
        Transfer::Srgb | Transfer::Bt709 => rgb.map(|x| super::linear(x.clamp(0.0, 1.0), transfer)),
    }
}

/// Parses `MaxCLL` (in `cd/m²`) from a 4-byte big-endian ITU-T H.265 §D.2.35 / CTA-861.3 `clli`
/// payload (`kCVImageBufferContentLightLevelInfoKey`). Returns `None` when absent, malformed, or `0`.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
#[inline]
pub(crate) fn parse_content_light_level_info(bytes: &[u8]) -> Option<f32> {
    if bytes.len() != 4 {
        return None;
    }
    let max_cll = u16::from_be_bytes([bytes[0], bytes[1]]);
    (max_cll > 0).then(|| (f32::from(max_cll)).clamp(1.0, PQ_PEAK_NITS))
}

/// Parses `max_display_mastering_luminance` (in `cd/m²`) from a 24-byte big-endian SMPTE ST 2086 /
/// ISO 14496-12 `mdcv` payload (`kCVImageBufferMasteringDisplayColorVolumeKey`; bytes `16..20` in
/// `0.0001 cd/m²` units). Returns `None` when malformed or `0`.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
#[inline]
pub(crate) fn parse_mastering_display_max_nits(bytes: &[u8]) -> Option<f32> {
    if bytes.len() != 24 {
        return None;
    }
    let raw = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    if raw == 0 {
        return None;
    }
    let nits = raw as f32 * 0.0001;
    (nits.is_finite() && nits > 0.0).then(|| nits.clamp(1.0, PQ_PEAK_NITS))
}

/// Selects the effective HDR content peak luminance in `cd/m²`: `MaxCLL` when non-zero, else
/// mastering display max luminance when non-zero, else [`DEFAULT_HDR_PEAK_NITS`] (`1000 cd/m²`).
#[cfg(all(test, not(target_arch = "wasm32")))]
#[inline]
pub(crate) fn resolve_content_peak_nits(max_cll: Option<f32>, mastering_max: Option<f32>) -> f32 {
    let chosen = max_cll
        .filter(|v| v.is_finite() && *v > 0.0)
        .or_else(|| mastering_max.filter(|v| v.is_finite() && *v > 0.0))
        .unwrap_or(DEFAULT_HDR_PEAK_NITS);
    sanitize_peak_nits(chosen)
}
