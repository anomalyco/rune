//! Fast pure-Rust PNG encoder with optional adaptive row filtering and metadata chunks.

use alloc::vec::Vec;

use rune_deflate::{
    Crc32, DEFAULT_LEVEL, DeflateScratch, ZlibDeflater, compress_zlib_with_scratch,
};

use crate::error::{try_alloc_vec, try_alloc_zeroed};
use crate::CodecError;

use super::filter::{RowFilter, filter_row, filter_row_adaptive};
use super::{
    BitDepth, Chromaticities, Cicp, ColorType, MAX_PNG_U31, PNG_SIGNATURE, PixelDimensions,
    SrgbIntent,
};

/// Maximum single `IDAT` payload length (16 MiB keeps chunks comfortably below PNG's 2 GiB cap).
const MAX_IDAT_CHUNK: usize = 16 * 1024 * 1024;

/// Maximum number of `tEXt` metadata entries accepted in [`EncodeOptions::text`].
pub const MAX_TEXT_ENTRIES: usize = 64;

/// Maximum aggregate encoded `tEXt` payload size in bytes (`keyword + NUL + value` across all
/// entries in [`EncodeOptions::text`]).
pub const MAX_TEXT_BYTES: usize = 256 * 1024;

/// Scanline filter selection strategy for PNG encoding.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FilterStrategy {
    /// Picks whichever of `None`/`Sub`/`Up`/`Average`/`Paeth` yields the lowest residual SAD.
    #[default]
    Adaptive,
    /// Filter 0 (raw bytes).
    None,
    /// Filter 1 (left predictor).
    Sub,
    /// Filter 2 (up predictor).
    Up,
    /// Filter 3 (average of left and up predictors).
    Average,
    /// Filter 4 (Paeth predictor).
    Paeth,
}

/// Optional settings and metadata chunks emitted by the PNG encoder.
#[derive(Clone, Copy, Debug)]
pub struct EncodeOptions<'a> {
    /// DEFLATE compression level (`0..=9`; defaults to `6`).
    pub compression: u8,
    /// Scanline filter selection strategy (defaults to [`FilterStrategy::Adaptive`]).
    pub filter: FilterStrategy,
    /// Optional `sRGB` rendering intent chunk.
    pub srgb: Option<SrgbIntent>,
    /// Optional `iCCP` chunk as `(profile_name, raw_icc_bytes)`.
    ///
    /// `profile_name` must encode to `1..=79` non-NUL Latin-1 bytes.
    pub iccp: Option<(&'a str, &'a [u8])>,
    /// Optional PNG Third Edition `cICP` chunk.
    pub cicp: Option<Cicp>,
    /// Optional `gAMA` value (gamma * 100,000).
    pub gamma: Option<u32>,
    /// Optional `cHRM` chromaticities chunk.
    pub chrm: Option<Chromaticities>,
    /// Optional `pHYs` physical pixel dimensions chunk.
    pub phys: Option<PixelDimensions>,
    /// Optional raw `eXIf` chunk payload.
    pub exif: Option<&'a [u8]>,
    /// Optional uncompressed `tEXt` metadata entries as `(keyword, value)` pairs, emitted in order
    /// before `IDAT` (defaults to `&[]`).
    ///
    /// Each `keyword` must encode to `1..=79` printable Latin-1 bytes (`0x20..=0x7E` or
    /// `0xA1..=0xFF`) with no leading, trailing, or consecutive spaces. Each `value` must contain
    /// only non-NUL Latin-1 characters (`U+0001..=U+00FF`). At most [`MAX_TEXT_ENTRIES`] entries
    /// and [`MAX_TEXT_BYTES`] aggregate encoded payload bytes (`keyword + NUL + value`) are
    /// accepted; invalid or oversized entries return [`CodecError::InvalidEncodeOptions`] before
    /// allocating output buffers.
    pub text: &'a [(&'a str, &'a str)],
}

