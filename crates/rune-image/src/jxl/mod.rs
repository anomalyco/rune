//! JPEG XL images (`jxl` feature), decoded natively by `jxl-oxide` (pure Rust) as straight-alpha
//! sRGB RGBA8. Animated JPEG XL renders its first frame (matching the web path).
//!
//! Header sniffing and preflight dimension validation compile on every target (including `wasm32`
//! and builds with `jxl` disabled) so both the web header check and the native decoder share one
//! parser for bare codestreams (`FF 0A`) and ISO-BMFF containers (`00 00 00 0C 4A 58 4C 20 ...`).
#[cfg(test)]
pub(crate) use crate::header::jxl_probe::JXL_CONTAINER_SIG;
#[cfg(all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown"))))]
pub(crate) use crate::header::jxl_probe::dimensions_with_limits;
pub(crate) use crate::header::jxl_probe::is_jxl;
use crate::{ImageError, ImageLimits};

#[cfg(all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod codec;

/// Peak working-plane allowance per validated image pixel for `jxl-oxide`'s `AllocTracker`.
///
/// `jxl-oxide` keeps floating-point working planes (VarDCT/Modular channels, upsampling,
/// reference frames, and colour-transform clones) tracked against `AllocTracker` (~26–48 bytes
/// per pixel on real photos). Sizing the tracker from the validated pixel count rather than
/// Rune's 4-byte-per-pixel RGBA8 output cap lets valid multi-megapixel images (such as 12 MP
/// photos under the 256 MiB RGBA8 limit) decode while still rejecting hidden oversized internal
/// frames before they allocate gigabytes.
#[cfg_attr(not(any(test, all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown"))))), allow(dead_code))]
pub(crate) const WORKING_BYTES_PER_PIXEL: u64 = 64;
/// Baseline working-plane headroom for small images (group/block padding and decoder tables).
#[cfg_attr(not(any(test, all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown"))))), allow(dead_code))]
pub(crate) const MIN_WORKING_BYTES: u64 = 16 * 1024 * 1024;
/// Hard ceiling on `jxl-oxide`'s tracked working-plane memory (4 GiB on 64-bit targets).
#[cfg_attr(not(any(test, all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown"))))), allow(dead_code))]
pub(crate) const MAX_WORKING_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// Computes `jxl-oxide`'s working-plane `AllocTracker` byte limit for an already-validated
/// `w × h` JPEG XL image.
#[cfg_attr(not(any(test, all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown"))))), allow(dead_code))]
pub(crate) fn working_memory_budget(w: u32, h: u32) -> usize {
    let pixels = u64::from(w).saturating_mul(u64::from(h));
    let bytes = pixels
        .saturating_mul(WORKING_BYTES_PER_PIXEL)
        .saturating_add(MIN_WORKING_BYTES)
        .min(MAX_WORKING_BYTES);
    usize::try_from(bytes).unwrap_or(usize::MAX)
}

/// Decodes a JPEG XL image (or the first frame of an animated JPEG XL) to straight-alpha sRGB
/// RGBA8 under `limits`.
#[cfg(all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown"))))]
pub(crate) fn rgba_with_limits(bytes: &[u8], limits: ImageLimits) -> Result<(u32, u32, Vec<u8>), ImageError> {
    codec::decode_jxl(bytes, limits)
}

#[cfg(not(all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown")))))]
pub(crate) fn rgba_with_limits(_: &[u8], _: ImageLimits) -> Result<(u32, u32, Vec<u8>), ImageError> {
    Err(ImageError("JPEG XL images need rune's `jxl` feature".into()))
}

#[cfg(test)]
#[path = "tests.rs"]
pub(crate) mod tests;
