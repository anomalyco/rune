//! PNG chunk framing, CRC-32 validation, ordering checks, and metadata parsers.

use alloc::string::String;
use alloc::vec::Vec;

use rune_deflate::{Crc32, InflateScratch, ZlibInflater, decompress_zlib_with_scratch};

use crate::error::{map_deflate_err, try_alloc_vec};
use crate::{CodecError, DecodeLimits};

use super::{
    AnimationControl, BitDepth, BlendOp, Chromaticities, Cicp, ColorType, DisposeOp, FrameControl,
    IccProfile, InterlaceMethod, MAX_PNG_U31, PNG_SIGNATURE, PixelDimensions, PngHeader, PngInfo,
    SrgbIntent, Transparency, Unit,
};

/// Byte-slice span referencing a chunk payload inside the caller's input buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ChunkSpan {
    pub(crate) kind: [u8; 4],
    pub(crate) start: usize,
    pub(crate) end: usize,
}

impl ChunkSpan {
    #[inline]
    pub(crate) fn data<'a>(&self, bytes: &'a [u8]) -> &'a [u8] {
        &bytes[self.start..self.end]
    }
}

/// Zero-copy, CRC-32-verifying iterator over PNG chunks starting right after [`PNG_SIGNATURE`].
#[derive(Clone, Debug)]
pub(crate) struct ChunkIter<'a> {
    bytes: &'a [u8],
    pos: usize,
    done: bool,
}

impl<'a> ChunkIter<'a> {
    /// Verifies the 8-byte PNG signature and returns a chunk iterator positioned at `IHDR`.
    pub(crate) fn new(bytes: &'a [u8]) -> Result<Self, CodecError> {
        if bytes.len() < PNG_SIGNATURE.len() {
            return Err(CodecError::UnexpectedEof);
        }
        if bytes[..8] != PNG_SIGNATURE {
            return Err(CodecError::InvalidSignature);
        }
        Ok(Self { bytes, pos: 8, done: false })
    }

    /// Peeks the next chunk's 4-byte ASCII type without validating its CRC-32.
    #[inline]
    pub(crate) fn peek_kind(&self) -> Option<[u8; 4]> {
        if self.done {
            return None;
        }
        let h = self.bytes.get(self.pos..self.pos.checked_add(8)?)?;
        Some([h[4], h[5], h[6], h[7]])
    }

    /// Reads and CRC-verifies the next chunk, returning `Ok(None)` only after `IEND`.
    #[inline]
    pub(crate) fn next_chunk(&mut self) -> Result<Option<ChunkSpan>, CodecError> {
        self.next_chunk_with_crc(true)
    }

    /// Reads the next chunk (validating framing, length, and bounds), optionally verifying CRC-32.
    pub(crate) fn next_chunk_with_crc(
        &mut self,
        verify_crc: bool,
    ) -> Result<Option<ChunkSpan>, CodecError> {
        if self.done {
            return Ok(None);
        }
        let header_end = self.pos.checked_add(8).ok_or(CodecError::UnexpectedEof)?;
        if header_end > self.bytes.len() {
            return Err(CodecError::UnexpectedEof);
        }
        let len_u32 = u32::from_be_bytes([
            self.bytes[self.pos],
            self.bytes[self.pos + 1],
            self.bytes[self.pos + 2],
            self.bytes[self.pos + 3],
        ]);
        if len_u32 > MAX_PNG_U31 {
            return Err(CodecError::InvalidChunk);
        }
        let kind = [
            self.bytes[self.pos + 4],
            self.bytes[self.pos + 5],
            self.bytes[self.pos + 6],
            self.bytes[self.pos + 7],
        ];
        if !kind.iter().all(u8::is_ascii_alphabetic) {
            return Err(CodecError::InvalidChunk);
        }
        let len = usize::try_from(len_u32).map_err(|_| CodecError::InvalidChunk)?;
        let data_end = header_end.checked_add(len).ok_or(CodecError::UnexpectedEof)?;
        let crc_end = data_end.checked_add(4).ok_or(CodecError::UnexpectedEof)?;
        if crc_end > self.bytes.len() {
            return Err(CodecError::UnexpectedEof);
        }
        if verify_crc {
            let expected_crc = u32::from_be_bytes([
                self.bytes[data_end],
                self.bytes[data_end + 1],
                self.bytes[data_end + 2],
                self.bytes[data_end + 3],
            ]);
            let mut hasher = Crc32::new();
            hasher.update(&kind);
            hasher.update(&self.bytes[header_end..data_end]);
            let actual_crc = hasher.finalize();
            if actual_crc != expected_crc {
                return Err(CodecError::CrcMismatch {
                    chunk: kind,
                    expected: expected_crc,
                    actual: actual_crc,
                });
            }
        }
        self.pos = crc_end;
        if &kind == b"IEND" {
            if len != 0 {
                return Err(CodecError::InvalidChunk);
            }
            if self.pos != self.bytes.len() {
                return Err(CodecError::TrailingData);
            }
            self.done = true;
        }
        Ok(Some(ChunkSpan { kind, start: header_end, end: data_end }))
    }