impl Default for EncodeOptions<'_> {
    #[inline]
    fn default() -> Self {
        Self {
            compression: DEFAULT_LEVEL,
            filter: FilterStrategy::Adaptive,
            srgb: None,
            iccp: None,
            cicp: None,
            gamma: None,
            chrm: None,
            phys: None,
            exif: None,
            text: &[],
        }
    }
}

/// Encodes packed RGBA8 pixels (`width * height * 4` bytes) with default compression and adaptive
/// filtering.
pub fn encode_rgba8(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, CodecError> {
    encode_rgba8_with_options(width, height, rgba, &EncodeOptions::default())
}

/// Encodes packed RGBA8 pixels with custom [`EncodeOptions`].
pub fn encode_rgba8_with_options(
    width: u32,
    height: u32,
    rgba: &[u8],
    opts: &EncodeOptions<'_>,
) -> Result<Vec<u8>, CodecError> {
    encode_raw(width, height, ColorType::Rgba, BitDepth::Eight, rgba, None, None, opts)
}

/// Encodes packed big-endian RGBA16 pixels (`width * height * 8` bytes) with custom options.
pub fn encode_rgba16_with_options(
    width: u32,
    height: u32,
    rgba16_be: &[u8],
    opts: &EncodeOptions<'_>,
) -> Result<Vec<u8>, CodecError> {
    encode_raw(width, height, ColorType::Rgba, BitDepth::Sixteen, rgba16_be, None, None, opts)
}

/// Encodes packed RGB8 pixels (`width * height * 3` bytes) with default options.
pub fn encode_rgb8(width: u32, height: u32, rgb: &[u8]) -> Result<Vec<u8>, CodecError> {
    encode_rgb8_with_options(width, height, rgb, &EncodeOptions::default())
}

/// Encodes packed RGB8 pixels with custom [`EncodeOptions`].
pub fn encode_rgb8_with_options(
    width: u32,
    height: u32,
    rgb: &[u8],
    opts: &EncodeOptions<'_>,
) -> Result<Vec<u8>, CodecError> {
    encode_raw(width, height, ColorType::Rgb, BitDepth::Eight, rgb, None, None, opts)
}

/// Encodes packed 8-bit grayscale pixels (`width * height` bytes) with default options.
pub fn encode_gray8(width: u32, height: u32, gray: &[u8]) -> Result<Vec<u8>, CodecError> {
    encode_gray8_with_options(width, height, gray, &EncodeOptions::default())
}

/// Encodes packed 8-bit grayscale pixels with custom [`EncodeOptions`].
pub fn encode_gray8_with_options(
    width: u32,
    height: u32,
    gray: &[u8],
    opts: &EncodeOptions<'_>,
) -> Result<Vec<u8>, CodecError> {
    encode_raw(width, height, ColorType::Grayscale, BitDepth::Eight, gray, None, None, opts)
}

/// Encodes native PNG scanlines for any valid `(color_type, bit_depth)` combination.
///
/// Sub-byte formats must be packed MSB-first with each row padded to a whole byte. 16-bit samples
/// must be big-endian. `palette` is required for [`ColorType::Indexed`] and forbidden for
/// grayscale color types; `trns` is forwarded verbatim after validating its length against the
/// color type and palette.
pub fn encode_raw(
    width: u32,
    height: u32,
    color_type: ColorType,
    bit_depth: BitDepth,
    data: &[u8],
    palette: Option<&[[u8; 3]]>,
    trns: Option<&[u8]>,
    opts: &EncodeOptions<'_>,
) -> Result<Vec<u8>, CodecError> {
    if width == 0 || height == 0 || width > MAX_PNG_U31 || height > MAX_PNG_U31 {
        return Err(CodecError::InvalidDimensions);
    }
    if !color_type.valid_bit_depth(bit_depth) {
        return Err(CodecError::UnsupportedFormat);
    }
    if let Some(pal) = palette {
        if matches!(color_type, ColorType::Grayscale | ColorType::GrayscaleAlpha)
            || pal.is_empty()
            || pal.len() > 256
        {
            return Err(CodecError::InvalidPalette);
        }
        if color_type == ColorType::Indexed && pal.len() > (1usize << bit_depth.bits()) {
            return Err(CodecError::InvalidPalette);
        }
    } else if color_type == ColorType::Indexed {
        return Err(CodecError::InvalidPalette);
    }
    if let Some(t) = trns {
        let ok = match color_type {
            ColorType::Grayscale => t.len() == 2,
            ColorType::Rgb => t.len() == 6,
            ColorType::Indexed => palette.is_some_and(|p| t.len() <= p.len()),
            ColorType::GrayscaleAlpha | ColorType::Rgba => false,
        };
        if !ok {
            return Err(CodecError::InvalidTransparency);
        }
    }

    let row_bits = u64::from(width)
        .checked_mul(color_type.channels() as u64)
        .and_then(|n| n.checked_mul(u64::from(bit_depth.bits())))
        .ok_or(CodecError::InvalidDimensions)?;
    let row_bytes_u64 = row_bits.div_ceil(8);
    let expected_u64 = row_bytes_u64
        .checked_mul(u64::from(height))
        .ok_or(CodecError::InvalidDimensions)?;
    let expected = usize::try_from(expected_u64).map_err(|_| CodecError::InvalidDimensions)?;
    if data.len() != expected {
        return Err(CodecError::InvalidBufferLength { expected, actual: data.len() });
    }
    let row_bytes = row_bytes_u64 as usize;
    let text_wire_bytes = validate_text_entries(opts.text)?;

    let mut out = try_alloc_vec(64, isize::MAX as usize)?;
    out.extend_from_slice(&PNG_SIGNATURE);

    // IHDR
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = bit_depth.bits();
    ihdr[9] = color_type as u8;
    write_chunk(&mut out, *b"IHDR", &ihdr)?;

    let level = opts.compression.min(9);
    let mut scratch = DeflateScratch::new();

    if let Some(cicp) = opts.cicp {
        if cicp.matrix_coefficients != 0 {
            return Err(CodecError::InvalidEncodeOptions);
        }
        let payload = [
            cicp.color_primaries,
            cicp.transfer_characteristics,
            cicp.matrix_coefficients,
            u8::from(cicp.video_full_range),
        ];
        write_chunk(&mut out, *b"cICP", &payload)?;
    }
    if let Some((name, icc_bytes)) = opts.iccp {
        if icc_bytes.len() > MAX_PNG_U31 as usize {
            return Err(CodecError::InvalidEncodeOptions);
        }
        let kw_len = validate_latin1_keyword(name)?;
        let mut payload = try_alloc_vec(kw_len + 2, isize::MAX as usize)?;
        push_latin1(name, &mut payload);
        payload.push(0); // NUL terminator
        payload.push(0); // compression method = deflate/zlib
        compress_zlib_with_scratch(icc_bytes, level, &mut payload, &mut scratch);
        write_chunk(&mut out, *b"iCCP", &payload)?;
    }
    if let Some(intent) = opts.srgb {
        write_chunk(&mut out, *b"sRGB", &[intent as u8])?;
    }
    if let Some(gamma) = opts.gamma {
        write_chunk(&mut out, *b"gAMA", &gamma.to_be_bytes())?;
    }
    if let Some(c) = opts.chrm {
        let mut payload = [0u8; 32];
        payload[0..4].copy_from_slice(&c.white_x.to_be_bytes());
        payload[4..8].copy_from_slice(&c.white_y.to_be_bytes());
        payload[8..12].copy_from_slice(&c.red_x.to_be_bytes());
        payload[12..16].copy_from_slice(&c.red_y.to_be_bytes());
        payload[16..20].copy_from_slice(&c.green_x.to_be_bytes());
        payload[20..24].copy_from_slice(&c.green_y.to_be_bytes());
        payload[24..28].copy_from_slice(&c.blue_x.to_be_bytes());
        payload[28..32].copy_from_slice(&c.blue_y.to_be_bytes());
        write_chunk(&mut out, *b"cHRM", &payload)?;
    }
    if let Some(pal) = palette {
        let mut payload = try_alloc_vec(pal.len() * 3, isize::MAX as usize)?;
        for rgb in pal {
            payload.extend_from_slice(rgb);
        }
        write_chunk(&mut out, *b"PLTE", &payload)?;
    }
    if let Some(t) = trns {
        write_chunk(&mut out, *b"tRNS", t)?;
    }
    if let Some(phys) = opts.phys {
        let mut payload = [0u8; 9];
        payload[0..4].copy_from_slice(&phys.x_per_unit.to_be_bytes());
        payload[4..8].copy_from_slice(&phys.y_per_unit.to_be_bytes());
        payload[8] = phys.unit as u8;
        write_chunk(&mut out, *b"pHYs", &payload)?;
    }
    if let Some(exif) = opts.exif {
        write_chunk(&mut out, *b"eXIf", exif)?;
    }
    if text_wire_bytes > 0 {
        out.try_reserve(text_wire_bytes).map_err(|_| CodecError::OutOfMemory)?;
        for &(keyword, value) in opts.text {
            write_text_chunk(&mut out, keyword, value);
        }
    }

    // Filter and compress scanlines incrementally straight into `out` to avoid materializing the
    // full filtered frame or a separate compressed staging buffer.
    if level == 0 {
        let add = stored_png_tail_len(row_bytes, height as usize)?;
        out.try_reserve_exact(add).map_err(|_| CodecError::OutOfMemory)?;
    }
    let bpp = (color_type.channels() * usize::from(bit_depth.bits())).div_ceil(8);
    let mut best = if matches!(opts.filter, FilterStrategy::Adaptive) {
        try_alloc_zeroed(row_bytes, isize::MAX as usize)?
    } else {
        Vec::new()
    };
    let mut candidate = if matches!(opts.filter, FilterStrategy::None) {
        Vec::new()
    } else {
        try_alloc_zeroed(row_bytes, isize::MAX as usize)?
    };

    let mut idat_header = begin_idat(&mut out)?;
    let mut deflater = ZlibDeflater::new(level);
    for y in 0..(height as usize) {
        let src = &data[y * row_bytes..(y + 1) * row_bytes];
        let prev = if y == 0 { &[][..] } else { &data[(y - 1) * row_bytes..y * row_bytes] };
        let (chosen, row) = match opts.filter {
            FilterStrategy::Adaptive => {
                filter_row_adaptive(bpp, prev, src, &mut best, &mut candidate)
            }
            FilterStrategy::None => (RowFilter::None, src),
            FilterStrategy::Sub => {
                filter_row(RowFilter::Sub, bpp, prev, src, &mut candidate);
                (RowFilter::Sub, candidate.as_slice())
            }
            FilterStrategy::Up => {
                filter_row(RowFilter::Up, bpp, prev, src, &mut candidate);
                (RowFilter::Up, candidate.as_slice())
            }
            FilterStrategy::Average => {
                filter_row(RowFilter::Average, bpp, prev, src, &mut candidate);
                (RowFilter::Average, candidate.as_slice())
            }
            FilterStrategy::Paeth => {
                filter_row(RowFilter::Paeth, bpp, prev, src, &mut candidate);
                (RowFilter::Paeth, candidate.as_slice())
            }
        };
        deflater.write(&[chosen as u8], &mut out, &mut scratch);
        deflater.write(row, &mut out, &mut scratch);
        split_overflow_idats(&mut out, &mut idat_header)?;
    }
    drop(candidate);
    drop(best);

    deflater.finish(&mut out, &mut scratch);
    finish_idat(&mut out, &mut idat_header)?;
    write_chunk(&mut out, *b"IEND", &[])?;
    Ok(out)
}

/// Validates all `tEXt` entries against PNG Latin-1 rules and encoder bounds without allocating,
/// returning their total encoded wire length (including 12-byte chunk framing per entry).
fn validate_text_entries(entries: &[(&str, &str)]) -> Result<usize, CodecError> {
    if entries.len() > MAX_TEXT_ENTRIES {
        return Err(CodecError::InvalidEncodeOptions);
    }
    let mut total_payload = 0usize;
    let mut total_wire = 0usize;
    for &(keyword, value) in entries {
        let kw_len = validate_latin1_keyword(keyword)?;
        let remaining = MAX_TEXT_BYTES
            .checked_sub(total_payload)
            .and_then(|r| r.checked_sub(kw_len + 1))
            .ok_or(CodecError::InvalidEncodeOptions)?;
        let val_len = validate_latin1_text(value, remaining)?;
        let payload_len = kw_len + 1 + val_len;
        debug_assert!(payload_len <= MAX_PNG_U31 as usize);
        total_payload += payload_len;
        total_wire = total_wire
            .checked_add(payload_len + 12)
            .ok_or(CodecError::InvalidEncodeOptions)?;
    }
    Ok(total_wire)
}

/// Validates a PNG Latin-1 keyword (1..=79 printable bytes in `0x20..=0x7E` or `0xA1..=0xFF`,
/// with no leading, trailing, or consecutive spaces) and returns its encoded byte length.
fn validate_latin1_keyword(name: &str) -> Result<usize, CodecError> {
    // Every Latin-1 scalar value is at most 2 UTF-8 bytes.
    if name.is_empty() || name.len() > 79 * 2 {
        return Err(CodecError::InvalidEncodeOptions);
    }
    let mut len = 0usize;
    let mut prev_space = false;
    for ch in name.chars() {
        let cp = ch as u32;
        if !matches!(cp, 0x20..=0x7E | 0xA1..=0xFF) || len >= 79 {
            return Err(CodecError::InvalidEncodeOptions);
        }
        if cp == u32::from(b' ') {
            if len == 0 || prev_space {
                return Err(CodecError::InvalidEncodeOptions);
            }
            prev_space = true;
        } else {
            prev_space = false;
        }
        len += 1;
    }
    if len == 0 || prev_space {
        return Err(CodecError::InvalidEncodeOptions);
    }
    Ok(len)
}

/// Validates a PNG `tEXt` value (non-NUL Latin-1 scalar values `0x01..=0xFF`) within `max_len`
/// encoded bytes and returns its encoded Latin-1 byte length.
fn validate_latin1_text(value: &str, max_len: usize) -> Result<usize, CodecError> {
    // Every Latin-1 scalar value is at most 2 UTF-8 bytes.
    if value.len() > max_len.saturating_mul(2) {
        return Err(CodecError::InvalidEncodeOptions);
    }
    if value.is_ascii() {
        if value.len() > max_len || value.as_bytes().contains(&0) {
            return Err(CodecError::InvalidEncodeOptions);
        }
        return Ok(value.len());
    }
    let mut len = 0usize;
    for ch in value.chars() {
        let cp = ch as u32;
        if !matches!(cp, 0x01..=0xFF) || len >= max_len {
            return Err(CodecError::InvalidEncodeOptions);
        }
        len += 1;
    }
    Ok(len)
}

/// Appends a pre-validated Latin-1 string (`U+0000..=U+00FF`) as single-byte ISO/IEC 8859-1.
fn push_latin1(s: &str, out: &mut Vec<u8>) {
    if s.is_ascii() {
        out.extend_from_slice(s.as_bytes());
    } else {
        for ch in s.chars() {
            debug_assert!((ch as u32) <= 0xFF);
            out.push(ch as u8);
        }
    }
}

/// Appends one pre-validated `tEXt` chunk directly into `out` (caller must reserve capacity).
fn write_text_chunk(out: &mut Vec<u8>, keyword: &str, value: &str) {
    let header = out.len();
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(b"tEXt");
    let data_start = out.len();
    push_latin1(keyword, out);
    out.push(0);
    push_latin1(value, out);
    let data_len = out.len() - data_start;
    debug_assert!(data_len <= MAX_TEXT_BYTES && data_len <= MAX_PNG_U31 as usize);
    out[header..header + 4].copy_from_slice(&(data_len as u32).to_be_bytes());
    let mut hasher = Crc32::new();
    hasher.update(&out[header + 4..]);
    out.extend_from_slice(&hasher.finalize().to_be_bytes());
}

fn stored_png_tail_len(row_bytes: usize, height: usize) -> Result<usize, CodecError> {
    let stride = row_bytes.checked_add(1).ok_or(CodecError::OutOfMemory)?;
    let filtered_len = stride.checked_mul(height).ok_or(CodecError::OutOfMemory)?;
    let blocks = filtered_len.div_ceil(65_535);
    let zlib_len = blocks
        .checked_mul(5)
        .and_then(|n| n.checked_add(filtered_len))
        .and_then(|n| n.checked_add(6))
        .ok_or(CodecError::OutOfMemory)?;
    let idat_chunks = zlib_len.div_ceil(MAX_IDAT_CHUNK);
    idat_chunks
        .checked_add(1)
        .and_then(|n| n.checked_mul(12))
        .and_then(|n| n.checked_add(zlib_len))
        .ok_or(CodecError::OutOfMemory)
}

fn begin_idat(out: &mut Vec<u8>) -> Result<usize, CodecError> {
    out.try_reserve(8).map_err(|_| CodecError::OutOfMemory)?;
    let header = out.len();
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(b"IDAT");
    Ok(header)
}

fn split_overflow_idats(out: &mut Vec<u8>, idat_header: &mut usize) -> Result<(), CodecError> {
    loop {
        let header = *idat_header;
        let data_start = header + 8;
        if out.len() - data_start <= MAX_IDAT_CHUNK {
            return Ok(());
        }
        let split = data_start + MAX_IDAT_CHUNK;
        let tail_len = out.len() - split;
        out[header..header + 4].copy_from_slice(&(MAX_IDAT_CHUNK as u32).to_be_bytes());
        let mut hasher = Crc32::new();
        hasher.update(&out[header + 4..split]);
        let crc = hasher.finalize().to_be_bytes();
        out.try_reserve(12).map_err(|_| CodecError::OutOfMemory)?;
        out.resize(out.len() + 12, 0);
        out.copy_within(split..split + tail_len, split + 12);
        out[split..split + 4].copy_from_slice(&crc);
        out[split + 4..split + 8].copy_from_slice(&[0; 4]);
        out[split + 8..split + 12].copy_from_slice(b"IDAT");
        *idat_header = split + 4;
    }
}

fn finish_idat(out: &mut Vec<u8>, idat_header: &mut usize) -> Result<(), CodecError> {
    split_overflow_idats(out, idat_header)?;
    let header = *idat_header;
    let data_len = out.len() - (header + 8);
    debug_assert!(data_len <= MAX_IDAT_CHUNK);
    out[header..header + 4].copy_from_slice(&(data_len as u32).to_be_bytes());
    let mut hasher = Crc32::new();
    hasher.update(&out[header + 4..]);
    out.try_reserve(4).map_err(|_| CodecError::OutOfMemory)?;
    out.extend_from_slice(&hasher.finalize().to_be_bytes());
    Ok(())
}

fn write_chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) -> Result<(), CodecError> {
    let len = u32::try_from(data.len())
        .ok()
        .filter(|&n| n <= MAX_PNG_U31)
        .ok_or(CodecError::InvalidEncodeOptions)?;
    let add = data.len().checked_add(12).ok_or(CodecError::OutOfMemory)?;
    out.try_reserve(add).map_err(|_| CodecError::OutOfMemory)?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&kind);
    out.extend_from_slice(data);
    let mut hasher = Crc32::new();
    hasher.update(&kind);
    hasher.update(data);
    out.extend_from_slice(&hasher.finalize().to_be_bytes());
    Ok(())
}