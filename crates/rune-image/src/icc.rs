//! Embedded ICC colour-profile classification and conversion for decoded RGBA8 and RGB8 images.
//!
//! Matches browser and Skia image colour management:
//! - Display P3 profiles (matched via a 5×5×5 RGB probe against `ColorProfile::new_display_p3()`,
//!   or PNG3 `cICP` `[12, 13, 0, 1]`) skip CPU conversion and tag the image `ColorGamut::DisplayP3`
//!   so wide-gamut pixels flow losslessly through `Rgba8UnormSrgb` mipmaps and convert in linear
//!   light during shading.
//! - Other non-sRGB RGB ICC profiles (Adobe RGB, DCI-P3, Rec.2020, ProPhoto, etc.) convert to sRGB
//!   with relative colorimetric intent (clipping out-of-gamut colours and preserving alpha).
//! - Untagged images, sRGB-equivalent profiles, non-RGB profiles (grey, CMYK, Lab, XYZ), oversized
//!   profiles (> 16 MiB), and corrupt or unreadable profiles are safe no-ops tagged `ColorGamut::Srgb`.

#[cfg(feature = "icc")]
use std::sync::{Arc, LazyLock};

#[cfg(feature = "icc")]
use moxcms::{
    ColorProfile, DataColorSpace, Layout, ParsingOptions, RenderingIntent, Transform8BitExecutor,
    TransformOptions,
};

use crate::ColorGamut;

/// Upper bound on an embedded ICC profile accepted for parsing (16 MiB).
#[allow(dead_code)]
pub(crate) const MAX_PROFILE_BYTES: usize = 16 * 1024 * 1024;

/// Scratch chunk size for in-place RGBA8 conversion (1024 pixels = 4 KiB on the stack),
/// avoiding a full-image copy even on 8192×8192 (256 MiB) images.
#[cfg(feature = "icc")]
const CHUNK_BYTES: usize = 1024 * 4;

/// Scratch chunk size for in-place RGB8 conversion (1024 pixels = 3 KiB on the stack).
#[cfg(feature = "icc")]
const RGB_CHUNK_BYTES: usize = 1024 * 3;

/// 5×5×5 RGB cube (125 colours) probed once per profile to detect sRGB identity profiles
/// without transforming the image.
#[cfg(feature = "icc")]
const PROBE_LEVELS: [u8; 5] = [0, 32, 128, 192, 255];
#[cfg(feature = "icc")]
const PROBE_RGBA: [u8; 125 * 4] = {
    let mut buf = [0u8; 125 * 4];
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
                buf[i + 3] = 255;
                i += 4;
                b += 1;
            }
            g += 1;
        }
        r += 1;
    }
    buf
};
#[cfg(feature = "icc")]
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

#[cfg(feature = "icc")]
static SRGB_PROFILE: LazyLock<ColorProfile> = LazyLock::new(ColorProfile::new_srgb);
#[cfg(feature = "icc")]
static DISPLAY_P3_PROFILE: LazyLock<ColorProfile> = LazyLock::new(ColorProfile::new_display_p3);

/// Returns `true` when `profile` maps the 125-colour 5×5×5 RGB probe to Display P3 within ±1
/// channel level (allowing for `s15Fixed16` matrix and 1024-entry `curv` TRC rounding in real
/// Apple `Display P3.icc` profiles, while rejecting sRGB, DCI-P3, Adobe RGB, Rec.709, and Rec.2020
/// which all diverge by ≥ 6 levels).
#[cfg(feature = "icc")]
fn is_display_p3_profile(profile: &ColorProfile) -> bool {
    let Ok(executor) =
        profile.create_transform_8bit(Layout::Rgb, &DISPLAY_P3_PROFILE, Layout::Rgb, srgb_options())
    else {
        return false;
    };
    let mut out = [0u8; PROBE_RGB.len()];
    if executor.transform(&PROBE_RGB, &mut out).is_err() {
        return false;
    }
    out.iter().zip(PROBE_RGB.iter()).all(|(&a, &b)| a.abs_diff(b) <= 1)
}

/// Maps PNG3 `cICP` code points (`colour_primaries`, `transfer_function`, `matrix_coefficients`,
/// `full_range`) to a preserved [`ColorGamut`] when recognised. Pure Rust, independent of `icc`.
#[allow(dead_code)]
pub(crate) fn cicp_gamut(primaries: u8, transfer: u8, matrix: u8, full_range: bool) -> Option<ColorGamut> {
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
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]]) as usize;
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