    #[inline]
    pub(crate) fn pos(&self) -> usize {
        self.pos
    }

    #[inline]
    pub(crate) fn state(&self) -> (usize, bool) {
        (self.pos, self.done)
    }

    #[inline]
    pub(crate) fn from_state(bytes: &'a [u8], pos: usize, done: bool) -> Self {
        Self { bytes, pos, done }
    }
}

#[inline]
pub(crate) const fn is_critical(kind: [u8; 4]) -> bool {
    kind[0] & 0x20 == 0
}

/// Zero-allocation byte range describing a run of matching `IDAT` or `fdAT` chunks inside the
/// caller's source PNG buffer (which may contain already-validated intervening ancillary chunks
/// when `kind == *b"fdAT"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ChunkRun {
    pub(crate) kind: [u8; 4],
    pub(crate) payload_skip: usize,
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) non_empty_count: usize,
    pub(crate) total_bytes: usize,
    pub(crate) first_payload: (usize, usize),
}

impl ChunkRun {
    #[inline]
    pub(crate) const fn empty(kind: [u8; 4], payload_skip: usize) -> Self {
        Self {
            kind,
            payload_skip,
            start: 0,
            end: 0,
            non_empty_count: 0,
            total_bytes: 0,
            first_payload: (0, 0),
        }
    }

    #[inline]
    pub(crate) fn record(&mut self, chunk: ChunkSpan, payload_start: usize, payload_end: usize) {
        let chunk_start = chunk.start - 8;
        let chunk_end = chunk.end + 4;
        if self.end == 0 {
            self.start = chunk_start;
        }
        self.end = chunk_end;
        if payload_start < payload_end {
            if self.non_empty_count == 0 {
                self.first_payload = (payload_start, payload_end);
            }
            self.non_empty_count += 1;
            self.total_bytes = self.total_bytes.saturating_add(payload_end - payload_start);
        }
    }

    #[inline]
    pub(crate) const fn is_empty(self) -> bool {
        self.non_empty_count == 0
    }
}

/// Zero-allocation cursor walking matching chunk payloads inside a [`ChunkRun`], optionally
/// validating each matching chunk's IEEE 802.3 CRC-32 as it is visited.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ChunkCursor {
    kind: [u8; 4],
    payload_skip: usize,
    pos: usize,
    end: usize,
    verify_crc: bool,
}

impl ChunkCursor {
    #[inline]
    pub(crate) const fn new(run: ChunkRun, verify_crc: bool) -> Self {
        Self {
            kind: run.kind,
            payload_skip: run.payload_skip,
            pos: run.start,
            end: run.end,
            verify_crc,
        }
    }

