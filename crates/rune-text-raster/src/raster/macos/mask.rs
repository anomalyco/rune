//! Public entry point for rasterizing a single glyph's macOS font-smoothing coverage mask.

use rune_font::FontRef;
pub use rune_text_types::raster::{MaskPlacement, SmoothingInk};

use super::smoothing::{ApplePipeline, Job, Smoothing, radius_for_bucket};

/// Rasterizes one glyph's 8-bit grayscale coverage mask using Rune's macOS font-smoothing
/// pipeline ([`ApplePipeline::SMOOTHED`]), matching what [`crate::FontSmoothing::On`] writes into
/// Rune's own glyph atlas when font smoothing is enabled.
///
/// - `font_data`: raw SFNT bytes (`.ttf`, `.otf`, or `.ttc`).
/// - `font_index`: zero-based face index inside a font collection (`0` for single-face fonts).
/// - `coords`: normalized OpenType variation coordinates in F2Dot14 (`-16384..=16384`).
/// - `glyph`: font-local glyph identifier.
/// - `ppem`: font size (em height) in device pixels.
/// - `phase_x`: fractional horizontal pen offset in device pixels (typically in `0.0..1.0`).
/// - `ink`: luminance bucket from [`SmoothingInk::of`], which selects the dilation radius.
///
/// Returns `None` when `font_data` or `font_index` is invalid, `ppem` is not finite and positive,
/// `phase_x` is not finite, the glyph has no outline (such as a space or bitmap-only glyph), or
/// the resulting mask has zero area or all-zero coverage.
///
/// This reproduces the pure-Rust outline smoothing pipeline on every target without querying
/// macOS user preferences or calling private system APIs.
pub fn smoothed_glyph(
    font_data: &[u8],
    font_index: u32,
    coords: &[i16],
    glyph: u16,
    ppem: f32,
    phase_x: f32,
    ink: SmoothingInk,
) -> Option<(Vec<u8>, MaskPlacement)> {
    if !(ppem.is_finite() && ppem > 0.0 && phase_x.is_finite()) {
        return None;
    }
    let font = FontRef::from_index(font_data, font_index).ok()?;
    let coords_key = coords
        .iter()
        .fold(0u64, |h, &c| h.wrapping_mul(31).wrapping_add(c as u16 as u64));
    let radius = radius_for_bucket(ppem as f64, ink.bucket());
    let mut smoothing = Smoothing::default();
    smoothing.set_pipeline(ApplePipeline::SMOOTHED);
    let job = Job {
        font: &font,
        key: (1, font_index, coords_key),
        coords,
        glyph,
        ppem,
        phase_x,
        shift_y: 0.0,
        radius,
        skew: 0,
    };
    let (data, at) = smoothing.mask(&job)?;
    if at.width == 0 || at.height == 0 || !data.iter().any(|&c| c != 0) {
        return None;
    }
    Some((
        data,
        MaskPlacement {
            left: at.left,
            top: at.top,
            width: at.width,
            height: at.height,
        },
    ))
}
