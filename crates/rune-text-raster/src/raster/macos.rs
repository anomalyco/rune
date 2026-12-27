//! macOS glyph rasterization: CoreGraphics' smoothing pipeline, reproduced.

pub mod mask;
pub mod smoothing;

#[cfg(test)]
mod safety_tests;

/// Luminance bucket (`0..=4`) of white ink (`1.0`).
#[cfg_attr(
    not(any(test, all(target_vendor = "apple", not(target_family = "wasm")))),
    allow(dead_code)
)]
pub(crate) const WHITE_BUCKET: u8 = 4;

/// Representative `DeviceGray` fill values for CoreGraphics' five smoothing luminance buckets.
#[cfg_attr(
    not(any(test, all(target_vendor = "apple", not(target_family = "wasm")))),
    allow(dead_code)
)]
const BUCKET_GRAY: [f64; 5] = [0.0, 0.5, 0.75, 0.875, 1.0];

/// Returns `(gray_fill, background_byte)` for a `DeviceGray` bitmap raster: dark buckets (`0..=1`)
/// draw on white (`255`), while lighter buckets (`2..=4`) and unsmoothed rasters draw on black
/// (`0`) so every bucket keeps at least half the 8-bit dynamic range.
#[cfg_attr(
    not(any(test, all(target_vendor = "apple", not(target_family = "wasm")))),
    allow(dead_code)
)]
#[inline]
pub(crate) fn hvgl_raster_colors(smooth: bool, lum: u8) -> (f64, u8) {
    if !smooth {
        return (1.0, 0);
    }
    let bucket = lum.min(WHITE_BUCKET) as usize;
    (BUCKET_GRAY[bucket], if bucket <= 1 { 255 } else { 0 })
}

/// Converts a `DeviceGray` bitmap drawn with `(gray, bg)` from [`hvgl_raster_colors`] in place
/// into an alpha coverage mask (`0..=255`).
#[cfg_attr(
    not(any(test, all(target_vendor = "apple", not(target_family = "wasm")))),
    allow(dead_code)
)]
pub(crate) fn recover_hvgl_coverage(data: &mut [u8], gray: f64, bg: u8) {
    let fg = (gray * 255.0).round().clamp(0.0, 255.0) as u8;
    let span = u32::from(bg.abs_diff(fg));
    if span == 0 {
        data.fill(0);
        return;
    }
    match (bg, span) {
        (0, 255) => {}
        (255, 255) => data.iter_mut().for_each(|px| *px = 255 - *px),
        (_, span) => {
            let half = span / 2;
            for px in data.iter_mut() {
                *px = ((u32::from(bg.abs_diff(*px)) * 255 + half) / span).min(255) as u8;
            }
        }
    }
}