    /// Returns the next non-empty matching chunk payload range `(start, end)` inside `bytes`.
    pub(crate) fn next_payload_range(
        &mut self,
        bytes: &[u8],
    ) -> Result<Option<(usize, usize)>, CodecError> {
        while self.pos < self.end {
            let mut iter = ChunkIter::from_state(bytes, self.pos, false);
            let is_match = iter.peek_kind() == Some(self.kind);
            let Some(chunk) = iter.next_chunk_with_crc(self.verify_crc && is_match)? else {
                return Ok(None);
            };
            self.pos = iter.pos();
            if chunk.kind == self.kind {
                let p_start =
                    chunk.start.checked_add(self.payload_skip).ok_or(CodecError::InvalidChunk)?;
                if p_start > chunk.end {
                    return Err(CodecError::InvalidAnimation);
                }
                if p_start < chunk.end {
                    return Ok(Some((p_start, chunk.end)));
                }
            }
        }
        Ok(None)
    }

    /// Verifies any remaining empty matching chunks' CRCs (when `verify_crc` is `true`) and
    /// returns `true` if any non-empty payload byte remains.
    #[inline]
    pub(crate) fn drain_and_has_more(&mut self, bytes: &[u8]) -> Result<bool, CodecError> {
        Ok(self.next_payload_range(bytes)?.is_some())
    }
}

#[inline]
fn read_be_u32(data: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([data[offset], data[offset + 1], data[offset + 2], data[offset + 3]])
}

#[inline]
fn read_be_u16(data: &[u8], offset: usize) -> u16 {
    u16::from_be_bytes([data[offset], data[offset + 1]])
}

/// Parses and validates a 13-byte `IHDR` payload.
pub(crate) fn parse_ihdr(data: &[u8]) -> Result<PngHeader, CodecError> {
    if data.len() != 13 {
        return Err(CodecError::InvalidHeader);
    }
    let width = read_be_u32(data, 0);
    let height = read_be_u32(data, 4);
    if width == 0 || height == 0 || width > MAX_PNG_U31 || height > MAX_PNG_U31 {
        return Err(CodecError::InvalidDimensions);
    }
    let bit_depth = BitDepth::from_byte(data[8]).ok_or(CodecError::InvalidHeader)?;
    let color_type = ColorType::from_byte(data[9]).ok_or(CodecError::InvalidHeader)?;
    if !color_type.valid_bit_depth(bit_depth) {
        return Err(CodecError::InvalidHeader);
    }
    if data[10] != 0 || data[11] != 0 {
        return Err(CodecError::UnsupportedFormat);
    }
    let interlace = match data[12] {
        0 => InterlaceMethod::None,
        1 => InterlaceMethod::Adam7,
        _ => return Err(CodecError::UnsupportedFormat),
    };
    Ok(PngHeader { width, height, bit_depth, color_type, interlace })
}

/// Parses an APNG `fcTL` chunk payload (26 bytes) against the canvas dimensions.
pub(crate) fn parse_fctl(
    data: &[u8],
    canvas_w: u32,
    canvas_h: u32,
) -> Result<FrameControl, CodecError> {
    if data.len() != 26 {
        return Err(CodecError::InvalidAnimation);
    }
    let sequence_number = read_be_u32(data, 0);
    let width = read_be_u32(data, 4);
    let height = read_be_u32(data, 8);
    let x_offset = read_be_u32(data, 12);
    let y_offset = read_be_u32(data, 16);
    if width == 0
        || height == 0
        || x_offset.checked_add(width).is_none_or(|e| e > canvas_w)
        || y_offset.checked_add(height).is_none_or(|e| e > canvas_h)
    {
        return Err(CodecError::InvalidAnimation);
    }
    let delay_num = read_be_u16(data, 20);
    let delay_den = read_be_u16(data, 22);
    let dispose_op = match data[24] {
        0 => DisposeOp::None,
        1 => DisposeOp::Background,
        2 => DisposeOp::Previous,
        _ => return Err(CodecError::InvalidAnimation),
    };
    let blend_op = match data[25] {
        0 => BlendOp::Source,
        1 => BlendOp::Over,
        _ => return Err(CodecError::InvalidAnimation),
    };
    Ok(FrameControl {
        sequence_number,
        width,
        height,
        x_offset,
        y_offset,
        delay_num,
        delay_den,
        dispose_op,
        blend_op,
    })
}

