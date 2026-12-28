//! RFC 1950 zlib framing (`CMF`/`FLG` + raw DEFLATE + big-endian Adler-32).

use alloc::vec::Vec;

use crate::adler32::{Adler32, BLOCK_BYTES as ADLER_BLOCK_BYTES, adler32};
use crate::deflate::{RawDeflater, compress_raw_with_scratch};
use crate::error::DeflateError;
use crate::inflate::{
    InflateLimits, InflateProgressHook, inflate_raw_stream_with_progress, initial_buffer,
};
use crate::stream::{DeflateScratch, InflateScratch};

/// Emitted-byte cadence for incremental Adler-32 updates (and retired-prefix callbacks) during
/// one-shot zlib inflation. Keeps newly inflated bytes plus the `<= 32 KiB` LZ77 window (~96 KiB
/// active working set) hot in L1/L2 cache instead of re-reading the entire output buffer after
/// inflation finishes.
const PIPELINE_STEP: usize = 64 * 1024;

/// Decompresses an RFC 1950 zlib stream from `src` with no explicit output cap.
///
/// Prefer [`decompress_zlib_limit`] when decoding untrusted inputs.
pub fn decompress_zlib(src: &[u8]) -> Result<Vec<u8>, DeflateError> {
    decompress_zlib_limit(src, usize::MAX)
}

/// Decompresses an RFC 1950 zlib stream from `src`, rejecting preset dictionaries (`FDICT`),
/// bad headers, checksum mismatches, trailing bytes, and outputs exceeding `max_output_bytes`.
pub fn decompress_zlib_limit(src: &[u8], max_output_bytes: usize) -> Result<Vec<u8>, DeflateError> {
    let mut scratch = InflateScratch::new();
    let mut out = initial_buffer(src.len(), max_output_bytes);
    let consumed = decompress_zlib_with_scratch(src, &mut out, max_output_bytes, &mut scratch)?;
    if consumed != src.len() {
        return Err(DeflateError::TrailingData);
    }
    Ok(out)
}

/// Appends the decompressed payload of one RFC 1950 zlib stream starting at `src[0..]` into `out`
/// (capping total `out.len()` at `max_output_bytes`), reusing `scratch`, and returns the total
/// number of input bytes consumed (header + DEFLATE payload + 4-byte Adler-32 trailer).
pub fn decompress_zlib_with_scratch(
    src: &[u8],
    out: &mut Vec<u8>,
    max_output_bytes: usize,
    scratch: &mut InflateScratch,
) -> Result<usize, DeflateError> {
    decompress_zlib_inner(src, out, max_output_bytes, scratch, None)
}

/// Like [`decompress_zlib_with_scratch`], periodically invoking `on_retired` with the mutable
/// prefix of bytes emitted by this call that have already been fed into Adler-32 and lie strictly
/// behind the active LZ77 sliding window (so callers such as `rune-codecs` can transform completed
/// scanlines in place while they remain hot in L1/L2 cache).
#[doc(hidden)]
pub fn decompress_zlib_with_retired(
    src: &[u8],
    out: &mut Vec<u8>,
    max_output_bytes: usize,
    scratch: &mut InflateScratch,
    on_retired: &mut dyn FnMut(&mut [u8]),
) -> Result<usize, DeflateError> {
    decompress_zlib_inner(src, out, max_output_bytes, scratch, Some(on_retired))
}

