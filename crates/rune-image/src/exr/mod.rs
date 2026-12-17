//! OpenEXR still image header probing (`exr` feature) and linear-float to sRGB RGBA8 conversion.
//!
//! Magic-byte sniffing (`76 2f 31 01`) and bounded zero-allocation header validation compile on
//! every target (including `wasm32` and builds with `exr` disabled) so `probe_raster` and
//! `header::probe_dimensions_with_limits` validate OpenEXR headers without decoding pixel buffers
//! or linking the `rune-exr` crate. When the opt-in `exr` feature is enabled on non-browser
//! targets, `decode` decodes stills directly through `rune-exr` (pure Rust, single-threaded),
//! enforces `ImageLimits` against both header dimensions and float buffer byte budgets, clamps
//! linear float samples to `[0, 1]` (mapping `NaN` and `±Inf` safely to `0.0`), and encodes to
//! sRGB RGBA8.
#![forbid(unsafe_code)]

#[cfg(any(
    all(test, feature = "png"),
    all(feature = "exr", not(all(target_arch = "wasm32", target_os = "unknown")))
))]
use crate::ImageError;
#[cfg(all(test, feature = "png"))]
pub(crate) use crate::header::exr_probe::{EXR_MAGIC, is_exr};
#[cfg(any(
    all(test, feature = "png"),
    all(feature = "exr", not(all(target_arch = "wasm32", target_os = "unknown")))
))]
pub(crate) use crate::header::exr_probe::dimensions_with_limits;
#[cfg(any(
    all(test, feature = "png"),
    all(feature = "exr", not(all(target_arch = "wasm32", target_os = "unknown")))
))]
use crate::header::exr_probe::{invalid, over_budget};

/// Converts a linear alpha sample to an 8-bit straight alpha byte, mapping non-finite values
/// (`NaN`, `±Inf`) safely to `0`.
#[cfg(any(
    all(test, feature = "png"),
    all(feature = "exr", not(all(target_arch = "wasm32", target_os = "unknown")))
))]
#[inline]
pub(crate) fn alpha_f32_to_u8(v: f32) -> u8 {
    if !v.is_finite() {
        return 0;
    }
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Converts a linear `Rgb32F` buffer into straight-alpha sRGB RGBA8 (opaque alpha `255`),
/// clamping finite channels to `[0, 1]` and mapping non-finite (`NaN`/`±Inf`) samples to `0`.
#[cfg(any(
    all(test, feature = "png"),
    all(feature = "exr", not(all(target_arch = "wasm32", target_os = "unknown")))
))]
pub(crate) fn linear_rgb32f_to_srgb_rgba(w: u32, h: u32, raw: &[f32]) -> Result<Vec<u8>, ImageError> {
    let expected = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(3));
    if w == 0 || h == 0 || expected != Some(raw.len()) {
        return Err(invalid("RGB32F buffer length mismatch"));
    }
    let out_len = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(over_budget)?;
    let mut out = Vec::new();
    out.try_reserve_exact(out_len).map_err(|_| over_budget())?;
    for px in raw.as_chunks::<3>().0 {
        out.extend_from_slice(&[
            crate::mips::srgb_encode_linear(px[0]),
            crate::mips::srgb_encode_linear(px[1]),
            crate::mips::srgb_encode_linear(px[2]),
            255,
        ]);
    }
    Ok(out)
}

/// Converts a linear `Rgba32F` buffer into straight-alpha sRGB RGBA8, clamping finite channels
/// to `[0, 1]` and mapping non-finite (`NaN`/`±Inf`) samples to `0`.
#[cfg(any(
    all(test, feature = "png"),
    all(feature = "exr", not(all(target_arch = "wasm32", target_os = "unknown")))
))]
pub(crate) fn linear_rgba32f_to_srgb_rgba(w: u32, h: u32, raw: &[f32]) -> Result<Vec<u8>, ImageError> {
    let expected = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4));
    if w == 0 || h == 0 || expected != Some(raw.len()) {
        return Err(invalid("RGBA32F buffer length mismatch"));
    }
    let mut out = Vec::new();
    out.try_reserve_exact(raw.len()).map_err(|_| over_budget())?;
    for px in raw.as_chunks::<4>().0 {
        out.extend_from_slice(&[
            crate::mips::srgb_encode_linear(px[0]),
            crate::mips::srgb_encode_linear(px[1]),
            crate::mips::srgb_encode_linear(px[2]),
            alpha_f32_to_u8(px[3]),
        ]);
    }
    Ok(out)
}