fn parse_plte(
    data: &[u8],
    color_type: ColorType,
    bit_depth: BitDepth,
    max_bytes: usize,
) -> Result<Vec<[u8; 3]>, CodecError> {
    if matches!(color_type, ColorType::Grayscale | ColorType::GrayscaleAlpha)
        || data.is_empty()
        || data.len() % 3 != 0
        || data.len() > 256 * 3
    {
        return Err(CodecError::InvalidPalette);
    }
    let count = data.len() / 3;
    if color_type == ColorType::Indexed && count > (1usize << bit_depth.bits()) {
        return Err(CodecError::InvalidPalette);
    }
    if data.len() > max_bytes {
        return Err(CodecError::MemoryLimitExceeded { needed: Some(data.len()), max: max_bytes });
    }
    let mut palette = Vec::new();
    palette.try_reserve_exact(count).map_err(|_| CodecError::OutOfMemory)?;
    for rgb in data.chunks_exact(3) {
        palette.push([rgb[0], rgb[1], rgb[2]]);
    }
    Ok(palette)
}

fn parse_trns(
    data: &[u8],
    color_type: ColorType,
    palette_len: Option<usize>,
    max_bytes: usize,
) -> Result<Transparency, CodecError> {
    match color_type {
        ColorType::Grayscale if data.len() == 2 => Ok(Transparency::Gray(read_be_u16(data, 0))),
        ColorType::Rgb if data.len() == 6 => {
            Ok(Transparency::Rgb(read_be_u16(data, 0), read_be_u16(data, 2), read_be_u16(data, 4)))
        }
        ColorType::Indexed => {
            let plen = palette_len.ok_or(CodecError::InvalidTransparency)?;
            if data.len() > plen || data.len() > 256 {
                return Err(CodecError::InvalidTransparency);
            }
            let mut alphas = try_alloc_vec(data.len(), max_bytes)?;
            alphas.extend_from_slice(data);
            Ok(Transparency::Indexed(alphas))
        }
        _ => Err(CodecError::InvalidTransparency),
    }
}

fn parse_iccp(
    data: &[u8],
    max_bytes: usize,
    scratch: &mut InflateScratch,
) -> Result<IccProfile, CodecError> {
    let Some(nul) = data.iter().position(|&b| b == 0) else {
        return Err(CodecError::InvalidMetadata);
    };
    if nul == 0 || nul > 79 {
        return Err(CodecError::InvalidMetadata);
    }
    let Some(&method) = data.get(nul + 1) else {
        return Err(CodecError::InvalidMetadata);
    };
    if method != 0 {
        return Err(CodecError::UnsupportedFormat);
    }
    let compressed = &data[nul + 2..];
    if compressed.is_empty() {
        return Err(CodecError::InvalidMetadata);
    }
    let init_cap = compressed.len().saturating_mul(2).clamp(256, 64 * 1024).min(max_bytes);
    let mut profile = try_alloc_vec(init_cap, max_bytes)?;
    let consumed = decompress_zlib_with_scratch(compressed, &mut profile, max_bytes, scratch)
        .map_err(|e| map_deflate_err(e, max_bytes))?;
    if consumed != compressed.len() {
        return Err(CodecError::TrailingData);
    }
    let name_bytes: usize = data[..nul].iter().map(|&b| char::from(b).len_utf8()).sum();
    if name_bytes > max_bytes {
        return Err(CodecError::MemoryLimitExceeded { needed: Some(name_bytes), max: max_bytes });
    }
    let mut name = String::new();
    name.try_reserve_exact(name_bytes).map_err(|_| CodecError::OutOfMemory)?;
    for &b in &data[..nul] {
        name.push(char::from(b));
    }
    Ok(IccProfile { name, data: profile })
}

