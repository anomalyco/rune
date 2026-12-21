//! Embedded ICC v2/v4 colour-profile classification and conversion for decoded RGBA8 and RGB8
//! images (pure Rust, `#![forbid(unsafe_code)]`, zero external CMS dependencies).
//!
//! Matches browser and Skia image colour management:
//! - Display P3 profiles (matched via a 5×5×5 RGB probe against canonical Display P3, or PNG3
//!   `cICP` `[12, 13, 0, 1]`) skip CPU conversion and tag the image `ColorGamut::DisplayP3` so
//!   wide-gamut pixels flow losslessly through `Rgba8UnormSrgb` mipmaps and convert in linear
//!   light during shading.
//! - Other non-sRGB RGB ICC profiles (Adobe RGB, DCI-P3, Rec.2020, ProPhoto, `A2B0`/`A2B1` 3D
//!   CLUT profiles, etc.) convert to sRGB with relative colorimetric intent (clipping
//!   out-of-gamut colours and preserving alpha).
//! - Untagged images, sRGB-equivalent profiles, non-RGB profiles (grey, CMYK, Lab, XYZ), oversized
//!   profiles (> 16 MiB), and corrupt or unreadable profiles are safe no-ops tagged
//!   `ColorGamut::Srgb`.
#![forbid(unsafe_code)]

use std::sync::Arc;

use crate::ColorGamut;

pub(crate) mod math;
pub(crate) mod parse;
pub(crate) mod transform;

use parse::{DataColorSpace, Profile, parse_profile};
use transform::{CompiledTransform, TargetSpace};

/// Upper bound on an embedded ICC profile accepted for parsing (16 MiB).
#[allow(dead_code)]
pub(crate) const MAX_PROFILE_BYTES: usize = 16 * 1024 * 1024;

/// 5×5×5 RGB cube (125 colours) probed once per profile to detect sRGB identity and Display P3
/// profiles without transforming the image.
const PROBE_LEVELS: [u8; 5] = [0, 32, 128, 192, 255];
const PROBE_RGB: [u8; 125 * 3] = {
    let mut buf = [0u8; 125 * 3];
    let mut i = 0;
    let mut r = 0;
    while r < 5 {
        let mut g = 0;
        while g < 5 {
            let mut b = 0;
            while b < 5 {
                buf[i] = PROBE_LEVELS[r];
                buf[i + 1] = PROBE_LEVELS[g];
                buf[i + 2] = PROBE_LEVELS[b];
                i += 3;
                b += 1;
            }
            g += 1;
        }
        r += 1;
    }
    buf
};

/// Returns `true` when `compiled` maps the sRGB probe identically to itself (125-colour RGB cube
/// for RGB profiles; neutral 5-step gray ramp for Gray profiles).
fn is_srgb_identity(compiled: &CompiledTransform) -> bool {
    if matches!(compiled, CompiledTransform::Gray(_)) {
        let mut gray_probe = [
            0, 0, 0, 32, 32, 32, 128, 128, 128, 192, 192, 192, 255, 255, 255,
        ];
        let orig = gray_probe;
        compiled.apply_rgb_in_place(&mut gray_probe);
        return gray_probe == orig;
    }
    let mut probe = PROBE_RGB;
    compiled.apply_rgb_in_place(&mut probe);
    probe == PROBE_RGB
}

/// Returns `true` when `profile` maps the 125-colour 5×5×5 RGB probe to Display P3 within ±1
/// channel level (allowing for `s15Fixed16` matrix and 1024-entry `curv` TRC rounding in real
/// Apple `Display P3.icc` profiles, while rejecting sRGB, DCI-P3, Adobe RGB, Rec.709, and Rec.2020
/// which all diverge by ≥ 6 levels). Reuses `compiled`'s precomputed TRC / `a_curves` LUTs.
fn is_display_p3_profile(profile: &Profile, compiled: &CompiledTransform) -> bool {
    let mut probe = PROBE_RGB;
    if !compiled.apply_rgb_retargeted(profile, TargetSpace::DisplayP3, &mut probe) {
        return false;
    }
    probe.iter().zip(PROBE_RGB.iter()).all(|(&a, &b)| a.abs_diff(b) <= 1)
}

/// Maps PNG3 `cICP` code points (`colour_primaries`, `transfer_function`, `matrix_coefficients`,
/// `full_range`) to a preserved [`ColorGamut`] when recognised. Pure Rust, independent of `icc`.
#[allow(dead_code)]
pub(crate) fn cicp_gamut(
    primaries: u8,
    transfer: u8,
    matrix: u8,
    full_range: bool,
) -> Option<ColorGamut> {
    if matrix != 0 || !full_range || !matches!(transfer, 1 | 13) {
        return None;
    }
    match primaries {
        12 => Some(ColorGamut::DisplayP3),
        9 => Some(ColorGamut::Bt2020),
        1 => Some(ColorGamut::Srgb),
        _ => None,
    }
}