/// Row-streams a linear `Rgb32F` image into `RowDownsampler` so downscaling allocates only a
/// single row scratch buffer plus the final `(tw × th × 4)` sRGB RGBA8 output.
#[cfg(any(
    all(test, feature = "png"),
    all(feature = "exr", not(all(target_arch = "wasm32", target_os = "unknown")))
))]
pub(crate) fn downsample_linear_rgb32f_to_srgb_rgba(
    w: u32,
    h: u32,
    raw: &[f32],
    tw: u32,
    th: u32,
) -> Result<(u32, u32, Vec<u8>), ImageError> {
    let row_floats = (w as usize).checked_mul(3).ok_or_else(over_budget)?;
    let expected = row_floats.checked_mul(h as usize);
    if w == 0 || h == 0 || expected != Some(raw.len()) {
        return Err(invalid("RGB32F buffer length mismatch"));
    }
    let mut ds = crate::scaled::RowDownsampler::new(w, h, tw, th, true)?;
    let mut row_buf = vec![0u8; row_floats];
    for row in raw.chunks_exact(row_floats) {
        for (src, dst) in row.as_chunks::<3>().0.iter().zip(row_buf.as_chunks_mut::<3>().0.iter_mut()) {
            dst[0] = crate::mips::srgb_encode_linear(src[0]);
            dst[1] = crate::mips::srgb_encode_linear(src[1]);
            dst[2] = crate::mips::srgb_encode_linear(src[2]);
        }
        ds.push_rgb_row(&row_buf)?;
    }
    ds.finish()
}

/// Row-streams a linear `Rgba32F` image into `RowDownsampler` so downscaling allocates only a
/// single row scratch buffer plus the final `(tw × th × 4)` sRGB RGBA8 output.
#[cfg(any(
    all(test, feature = "png"),
    all(feature = "exr", not(all(target_arch = "wasm32", target_os = "unknown")))
))]
pub(crate) fn downsample_linear_rgba32f_to_srgb_rgba(
    w: u32,
    h: u32,
    raw: &[f32],
    tw: u32,
    th: u32,
) -> Result<(u32, u32, Vec<u8>), ImageError> {
    let row_floats = (w as usize).checked_mul(4).ok_or_else(over_budget)?;
    let expected = row_floats.checked_mul(h as usize);
    if w == 0 || h == 0 || expected != Some(raw.len()) {
        return Err(invalid("RGBA32F buffer length mismatch"));
    }
    let mut ds = crate::scaled::RowDownsampler::new(w, h, tw, th, false)?;
    let mut row_buf = vec![0u8; row_floats];
    for row in raw.chunks_exact(row_floats) {
        for (src, dst) in row.as_chunks::<4>().0.iter().zip(row_buf.as_chunks_mut::<4>().0.iter_mut()) {
            dst[0] = crate::mips::srgb_encode_linear(src[0]);
            dst[1] = crate::mips::srgb_encode_linear(src[1]);
            dst[2] = crate::mips::srgb_encode_linear(src[2]);
            dst[3] = alpha_f32_to_u8(src[3]);
        }
        ds.push_rgba_row(&row_buf)?;
    }
    ds.finish()
}

#[cfg(all(feature = "exr", not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod decode;
#[cfg(all(feature = "exr", not(all(target_arch = "wasm32", target_os = "unknown"))))]
pub(crate) use decode::decode_f32;

#[cfg(all(test, feature = "png"))]
mod tests;