fn parse_srgb(data: &[u8]) -> Result<SrgbIntent, CodecError> {
    match data {
        [0] => Ok(SrgbIntent::Perceptual),
        [1] => Ok(SrgbIntent::RelativeColorimetric),
        [2] => Ok(SrgbIntent::Saturation),
        [3] => Ok(SrgbIntent::AbsoluteColorimetric),
        _ => Err(CodecError::InvalidMetadata),
    }
}

fn parse_cicp(data: &[u8]) -> Result<Cicp, CodecError> {
    if data.len() != 4 || data[3] > 1 {
        return Err(CodecError::InvalidMetadata);
    }
    Ok(Cicp {
        color_primaries: data[0],
        transfer_characteristics: data[1],
        matrix_coefficients: data[2],
        video_full_range: data[3] == 1,
    })
}

fn parse_chrm(data: &[u8]) -> Result<Chromaticities, CodecError> {
    if data.len() != 32 {
        return Err(CodecError::InvalidMetadata);
    }
    Ok(Chromaticities {
        white_x: read_be_u32(data, 0),
        white_y: read_be_u32(data, 4),
        red_x: read_be_u32(data, 8),
        red_y: read_be_u32(data, 12),
        green_x: read_be_u32(data, 16),
        green_y: read_be_u32(data, 20),
        blue_x: read_be_u32(data, 24),
        blue_y: read_be_u32(data, 28),
    })
}

fn parse_phys(data: &[u8]) -> Result<PixelDimensions, CodecError> {
    if data.len() != 9 {
        return Err(CodecError::InvalidMetadata);
    }
    let unit = match data[8] {
        0 => Unit::Unspecified,
        1 => Unit::Meter,
        _ => return Err(CodecError::InvalidMetadata),
    };
    Ok(PixelDimensions { x_per_unit: read_be_u32(data, 0), y_per_unit: read_be_u32(data, 4), unit })
}

pub(crate) fn parse_exif(data: &[u8], max_bytes: usize) -> Result<Vec<u8>, CodecError> {
    let mut out = try_alloc_vec(data.len(), max_bytes)?;
    out.extend_from_slice(data);
    Ok(out)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum IdatState {
    Before,
    In,
    After,
}

/// Controls how [`parse_png`] walks `IDAT` chunks and stops relative to `IEND`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ParseMode {
    /// Scan and CRC-verify all chunks through `IEND`.
    Full,
    /// Scan through `IEND`, CRC-verifying all non-`IDAT` chunks while deferring `IDAT` CRC-32
    /// checks to [`super::PngStreamReader`]'s [`ChunkCursor`] so `IDAT` bytes are hashed once.
    Stream,
    /// Require `acTL` before the first `IDAT` (failing fast with [`CodecError::MissingData`] on
    /// peeking `IDAT` without hashing it) and pause on the first post-`IDAT` chunk.
    Apng,
}

/// Parsed chunks up to the end of `IDAT` (in [`ParseMode::Apng`]) or through `IEND`.
pub(crate) struct ParsedPng<'a> {
    pub(crate) info: PngInfo,
    pub(crate) idat_run: ChunkRun,
    pub(crate) iter: ChunkIter<'a>,
    pub(crate) peeked: Option<ChunkSpan>,
}