#[cfg(feature = "icc")]
fn parse_rgb_profile(icc: &[u8]) -> Option<ColorProfile> {
    if icc.is_empty() || icc.len() > MAX_PROFILE_BYTES {
        return None;
    }
    let parse_opts = ParsingOptions {
        max_profile_size: MAX_PROFILE_BYTES + 1,
        ..ParsingOptions::default()
    };
    let profile = ColorProfile::new_from_slice_with_options(icc, parse_opts).ok()?;
    if profile.color_space != DataColorSpace::Rgb {
        return None;
    }
    Some(profile)
}

#[cfg(feature = "icc")]
fn srgb_options() -> TransformOptions {
    TransformOptions {
        rendering_intent: RenderingIntent::RelativeColorimetric,
        ..TransformOptions::default()
    }
}

/// A validated RGB-to-sRGB 8-bit RGBA transform that differs from identity.
#[cfg(feature = "icc")]
#[derive(Clone)]
pub(crate) struct Transform(Arc<Transform8BitExecutor>);

#[cfg(not(feature = "icc"))]
#[derive(Clone)]
#[allow(dead_code)]
pub(crate) struct Transform;

impl Transform {
    /// Parses `icc` and builds a relative-colorimetric RGB-to-sRGB RGBA8 transform.
    ///
    /// Returns `None` when `icc` is empty, exceeds [`MAX_PROFILE_BYTES`], cannot be parsed, is
    /// not an RGB profile, maps the 125-colour probe identically to sRGB, or when the `icc`
    /// feature is disabled.
    #[cfg(feature = "icc")]
    #[allow(dead_code)]
    pub(crate) fn to_srgb(icc: &[u8]) -> Option<Self> {
        let profile = parse_rgb_profile(icc)?;
        let executor = profile
            .create_transform_8bit(Layout::Rgba, &SRGB_PROFILE, Layout::Rgba, srgb_options())
            .ok()?;
        let mut out = [0u8; PROBE_RGBA.len()];
        executor.transform(&PROBE_RGBA, &mut out).ok()?;
        if out == PROBE_RGBA {
            return None;
        }
        Some(Self(executor))
    }

    #[cfg(not(feature = "icc"))]
    #[allow(dead_code)]
    pub(crate) fn to_srgb(_icc: &[u8]) -> Option<Self> {
        None
    }

    /// Converts straight-alpha RGBA8 pixels in place to sRGB, preserving alpha.
    #[cfg(feature = "icc")]
    #[allow(dead_code)]
    pub(crate) fn apply_rgba(&self, rgba: &mut [u8]) {
        let valid_len = rgba.len() - (rgba.len() % 4);
        let mut scratch = [0u8; CHUNK_BYTES];
        for chunk in rgba[..valid_len].chunks_mut(CHUNK_BYTES) {
            let dst = &mut scratch[..chunk.len()];
            if self.0.transform(chunk, dst).is_ok() {
                chunk.copy_from_slice(dst);
            }
        }
    }

    #[cfg(not(feature = "icc"))]
    #[allow(dead_code)]
    pub(crate) fn apply_rgba(&self, _rgba: &mut [u8]) {}
}

/// A validated RGB-to-sRGB 8-bit RGB transform that differs from identity.
#[cfg(feature = "icc")]
#[allow(dead_code)]
pub(crate) struct RgbTransform(Arc<Transform8BitExecutor>);

#[cfg(not(feature = "icc"))]
#[allow(dead_code)]
pub(crate) struct RgbTransform;

impl RgbTransform {
    /// Parses `icc` and builds a relative-colorimetric RGB-to-sRGB RGB8 transform.
    ///
    /// Returns `None` when `icc` is empty, exceeds [`MAX_PROFILE_BYTES`], cannot be parsed, is
    /// not an RGB profile, or maps the 125-colour probe identically to sRGB.
    #[cfg(all(test, feature = "icc"))]
    pub(crate) fn to_srgb(icc: &[u8]) -> Option<Self> {
        let profile = parse_rgb_profile(icc)?;
        let executor = profile
            .create_transform_8bit(Layout::Rgb, &SRGB_PROFILE, Layout::Rgb, srgb_options())
            .ok()?;
        let mut out = [0u8; PROBE_RGB.len()];
        executor.transform(&PROBE_RGB, &mut out).ok()?;
        if out == PROBE_RGB {
            return None;
        }
        Some(Self(executor))
    }