/// Scans a PNG datastream's pre-`IDAT` chunks for a 4-byte `cICP` chunk (W3C PNG Third Edition),
/// returning its gamut if it names Display P3 (`[12, 13, 0, 1]`), BT.2020 (`[9, 13, 0, 1]`), or
/// sRGB (`[1, 13, 0, 1]`). Pure Rust, independent of `icc`.
#[allow(dead_code)]
pub(crate) fn png_cicp_gamut(bytes: &[u8]) -> Option<ColorGamut> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    let mut pos = 8usize;
    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        let kind = &bytes[pos + 4..pos + 8];
        let data_end = (pos + 8).checked_add(len)?;
        let next = data_end.checked_add(4)?;
        if next > bytes.len() {
            return None;
        }
        if kind == b"cICP" && len == 4 {
            let b = &bytes[pos + 8..data_end];
            return cicp_gamut(b[0], b[1], b[2], b[3] != 0);
        }
        if kind == b"IDAT" || kind == b"IEND" {
            return None;
        }
        pos = next;
    }
    None
}

fn parse_decode_profile(icc: &[u8]) -> Option<Profile> {
    let profile = parse_profile(icc)?;
    match profile.color_space {
        DataColorSpace::Rgb | DataColorSpace::Gray => Some(profile),
        DataColorSpace::Cmyk => None,
    }
}

/// A validated RGB-to-sRGB 8-bit RGBA transform that differs from identity.
#[derive(Clone)]
pub(crate) struct Transform(Arc<CompiledTransform>);

impl Transform {
    /// Parses `icc` and builds a relative-colorimetric RGB-to-sRGB RGBA8 transform.
    ///
    /// Returns `None` when `icc` is empty, exceeds [`MAX_PROFILE_BYTES`], cannot be parsed, is
    /// not an RGB profile, or maps the 125-colour probe identically to sRGB.
    #[allow(dead_code)]
    pub(crate) fn to_srgb(icc: &[u8]) -> Option<Self> {
        let profile = parse_decode_profile(icc)?;
        let compiled = CompiledTransform::compile(&profile, TargetSpace::Srgb)?;
        if is_srgb_identity(&compiled) {
            return None;
        }
        Some(Self(Arc::new(compiled)))
    }

    /// Converts straight-alpha RGBA8 pixels in place to sRGB, preserving alpha.
    #[allow(dead_code)]
    pub(crate) fn apply_rgba(&self, rgba: &mut [u8]) {
        self.0.apply_rgba_in_place(rgba);
    }
}

/// A validated RGB-to-sRGB 8-bit RGB transform that differs from identity.
#[allow(dead_code)]
pub(crate) struct RgbTransform(Arc<CompiledTransform>);

impl RgbTransform {
    /// Parses `icc` and builds a relative-colorimetric RGB-to-sRGB RGB8 transform.
    ///
    /// Returns `None` when `icc` is empty, exceeds [`MAX_PROFILE_BYTES`], cannot be parsed, is
    /// not an RGB profile, or maps the 125-colour probe identically to sRGB.
    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn to_srgb(icc: &[u8]) -> Option<Self> {
        let profile = parse_decode_profile(icc)?;
        let compiled = CompiledTransform::compile(&profile, TargetSpace::Srgb)?;
        if is_srgb_identity(&compiled) {
            return None;
        }
        Some(Self(Arc::new(compiled)))
    }

    /// Converts opaque RGB8 pixels in place to sRGB.
    #[allow(dead_code)]
    pub(crate) fn apply_rgb(&self, rgb: &mut [u8]) {
        self.0.apply_rgb_in_place(rgb);
    }
}

/// Classification of an embedded colour profile for RGBA8 decoding.
#[allow(dead_code)]
pub(crate) enum RgbaColorAction {
    /// Keep pixels unchanged and tag the decoded image with this gamut.
    Keep(ColorGamut),
    /// Convert pixels in place to sRGB and tag the decoded image as `ColorGamut::Srgb`.
    Convert(Transform),
}

/// Classification of an embedded colour profile for RGB8 decoding.
#[allow(dead_code)]
pub(crate) enum RgbColorAction {
    /// Keep pixels unchanged and tag the decoded image with this gamut.
    Keep(ColorGamut),
    /// Convert pixels in place to sRGB and tag the decoded image as `ColorGamut::Srgb`.
    Convert(RgbTransform),
}