/// Parses `IHDR` (enforcing `limits.check_dimensions`), metadata chunks, and the `IDAT` run.
pub(crate) fn parse_png<'a>(
    bytes: &'a [u8],
    limits: DecodeLimits,
    scratch: &mut InflateScratch,
    mode: ParseMode,
) -> Result<ParsedPng<'a>, CodecError> {
    let mut iter = ChunkIter::new(bytes)?;
    let first = iter.next_chunk()?.ok_or(CodecError::MissingData)?;
    if &first.kind != b"IHDR" {
        return Err(CodecError::InvalidHeader);
    }
    let header = parse_ihdr(first.data(bytes))?;
    limits.check_dimensions(header.width, header.height)?;

    let mut info = PngInfo::from_header(header);
    let mut idat_run = ChunkRun::empty(*b"IDAT", 0);
    let mut idat_state = IdatState::Before;
    let mut saw_iend = false;
    let mut peeked = None;

    loop {
        let next_is_idat = iter.peek_kind() == Some(*b"IDAT");
        if mode == ParseMode::Apng && next_is_idat && info.actl.is_none() {
            return Err(CodecError::MissingData);
        }
        let verify_crc = !(mode == ParseMode::Stream && next_is_idat);
        let Some(chunk) = iter.next_chunk_with_crc(verify_crc)? else {
            break;
        };
        if &chunk.kind == b"IDAT" {
            if idat_state == IdatState::After {
                return Err(CodecError::InvalidChunk);
            }
            if idat_state == IdatState::Before {
                if info.color_type == ColorType::Indexed && info.palette.is_none() {
                    return Err(CodecError::MissingData);
                }
                idat_state = IdatState::In;
            }
            idat_run.record(chunk, chunk.start, chunk.end);
            continue;
        }
        if idat_state == IdatState::In {
            idat_state = IdatState::After;
            if mode == ParseMode::Apng {
                if &chunk.kind != b"IEND" {
                    peeked = Some(chunk);
                }
                break;
            }
        }
        let data = chunk.data(bytes);
        let before_idat = idat_state == IdatState::Before;
        let before_plte = before_idat && info.palette.is_none();

        match &chunk.kind {
            b"IEND" => {
                saw_iend = true;
                break;
            }
            b"IHDR" => return Err(CodecError::InvalidChunk),
            b"PLTE" if before_idat && info.palette.is_none() && info.trns.is_none() => {
                info.palette = Some(parse_plte(data, info.color_type, info.bit_depth, limits.max_bytes)?);
            }
            b"tRNS" if before_idat && info.trns.is_none() => {
                let plen = info.palette.as_ref().map(Vec::len);
                info.trns = Some(parse_trns(data, info.color_type, plen, limits.max_bytes)?);
            }
            b"iCCP" if before_plte && info.iccp.is_none() => {
                info.iccp = Some(parse_iccp(data, limits.max_bytes, scratch)?);
            }
            b"sRGB" if before_plte && info.srgb.is_none() => info.srgb = Some(parse_srgb(data)?),
            b"cICP" if before_plte && info.cicp.is_none() => info.cicp = Some(parse_cicp(data)?),
            b"gAMA" if before_plte && info.gamma.is_none() => {
                if data.len() != 4 {
                    return Err(CodecError::InvalidMetadata);
                }
                info.gamma = Some(read_be_u32(data, 0));
            }
            b"cHRM" if before_plte && info.chrm.is_none() => info.chrm = Some(parse_chrm(data)?),
            b"pHYs" if before_idat && info.phys.is_none() => info.phys = Some(parse_phys(data)?),
            b"eXIf" if info.exif.is_none() => {
                info.exif = Some(parse_exif(data, limits.max_bytes)?);
            }
            b"PLTE" | b"tRNS" | b"iCCP" | b"sRGB" | b"cICP" | b"gAMA" | b"cHRM" | b"pHYs"
            | b"eXIf" => return Err(CodecError::InvalidChunk),
            b"acTL" => {
                if !before_idat || info.actl.is_some() || data.len() != 8 {
                    return Err(CodecError::InvalidAnimation);
                }
                let num_frames = read_be_u32(data, 0);
                let num_plays = read_be_u32(data, 4);
                if num_frames == 0 {
                    return Err(CodecError::InvalidAnimation);
                }
                info.actl = Some(AnimationControl { num_frames, num_plays });
            }
            b"fcTL" => {
                if before_idat {
                    if info.default_frame_control.is_some() {
                        return Err(CodecError::InvalidAnimation);
                    }
                    let fc = parse_fctl(data, info.width, info.height)?;
                    if fc.width != info.width
                        || fc.height != info.height
                        || fc.x_offset != 0
                        || fc.y_offset != 0
                        || fc.sequence_number != 0
                    {
                        return Err(CodecError::InvalidAnimation);
                    }
                    info.default_frame_control = Some(fc);
                }
            }
            b"fdAT" if before_idat => return Err(CodecError::InvalidAnimation),
            _ => {
                if is_critical(chunk.kind) {
                    return Err(CodecError::UnsupportedCriticalChunk(chunk.kind));
                }
            }
        }
    }

    if idat_state == IdatState::Before {
        return Err(CodecError::MissingData);
    }
    if mode != ParseMode::Apng && !saw_iend {
        return Err(CodecError::UnexpectedEof);
    }
    Ok(ParsedPng { info, idat_run, iter, peeked })
}

