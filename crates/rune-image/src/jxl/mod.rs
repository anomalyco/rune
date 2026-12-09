//! JPEG XL images (`jxl` feature), decoded natively by `jxl-oxide` (pure Rust) as straight-alpha
//! sRGB RGBA8. Animated JPEG XL renders its first frame (matching the web path).
//!
//! Header sniffing and preflight dimension validation compile on every target (including `wasm32`
//! and builds with `jxl` disabled) so both the web header check and the native decoder share one
//! parser for bare codestreams (`FF 0A`) and ISO-BMFF containers (`00 00 00 0C 4A 58 4C 20 ...`).
use crate::header::{be_u32, check_dimensions, read_bmff_box};
use crate::{ImageError, ImageLimits};

#[cfg(all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod codec;

/// 12-byte JPEG XL ISOBMFF container signature box (ISO/IEC 18181-2).
pub(crate) const JXL_CONTAINER_SIG: [u8; 12] = [
    0x00, 0x00, 0x00, 0x0c, b'J', b'X', b'L', b' ', 0x0d, 0x0a, 0x87, 0x0a,
];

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

/// Whether `bytes` begin with a bare JPEG XL codestream or an ISO-BMFF JPEG XL container.
pub(crate) fn is_jxl(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xff, 0x0a]) || bytes.starts_with(&JXL_CONTAINER_SIG)
}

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

/// Validates a JPEG XL codestream or container header against `limits`.
#[cfg_attr(not(any(test, all(target_arch = "wasm32", target_os = "unknown"), feature = "svg", feature = "jxl")), allow(dead_code))]
pub(crate) fn check_limits_with(bytes: &[u8], limits: ImageLimits) -> Result<(), ImageError> {
    dimensions_with_limits(bytes, limits).map(|_| ())
}

/// Parses and validates the declared `(width, height)` from a JPEG XL codestream or ISO-BMFF
/// container against `limits` without allocating decoded buffers.
#[cfg_attr(not(any(test, all(target_arch = "wasm32", target_os = "unknown"), feature = "svg", feature = "jxl")), allow(dead_code))]
pub(crate) fn dimensions_with_limits(bytes: &[u8], limits: ImageLimits) -> Result<(u32, u32), ImageError> {
    if bytes.starts_with(&[0xff, 0x0a]) {
        check_jxl_codestream(bytes, limits)
    } else if bytes.starts_with(&JXL_CONTAINER_SIG) {
        check_jxl_container(bytes, limits)
    } else {
        Err(ImageError("invalid JPEG XL header".into()))
    }
}

/// LSB-first bit reader for JPEG XL codestream `SizeHeader` (ISO/IEC 18181-1 §11.2).
#[cfg_attr(not(any(test, all(target_arch = "wasm32", target_os = "unknown"), feature = "svg", feature = "jxl")), allow(dead_code))]
struct JxlBits<'a> {
    bytes: &'a [u8],
    bit_pos: usize,
}