/// Classifies `icc` (with optional PNG3 `cICP` override) for RGBA8 decoding: Display P3 is
/// preserved without CPU pixel conversion, sRGB is a no-op, and other RGB profiles build an
/// sRGB conversion transform.
#[allow(dead_code)]
pub(crate) fn classify_rgba(icc: Option<&[u8]>, cicp: Option<ColorGamut>) -> RgbaColorAction {
    if let Some(gamut) = cicp {
        return RgbaColorAction::Keep(gamut);
    }
    let Some(profile) = icc.and_then(parse_decode_profile) else {
        return RgbaColorAction::Keep(ColorGamut::Srgb);
    };
    let Some(compiled) = CompiledTransform::compile(&profile, TargetSpace::Srgb) else {
        return RgbaColorAction::Keep(ColorGamut::Srgb);
    };
    if is_srgb_identity(&compiled) {
        return RgbaColorAction::Keep(ColorGamut::Srgb);
    }
    if profile.color_space == DataColorSpace::Rgb && is_display_p3_profile(&profile, &compiled) {
        return RgbaColorAction::Keep(ColorGamut::DisplayP3);
    }
    RgbaColorAction::Convert(Transform(Arc::new(compiled)))
}

/// Classifies `icc` (with optional PNG3 `cICP` override) for RGB8 decoding: Display P3 is
/// preserved without CPU pixel conversion, sRGB is a no-op, and other RGB profiles build an
/// sRGB conversion transform.
#[allow(dead_code)]
pub(crate) fn classify_rgb(icc: Option<&[u8]>, cicp: Option<ColorGamut>) -> RgbColorAction {
    if let Some(gamut) = cicp {
        return RgbColorAction::Keep(gamut);
    }
    let Some(profile) = icc.and_then(parse_decode_profile) else {
        return RgbColorAction::Keep(ColorGamut::Srgb);
    };
    let Some(compiled) = CompiledTransform::compile(&profile, TargetSpace::Srgb) else {
        return RgbColorAction::Keep(ColorGamut::Srgb);
    };
    if is_srgb_identity(&compiled) {
        return RgbColorAction::Keep(ColorGamut::Srgb);
    }
    if profile.color_space == DataColorSpace::Rgb && is_display_p3_profile(&profile, &compiled) {
        return RgbColorAction::Keep(ColorGamut::DisplayP3);
    }
    RgbColorAction::Convert(RgbTransform(Arc::new(compiled)))
}

/// Applies non-P3 ICC conversion to `rgba` in place and returns the resulting [`ColorGamut`].
#[allow(dead_code)]
pub(crate) fn apply_rgba(
    icc: Option<&[u8]>,
    cicp: Option<ColorGamut>,
    rgba: &mut [u8],
) -> ColorGamut {
    match classify_rgba(icc, cicp) {
        RgbaColorAction::Keep(gamut) => gamut,
        RgbaColorAction::Convert(transform) => {
            transform.apply_rgba(rgba);
            ColorGamut::Srgb
        }
    }
}

/// Applies non-P3 ICC conversion to `rgb` in place and returns the resulting [`ColorGamut`].
#[allow(dead_code)]
pub(crate) fn apply_rgb(
    icc: Option<&[u8]>,
    cicp: Option<ColorGamut>,
    rgb: &mut [u8],
) -> ColorGamut {
    match classify_rgb(icc, cicp) {
        RgbColorAction::Keep(gamut) => gamut,
        RgbColorAction::Convert(transform) => {
            transform.apply_rgb(rgb);
            ColorGamut::Srgb
        }
    }
}

/// Converts `rgba` in place to sRGB when `icc` carries a non-identity RGB ICC profile.
#[allow(dead_code)]
pub(crate) fn convert_rgba_to_srgb(icc: Option<&[u8]>, rgba: &mut [u8]) {
    if let Some(transform) = icc.and_then(Transform::to_srgb) {
        transform.apply_rgba(rgba);
    }
}

/// Converts `rgb` in place to sRGB when `icc` carries a non-identity RGB ICC profile.
#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn convert_rgb_to_srgb(icc: Option<&[u8]>, rgb: &mut [u8]) {
    if let Some(transform) = icc.and_then(RgbTransform::to_srgb) {
        transform.apply_rgb(rgb);
    }
}

/// Compiles a general `f32` ICC-to-ICC transform (RGB or Gray) for float colour pipelines such as
/// `jxl-oxide`'s `ColorManagementSystem`.
#[allow(dead_code)]
pub(crate) fn compile_f32_transform(
    from_icc: &[u8],
    to_icc: &[u8],
    intent: parse::Intent,
) -> Option<transform::F32Transform> {
    let from = parse_profile(from_icc)?;
    let to = parse_profile(to_icc)?;
    transform::F32Transform::compile(&from, &to, intent)
}