/// Inflates the zlib datastream across a [`ChunkRun`] with strict output-size checking.
///
/// Single-chunk runs inflate directly via `decompress_zlib_with_scratch` reusing `scratch`.
/// Multi-chunk runs feed each payload slice directly into [`ZlibInflater`] via [`ChunkCursor`]
/// without allocating a span table or concatenating compressed bytes into a scratch buffer.
pub(crate) fn inflate_run(
    bytes: &[u8],
    run: ChunkRun,
    expected_len: usize,
    limits: DecodeLimits,
    scratch: &mut InflateScratch,
) -> Result<Vec<u8>, CodecError> {
    if run.is_empty() {
        return Err(CodecError::UnexpectedEof);
    }
    let cap_limit = expected_len.min(limits.max_bytes);
    let init_cap = run.total_bytes.saturating_mul(4).max(4096).min(cap_limit);
    if run.non_empty_count == 1 {
        let (s, e) = run.first_payload;
        let compressed = &bytes[s..e];
        let mut inflated = try_alloc_vec(init_cap, cap_limit)?;
        let consumed = decompress_zlib_with_scratch(compressed, &mut inflated, expected_len, scratch)
            .map_err(|e| map_deflate_err(e, cap_limit))?;
        if consumed != compressed.len() {
            return Err(CodecError::TrailingData);
        }
        if inflated.len() != expected_len {
            return Err(CodecError::UnexpectedEof);
        }
        return Ok(inflated);
    }

    let mut inflated = try_alloc_vec(init_cap, cap_limit)?;
    let mut inflater = ZlibInflater::new_with_limit(expected_len as u64);
    let mut cursor = ChunkCursor::new(run, false);
    let mut written = 0usize;
    let pump = |inflater: &mut ZlibInflater,
                inflated: &mut Vec<u8>,
                written: &mut usize,
                slice: &[u8]|
     -> Result<usize, CodecError> {
        let mut pos = 0usize;
        loop {
            if *written == inflated.len() && *written < expected_len {
                if *written == inflated.capacity() {
                    let target = (*written).saturating_mul(2).max(4096).min(expected_len);
                    inflated
                        .try_reserve_exact(target - *written)
                        .map_err(|_| CodecError::OutOfMemory)?;
                }
                let write_end = inflated.capacity().min(expected_len);
                inflated.resize(write_end, 0);
            }
            let write_end = inflated.len();
            let progress = inflater
                .decompress(&slice[pos..], &mut inflated[*written..write_end])
                .map_err(|e| map_deflate_err(e, cap_limit))?;
            *written += progress.written;
            pos += progress.consumed;
            if progress.done || (progress.consumed == 0 && progress.written == 0) {
                return Ok(pos);
            }
        }
    };

    while let Some((s, e)) = cursor.next_payload_range(bytes)? {
        if inflater.is_done() {
            return Err(CodecError::TrailingData);
        }
        let slice = &bytes[s..e];
        let consumed = pump(&mut inflater, &mut inflated, &mut written, slice)?;
        if inflater.is_done() && consumed < slice.len() {
            return Err(CodecError::TrailingData);
        }
    }
    if !inflater.is_done() {
        let _ = pump(&mut inflater, &mut inflated, &mut written, &[])?;
    }
    if !inflater.is_done() {
        return Err(CodecError::UnexpectedEof);
    }
    if inflater.buffered_input() > 0 {
        return Err(CodecError::TrailingData);
    }
    inflated.truncate(written);
    if inflated.len() != expected_len {
        return Err(CodecError::UnexpectedEof);
    }
    Ok(inflated)
}