#[cfg_attr(not(any(test, all(target_arch = "wasm32", target_os = "unknown"), feature = "svg", feature = "jxl")), allow(dead_code))]
impl<'a> JxlBits<'a> {
    fn new(bytes: &'a [u8]) -> Self { Self { bytes, bit_pos: 0 } }

    fn read(&mut self, n: usize) -> Option<u32> {
        debug_assert!(n <= 30);
        let end = self.bit_pos.checked_add(n)?;
        if end > self.bytes.len().saturating_mul(8) { return None; }
        let mut val = 0u32;
        for i in 0..n {
            let pos = self.bit_pos + i;
            let bit = (self.bytes[pos / 8] >> (pos % 8)) & 1;
            val |= u32::from(bit) << i;
        }
        self.bit_pos = end;
        Some(val)
    }

    fn read_u2s(&mut self) -> Option<u32> {
        let bits = match self.read(2)? {
            0 => 9,
            1 => 13,
            2 => 18,
            _ => 30,
        };
        self.read(bits)
    }
}

#[cfg_attr(not(any(test, all(target_arch = "wasm32", target_os = "unknown"), feature = "svg", feature = "jxl")), allow(dead_code))]
fn check_jxl_codestream(bytes: &[u8], limits: ImageLimits) -> Result<(u32, u32), ImageError> {
    let invalid = || ImageError("invalid JPEG XL header".into());
    if !bytes.starts_with(&[0xff, 0x0a]) {
        return Err(invalid());
    }
    let mut bits = JxlBits::new(&bytes[2..]);
    let small = bits.read(1).ok_or_else(invalid)? != 0;
    let ysize = if small {
        (bits.read(5).ok_or_else(invalid)? + 1) * 8
    } else {
        bits.read_u2s().ok_or_else(invalid)? + 1
    };
    let ratio = bits.read(3).ok_or_else(invalid)?;
    let xsize: u64 = match ratio {
        0 => {
            if small {
                u64::from(bits.read(5).ok_or_else(invalid)? + 1) * 8
            } else {
                u64::from(bits.read_u2s().ok_or_else(invalid)? + 1)
            }
        }
        1 => u64::from(ysize),
        2 => u64::from(ysize) * 12 / 10,
        3 => u64::from(ysize) * 4 / 3,
        4 => u64::from(ysize) * 3 / 2,
        5 => u64::from(ysize) * 16 / 9,
        6 => u64::from(ysize) * 5 / 4,
        _ => u64::from(ysize) * 2,
    };
    let w = u32::try_from(xsize).unwrap_or(u32::MAX);
    check_dimensions(w, ysize, limits)?;
    Ok((w, ysize))
}

#[cfg_attr(not(any(test, all(target_arch = "wasm32", target_os = "unknown"), feature = "svg", feature = "jxl")), allow(dead_code))]
fn append_jxl_head(buf: &mut [u8; 16], len: &mut usize, chunk: &[u8]) {
    let take = (buf.len() - *len).min(chunk.len());
    buf[*len..*len + take].copy_from_slice(&chunk[..take]);
    *len += take;
}

#[cfg_attr(not(any(test, all(target_arch = "wasm32", target_os = "unknown"), feature = "svg", feature = "jxl")), allow(dead_code))]
fn check_jxl_container(bytes: &[u8], limits: ImageLimits) -> Result<(u32, u32), ImageError> {
    let invalid = || ImageError("invalid JPEG XL container".into());
    let mut pos = JXL_CONTAINER_SIG.len();
    let mut version: Option<u32> = None;
    let mut codestream = [0u8; 16];
    let mut codestream_len = 0usize;
    let mut saw_jxlp = false;
    let mut saw_last_jxlp = false;
    let mut next_jxlp = 0u32;
    let mut pending_jxlp: [Option<(&[u8], bool)>; 16] = [None; 16];

    while let Some((kind, payload, next)) = read_bmff_box(bytes, pos, invalid)? {
        pos = next;
        if version.is_none() {
            if &kind != b"ftyp" || payload.len() < 8 || &payload[0..4] != b"jxl " {
                return Err(invalid());
            }
            let ver = be_u32(payload, 4).ok_or_else(invalid)?;
            if ver > 1 { return Err(invalid()); }
            version = Some(ver);
            continue;
        }
        match &kind {
            b"ftyp" => return Err(invalid()),
            b"jxlc" => {
                if saw_jxlp { return Err(invalid()); }
                return check_jxl_codestream(payload, limits);
            }
            b"jxlp" => {
                if saw_last_jxlp || payload.len() < 4 { return Err(invalid()); }
                saw_jxlp = true;
                let raw = be_u32(payload, 0).ok_or_else(invalid)?;
                let is_last = (raw & 0x8000_0000) != 0;
                let idx = raw & 0x7fff_ffff;
                let chunk = &payload[4..];
                if idx < next_jxlp {
                    return Err(invalid());
                }
                if idx == next_jxlp {
                    append_jxl_head(&mut codestream, &mut codestream_len, chunk);
                    if is_last {
                        saw_last_jxlp = true;
                    } else {
                        next_jxlp = next_jxlp.checked_add(1).ok_or_else(invalid)?;
                        while let Some(slot) = pending_jxlp.get_mut(next_jxlp as usize) {
                            let Some((pchunk, plast)) = slot.take() else { break };
                            append_jxl_head(&mut codestream, &mut codestream_len, pchunk);
                            if plast {
                                saw_last_jxlp = true;
                                break;
                            }
                            next_jxlp = next_jxlp.checked_add(1).ok_or_else(invalid)?;
                        }
                    }
                } else {
                    if version != Some(1) { return Err(invalid()); }
                    let slot = pending_jxlp.get_mut(idx as usize).ok_or_else(invalid)?;
                    if slot.is_some() { return Err(invalid()); }
                    *slot = Some((chunk, is_last));
                }
                // Signature (2 B) + maximum SizeHeader (68 bits = 9 B) fits in 11 bytes.
                if codestream_len >= 11 {
                    return check_jxl_codestream(&codestream[..codestream_len], limits);
                }
            }
            _ => {}
        }
    }
    if codestream_len > 0 {
        check_jxl_codestream(&codestream[..codestream_len], limits)
    } else {
        Err(invalid())
    }
}

#[cfg(test)]
#[path = "tests.rs"]
pub(crate) mod tests;