fn decompress_zlib_inner(
    src: &[u8],
    out: &mut Vec<u8>,
    max_output_bytes: usize,
    scratch: &mut InflateScratch,
    mut on_retired: Option<&mut dyn FnMut(&mut [u8])>,
) -> Result<usize, DeflateError> {
    if src.len() < 2 {
        return Err(DeflateError::UnexpectedEof);
    }
    let cmf = src[0];
    let flg = src[1];
    let cm = cmf & 0x0f;
    let cinfo = cmf >> 4;
    if cm != 8 || cinfo > 7 || ((u16::from(cmf) << 8) | u16::from(flg)) % 31 != 0 {
        return Err(DeflateError::InvalidHeader);
    }
    if flg & 0x20 != 0 {
        return Err(DeflateError::UnsupportedPresetDict);
    }

    let out_start = out.len();
    let window_size = 1usize << (usize::from(cinfo) + 8);
    let limits = InflateLimits {
        max_window_bytes: window_size,
        ..InflateLimits::new(max_output_bytes)
    };
    let mut adler = Adler32::new();
    let mut adler_pos = 0usize;
    let end_pos = {
        let mut on_progress = |buf: &mut [u8]| {
            // Hash whole Adler-32 blocks so intermediate flushes execute zero tail chunks.
            let hash_len = (buf.len() - adler_pos) & !(ADLER_BLOCK_BYTES - 1);
            if hash_len > 0 {
                adler.update(&buf[adler_pos..adler_pos + hash_len]);
                adler_pos += hash_len;
            }
            if let Some(cb) = on_retired.as_deref_mut() {
                let retired_end = buf.len().saturating_sub(window_size).min(adler_pos);
                if retired_end > 0 {
                    cb(&mut buf[..retired_end]);
                }
            }
        };
        let mut hook = InflateProgressHook::new(out_start, PIPELINE_STEP, &mut on_progress);
        inflate_raw_stream_with_progress(src, 2, out, limits, scratch, Some(&mut hook))?
    };
    let trailer_end = end_pos.checked_add(4).ok_or(DeflateError::UnexpectedEof)?;
    let trailer = src.get(end_pos..trailer_end).ok_or(DeflateError::UnexpectedEof)?;
    let expected = u32::from_be_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
    adler.update(&out[out_start + adler_pos..]);
    if adler.finalize() != expected {
        return Err(DeflateError::ChecksumMismatch);
    }
    Ok(trailer_end)
}

/// Compresses `src` into an RFC 1950 zlib stream at `level` (`0..=9`).
pub fn compress_zlib(src: &[u8], level: u8) -> Vec<u8> {
    let mut scratch = DeflateScratch::new();
    let mut out = Vec::with_capacity(src.len().min(64 * 1024).saturating_add(6));
    compress_zlib_with_scratch(src, level, &mut out, &mut scratch);
    out
}

pub(crate) fn write_zlib_header(level: u8, out: &mut Vec<u8>) {
    let cmf: u8 = 0x78; // CM = 8 (DEFLATE), CINFO = 7 (32 KiB window).
    let flevel: u8 = match level.min(9) {
        0..=1 => 0,
        2..=5 => 1,
        6..=7 => 2,
        _ => 3,
    };
    let mut flg = flevel << 6;
    let rem = ((u16::from(cmf) << 8) | u16::from(flg)) % 31;
    if rem != 0 {
        flg += (31 - rem) as u8;
    }
    out.push(cmf);
    out.push(flg);
}

/// Appends an RFC 1950 zlib stream for `src` at `level` (`0..=9`) into `out`, reusing `scratch`.
pub fn compress_zlib_with_scratch(
    src: &[u8],
    level: u8,
    out: &mut Vec<u8>,
    scratch: &mut DeflateScratch,
) {
    write_zlib_header(level, out);
    compress_raw_with_scratch(src, level, out, scratch);
    out.extend_from_slice(&adler32(src).to_be_bytes());
}

/// Incremental RFC 1950 zlib compressor reusing a caller-owned [`DeflateScratch`] with a bounded
/// rolling input buffer while emitting output byte-identical to [`compress_zlib_with_scratch`].
#[doc(hidden)]
#[derive(Debug)]
pub struct ZlibDeflater {
    level: u8,
    header_written: bool,
    adler: Adler32,
    deflater: RawDeflater,
}

impl ZlibDeflater {
    /// Creates a new streaming zlib compressor at `level` (`0..=9`; values `> 9` clamp to `9`).
    #[inline]
    pub fn new(level: u8) -> Self {
        let level = level.min(9);
        Self {
            level,
            header_written: false,
            adler: Adler32::new(),
            deflater: RawDeflater::new(level),
        }
    }

    /// Feeds `input` into the stream, appending any completed compressed bytes to `out`.
    ///
    /// Callers must pass the same `scratch` across every `write` and the final [`Self::finish`]
    /// call without modifying it in between.
    pub fn write(&mut self, input: &[u8], out: &mut Vec<u8>, scratch: &mut DeflateScratch) {
        if !self.header_written {
            write_zlib_header(self.level, out);
            self.header_written = true;
        }
        if input.is_empty() {
            return;
        }
        self.adler.update(input);
        self.deflater.write(input, out, scratch);
    }

    /// Flushes the final `BFINAL = 1` DEFLATE block and big-endian Adler-32 trailer into `out`.
    pub fn finish(self, out: &mut Vec<u8>, scratch: &mut DeflateScratch) {
        if !self.header_written {
            write_zlib_header(self.level, out);
        }
        self.deflater.finish(out, scratch);
        out.extend_from_slice(&self.adler.finalize().to_be_bytes());
    }
}