    /// Converts opaque RGB8 pixels in place to sRGB using a 3 KiB stack chunk.
    #[cfg(feature = "icc")]
    #[allow(dead_code)]
    pub(crate) fn apply_rgb(&self, rgb: &mut [u8]) {
        let valid_len = rgb.len() - (rgb.len() % 3);
        let mut scratch = [0u8; RGB_CHUNK_BYTES];
        for chunk in rgb[..valid_len].chunks_mut(RGB_CHUNK_BYTES) {
            let dst = &mut scratch[..chunk.len()];
            if self.0.transform(chunk, dst).is_ok() {
                chunk.copy_from_slice(dst);
            }
        }
    }

    #[cfg(not(feature = "icc"))]
    #[allow(dead_code)]
    pub(crate) fn apply_rgb(&self, _rgb: &mut [u8]) {}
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
/// sRGB conversion transform when the `icc` feature is enabled.
#[cfg(feature = "icc")]
#[allow(dead_code)]
pub(crate) fn classify_rgba(icc: Option<&[u8]>, cicp: Option<ColorGamut>) -> RgbaColorAction {
    if let Some(gamut) = cicp {
        return RgbaColorAction::Keep(gamut);
    }
    let Some(profile) = icc.and_then(parse_rgb_profile) else {
        return RgbaColorAction::Keep(ColorGamut::Srgb);
    };
    let Ok(executor) =
        profile.create_transform_8bit(Layout::Rgba, &SRGB_PROFILE, Layout::Rgba, srgb_options())
    else {
        return RgbaColorAction::Keep(ColorGamut::Srgb);
    };
    let mut out = [0u8; PROBE_RGBA.len()];
    if executor.transform(&PROBE_RGBA, &mut out).is_err() || out == PROBE_RGBA {
        return RgbaColorAction::Keep(ColorGamut::Srgb);
    }
    if is_display_p3_profile(&profile) {
        return RgbaColorAction::Keep(ColorGamut::DisplayP3);
    }
    RgbaColorAction::Convert(Transform(executor))
}

#[cfg(not(feature = "icc"))]
#[allow(dead_code)]
pub(crate) fn classify_rgba(_icc: Option<&[u8]>, cicp: Option<ColorGamut>) -> RgbaColorAction {
    RgbaColorAction::Keep(cicp.unwrap_or(ColorGamut::Srgb))
}

/// Classifies `icc` (with optional PNG3 `cICP` override) for RGB8 decoding: Display P3 is
/// preserved without CPU pixel conversion, sRGB is a no-op, and other RGB profiles build an
/// sRGB conversion transform when the `icc` feature is enabled.
#[cfg(feature = "icc")]
#[allow(dead_code)]
pub(crate) fn classify_rgb(icc: Option<&[u8]>, cicp: Option<ColorGamut>) -> RgbColorAction {
    if let Some(gamut) = cicp {
        return RgbColorAction::Keep(gamut);
    }
    let Some(profile) = icc.and_then(parse_rgb_profile) else {
        return RgbColorAction::Keep(ColorGamut::Srgb);
    };
    let Ok(executor) =
        profile.create_transform_8bit(Layout::Rgb, &SRGB_PROFILE, Layout::Rgb, srgb_options())
    else {
        return RgbColorAction::Keep(ColorGamut::Srgb);
    };
    let mut out = [0u8; PROBE_RGB.len()];
    if executor.transform(&PROBE_RGB, &mut out).is_err() || out == PROBE_RGB {
        return RgbColorAction::Keep(ColorGamut::Srgb);
    }
    if is_display_p3_profile(&profile) {
        return RgbColorAction::Keep(ColorGamut::DisplayP3);
    }
    RgbColorAction::Convert(RgbTransform(executor))
}

#[cfg(not(feature = "icc"))]
#[allow(dead_code)]
pub(crate) fn classify_rgb(_icc: Option<&[u8]>, cicp: Option<ColorGamut>) -> RgbColorAction {
    RgbColorAction::Keep(cicp.unwrap_or(ColorGamut::Srgb))
}

/// Applies non-P3 ICC conversion to `rgba` in place and returns the resulting [`ColorGamut`].
#[allow(dead_code)]
pub(crate) fn apply_rgba(icc: Option<&[u8]>, cicp: Option<ColorGamut>, rgba: &mut [u8]) -> ColorGamut {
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
pub(crate) fn apply_rgb(icc: Option<&[u8]>, cicp: Option<ColorGamut>, rgb: &mut [u8]) -> ColorGamut {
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
#[cfg(all(test, feature = "icc"))]
pub(crate) fn convert_rgb_to_srgb(icc: Option<&[u8]>, rgb: &mut [u8]) {
    if let Some(transform) = icc.and_then(RgbTransform::to_srgb) {
        transform.apply_rgb(rgb);
    }
}
