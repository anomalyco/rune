//! Zero-dependency, bounded JPEG XL header sniffing and `SizeHeader` validation.
//!
//! Compiles under `feature = "runtime"` independently of the `jxl` decode module so
//! `probe_raster`, `probe_raster_with_format`, and web header preflight validate bare
//! codestreams (`FF 0A`) and ISO-BMFF containers (`JXL ` signature box + `jxlc`/`jxlp`) even when
//! JPEG XL decoding is disabled.
#![forbid(unsafe_code)]

use super::{be_u32, check_dimensions, read_bmff_box};
use crate::{ImageError, ImageLimits};

/// 12-byte JPEG XL ISOBMFF container signature box (ISO/IEC 18181-2).
pub(crate) const JXL_CONTAINER_SIG: [u8; 12] = [
    0x00, 0x00, 0x00, 0x0c, b'J', b'X', b'L', b' ', 0x0d, 0x0a, 0x87, 0x0a,
];

/// Whether `bytes` begin with a bare JPEG XL codestream or an ISO-BMFF JPEG XL container.
pub(crate) fn is_jxl(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xff, 0x0a]) || bytes.starts_with(&JXL_CONTAINER_SIG)
}

/// Parses and validates the declared `(width, height)` from a JPEG XL codestream or ISO-BMFF
/// container against `limits` without allocating decoded buffers.
pub(crate) fn dimensions_with_limits(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<(u32, u32), ImageError> {
    if bytes.starts_with(&[0xff, 0x0a]) {
        check_jxl_codestream(bytes, limits)
    } else if bytes.starts_with(&JXL_CONTAINER_SIG) {
        check_jxl_container(bytes, limits)
    } else {
        Err(ImageError("invalid JPEG XL header".into()))
    }
}

/// LSB-first bit reader for JPEG XL codestream `SizeHeader` (ISO/IEC 18181-1 §11.2).
struct JxlBits<'a> {
    bytes: &'a [u8],
    bit_pos: usize,
}

impl<'a> JxlBits<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, bit_pos: 0 }
    }

    fn read(&mut self, n: usize) -> Option<u32> {
        debug_assert!(n <= 30);
        let end = self.bit_pos.checked_add(n)?;
        if end > self.bytes.len().saturating_mul(8) {
            return None;
        }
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

fn append_jxl_head(buf: &mut [u8; 16], len: &mut usize, chunk: &[u8]) {
    let take = (buf.len() - *len).min(chunk.len());
    buf[*len..*len + take].copy_from_slice(&chunk[..take]);
    *len += take;
}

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
            if ver > 1 {
                return Err(invalid());
            }
            version = Some(ver);
            continue;
        }
        match &kind {
            b"ftyp" => return Err(invalid()),
            b"jxlc" => {
                if saw_jxlp {
                    return Err(invalid());
                }
                return check_jxl_codestream(payload, limits);
            }
            b"jxlp" => {
                if saw_last_jxlp || payload.len() < 4 {
                    return Err(invalid());
                }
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
                            let Some((pchunk, plast)) = slot.take() else {
                                break;
                            };
                            append_jxl_head(&mut codestream, &mut codestream_len, pchunk);
                            if plast {
                                saw_last_jxlp = true;
                                break;
                            }
                            next_jxlp = next_jxlp.checked_add(1).ok_or_else(invalid)?;
                        }
                    }
                } else {
                    if version != Some(1) {
                        return Err(invalid());
                    }
                    let slot = pending_jxlp.get_mut(idx as usize).ok_or_else(invalid)?;
                    if slot.is_some() {
                        return Err(invalid());
                    }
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
