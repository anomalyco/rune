//! RIFF/`WEBP` container parser (RFC 9649 Section 2).

use alloc::vec::Vec;
use core::num::NonZeroU16;

use crate::error::{ChunkBudget, DecodeLimits, WebpError, try_alloc_vec};
use crate::{vp8, vp8l};

/// Top-level WebP container layout identified from the first chunk after `RIFF`/`WEBP`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebpKind {
    /// Simple lossy format containing a single `VP8 ` chunk.
    Lossy,
    /// Simple lossless format containing a single `VP8L` chunk.
    Lossless,
    /// Extended format beginning with `VP8X` (alpha, metadata, and/or animation).
    Extended,
}

/// Animation repeat policy from an `ANIM` chunk (RFC 9649 Section 2.7.1.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopCount {
    /// Loop indefinitely (wire value `0`).
    Forever,
    /// Play a fixed number of times (`1..=65535`).
    Times(NonZeroU16),
}

impl Default for LoopCount {
    #[inline]
    fn default() -> Self {
        Self::Times(NonZeroU16::MIN)
    }
}

/// Parsed container dimensions, feature flags, animation header, and metadata for a WebP stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebpInfo {
    /// Canvas width in pixels (`>= 1`).
    pub width: u32,
    /// Canvas height in pixels (`>= 1`).
    pub height: u32,
    /// Top-level container kind (`Lossy`, `Lossless`, or `Extended`).
    pub kind: WebpKind,
    /// `true` if the image advertises or carries an alpha channel.
    pub has_alpha: bool,
    /// `true` if the image is an animated `VP8X` container with `ANIM` and `ANMF` chunks.
    pub is_animated: bool,
    /// Number of `ANMF` frames (`1` for still images, `>= 1` for animated images).
    pub num_frames: u32,
    /// Loop count from `ANIM` (`LoopCount::Times(1)` for still images).
    pub loop_count: LoopCount,
    /// Default canvas background color in `[R, G, B, A]` order (converted from wire `[B, G, R, A]`).
    pub background_color: [u8; 4],
    /// Embedded `ICCP` profile bytes, if present and requested (`None` on `*_into` entrypoints).
    pub icc_profile: Option<Vec<u8>>,
    /// Embedded `EXIF` chunk payload, if present and requested (`None` on `*_into` entrypoints).
    pub exif: Option<Vec<u8>>,
}

impl WebpInfo {
    /// Returns `(width, height)`.
    #[inline]
    pub const fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    #[inline]
    const fn byte_len(&self, channels: usize) -> Option<usize> {
        let Some(pixels) = (self.width as u64).checked_mul(self.height as u64) else {
            return None;
        };
        let Some(total) = pixels.checked_mul(channels as u64) else {
            return None;
        };
        if total > (isize::MAX as u64) {
            return None;
        }
        Some(total as usize)
    }

    /// Returns the exact byte length required for packed `RGBA8` output (`width * height * 4`).
    #[inline]
    pub const fn rgba8_byte_len(&self) -> Option<usize> {
        self.byte_len(4)
    }

    /// Returns the exact byte length required for packed `RGB8` output (`width * height * 3`).
    #[inline]
    pub const fn rgb8_byte_len(&self) -> Option<usize> {
        self.byte_len(3)
    }
}

/// One RIFF chunk slice referencing into the caller's byte buffer.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Chunk<'a> {
    pub(crate) fourcc: [u8; 4],
    pub(crate) payload: &'a [u8],
}

/// Bounds-checked iterator over RIFF chunks with odd-length 1-byte zero-pad validation.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ChunkIter<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ChunkIter<'a> {
    #[inline]
    pub(crate) const fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub(crate) fn next_chunk(
        &mut self,
        budget: &mut ChunkBudget,
    ) -> Result<Option<Chunk<'a>>, WebpError> {
        if self.pos >= self.data.len() {
            return Ok(None);
        }
        budget.take()?;

        let hdr_end = self.pos.checked_add(8).ok_or(WebpError::UnexpectedEof)?;
        if hdr_end > self.data.len() {
            return Err(WebpError::UnexpectedEof);
        }
        let fourcc: [u8; 4] = [
            self.data[self.pos],
            self.data[self.pos + 1],
            self.data[self.pos + 2],
            self.data[self.pos + 3],
        ];
        let size = u32::from_le_bytes([
            self.data[self.pos + 4],
            self.data[self.pos + 5],
            self.data[self.pos + 6],
            self.data[self.pos + 7],
        ]);
        let size_usize = usize::try_from(size).map_err(|_| WebpError::UnexpectedEof)?;
        let data_end = hdr_end.checked_add(size_usize).ok_or(WebpError::UnexpectedEof)?;
        if data_end > self.data.len() {
            return Err(WebpError::UnexpectedEof);
        }
        let payload = &self.data[hdr_end..data_end];
        // RFC 9649 Section 2.3: odd-sized chunks MUST include a single 0x00 pad byte.
        let next = if (size_usize & 1) == 1 {
            let &pad_byte = self.data.get(data_end).ok_or(WebpError::UnexpectedEof)?;
            if pad_byte != 0 {
                return Err(WebpError::InvalidChunk);
            }
            data_end + 1
        } else {
            data_end
        };
        self.pos = next;
        Ok(Some(Chunk { fourcc, payload }))
    }
}

/// Reads an unsigned 24-bit little-endian integer.
#[inline]
pub(crate) const fn read_u24_le(bytes: [u8; 3]) -> u32 {
    (bytes[0] as u32) | ((bytes[1] as u32) << 8) | ((bytes[2] as u32) << 16)
}

/// Decoded bitstream payload kind for a still image or `ANMF` frame.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Bitstream<'a> {
    Vp8 { alpha: Option<&'a [u8]>, data: &'a [u8] },
    Vp8l(&'a [u8]),
}

/// Parsed top-level WebP container payload.
#[derive(Clone, Debug)]
pub(crate) enum ParsedPayload<'a> {
    Still(Bitstream<'a>),
    Animated {
        /// Slice of RIFF body bytes containing all `ANMF` chunks (after `VP8X`).
        body: &'a [u8],
        /// Shared container chunk budget remaining immediately after consuming `VP8X`.
        after_vp8x_budget: ChunkBudget,
    },
}

/// Result of parsing a WebP container without decoding any pixels.
#[derive(Clone, Debug)]
pub(crate) struct ParsedWebp<'a> {
    pub(crate) info: WebpInfo,
    pub(crate) payload: ParsedPayload<'a>,
}

/// Parses a `VP8X` chunk (`>= 10` bytes; trailing future-extension bytes are ignored).
fn parse_vp8x(payload: &[u8], limits: DecodeLimits) -> Result<(u8, u32, u32), WebpError> {
    if payload.len() < 10 {
        return Err(WebpError::InvalidHeader);
    }
    let flags = payload[0];
    let width = read_u24_le([payload[4], payload[5], payload[6]]) + 1;
    let height = read_u24_le([payload[7], payload[8], payload[9]]) + 1;
    // RFC 9649 Section 2.7: the product of canvas width and height MUST fit in 32 bits.
    let pixels = limits.check_dimensions(width, height)?;
    if pixels > u64::from(u32::MAX) {
        return Err(WebpError::InvalidDimensions);
    }
    Ok((flags, width, height))
}

fn copy_metadata(slice: Option<&[u8]>, limits: DecodeLimits) -> Result<Option<Vec<u8>>, WebpError> {
    let Some(data) = slice else {
        return Ok(None);
    };
    let cap = limits.max_metadata_bytes();
    let mut out = try_alloc_vec(data.len(), cap)?;
    out.extend_from_slice(data);
    Ok(Some(out))
}

/// Parses a RIFF/`WEBP` container header, metadata, and chunk spans without decoding pixels.
pub(crate) fn parse_container<'a>(
    bytes: &'a [u8],
    limits: DecodeLimits,
    include_metadata: bool,
) -> Result<ParsedWebp<'a>, WebpError> {
    if bytes.len() < 12 {
        return Err(if bytes.is_empty() || bytes.starts_with(b"RIFF") {
            WebpError::UnexpectedEof
        } else {
            WebpError::InvalidSignature
        });
    }
    if &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return Err(WebpError::InvalidSignature);
    }
    let riff_size = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    if riff_size < 4 {
        return Err(WebpError::InvalidChunk);
    }
    let riff_end = (u64::from(riff_size))
        .checked_add(8)
        .and_then(|v| usize::try_from(v).ok())
        .ok_or(WebpError::UnexpectedEof)?;
    if riff_end > bytes.len() {
        return Err(WebpError::UnexpectedEof);
    }

    let body = &bytes[12..riff_end];
    let mut budget = ChunkBudget::new(limits.max_chunks);
    let mut iter = ChunkIter::new(body);
    let first = iter.next_chunk(&mut budget)?.ok_or(WebpError::MissingData)?;

    match &first.fourcc {
        b"VP8 " => {
            let hdr = vp8::parse_header(first.payload, limits)?;
            drain_simple_trailing(&mut iter, &mut budget)?;
            Ok(ParsedWebp {
                info: WebpInfo {
                    width: hdr.width,
                    height: hdr.height,
                    kind: WebpKind::Lossy,
                    has_alpha: false,
                    is_animated: false,
                    num_frames: 1,
                    loop_count: LoopCount::default(),
                    background_color: [0, 0, 0, 0],
                    icc_profile: None,
                    exif: None,
                },
                payload: ParsedPayload::Still(Bitstream::Vp8 { alpha: None, data: first.payload }),
            })
        }
        b"VP8L" => {
            let hdr = vp8l::parse_header(first.payload, limits)?;
            drain_simple_trailing(&mut iter, &mut budget)?;
            Ok(ParsedWebp {
                info: WebpInfo {
                    width: hdr.width,
                    height: hdr.height,
                    kind: WebpKind::Lossless,
                    has_alpha: hdr.has_alpha,
                    is_animated: false,
                    num_frames: 1,
                    loop_count: LoopCount::default(),
                    background_color: [0, 0, 0, 0],
                    icc_profile: None,
                    exif: None,
                },
                payload: ParsedPayload::Still(Bitstream::Vp8l(first.payload)),
            })
        }
        b"VP8X" => parse_extended(first.payload, body, iter.pos, limits, budget, include_metadata),
        _ => Err(WebpError::InvalidChunk),
    }
}

fn drain_simple_trailing(
    iter: &mut ChunkIter<'_>,
    budget: &mut ChunkBudget,
) -> Result<(), WebpError> {
    while let Some(chunk) = iter.next_chunk(budget)? {
        if matches!(&chunk.fourcc, b"VP8 " | b"VP8L" | b"VP8X" | b"ALPH" | b"ANIM" | b"ANMF") {
            return Err(WebpError::InvalidChunk);
        }
    }
    Ok(())
}

fn parse_extended<'a>(
    vp8x_payload: &'a [u8],
    body: &'a [u8],
    after_vp8x: usize,
    limits: DecodeLimits,
    after_vp8x_budget: ChunkBudget,
    include_metadata: bool,
) -> Result<ParsedWebp<'a>, WebpError> {
    let (flags, width, height) = parse_vp8x(vp8x_payload, limits)?;
    let has_icc_flag = (flags & (1 << 5)) != 0;
    let has_alpha_flag = (flags & (1 << 4)) != 0;
    let has_exif_flag = (flags & (1 << 3)) != 0;
    let is_animated = (flags & (1 << 1)) != 0;

    let tail = &body[after_vp8x..];
    let mut budget = after_vp8x_budget;
    let mut iter = ChunkIter::new(tail);

    let mut icc_slice: Option<&'a [u8]> = None;
    let mut exif_slice: Option<&'a [u8]> = None;
    let mut alpha_slice: Option<&'a [u8]> = None;
    let mut still_stream: Option<Bitstream<'a>> = None;
    let mut anim_info: Option<([u8; 4], LoopCount)> = None;
    let mut num_frames: u32 = 0;

    while let Some(chunk) = iter.next_chunk(&mut budget)? {
        match &chunk.fourcc {
            b"ICCP" => {
                if has_icc_flag && icc_slice.is_none() && still_stream.is_none() && num_frames == 0 {
                    icc_slice = Some(chunk.payload);
                }
            }
            b"EXIF" => {
                if has_exif_flag && exif_slice.is_none() {
                    exif_slice = Some(chunk.payload);
                }
            }
            b"XMP " => {}
            b"ANIM" => {
                if !is_animated {
                    continue;
                }
                if chunk.payload.len() != 6 || anim_info.is_some() {
                    return Err(WebpError::InvalidAnimation);
                }
                // Wire order is [B, G, R, A]; expose [R, G, B, A].
                let bg = [chunk.payload[2], chunk.payload[1], chunk.payload[0], chunk.payload[3]];
                let raw_loop = u16::from_le_bytes([chunk.payload[4], chunk.payload[5]]);
                let lc = NonZeroU16::new(raw_loop).map_or(LoopCount::Forever, LoopCount::Times);
                anim_info = Some((bg, lc));
            }
            b"ANMF" => {
                if !is_animated {
                    continue;
                }
                if anim_info.is_none() {
                    return Err(WebpError::InvalidAnimation);
                }
                if chunk.payload.len() < 16 {
                    return Err(WebpError::InvalidAnimation);
                }
                validate_anmf_bounds(chunk.payload, width, height, limits)?;
                num_frames = num_frames.checked_add(1).ok_or(WebpError::InvalidAnimation)?;
            }
            b"ALPH" => {
                if is_animated || still_stream.is_some() || alpha_slice.is_some() {
                    return Err(WebpError::InvalidChunk);
                }
                alpha_slice = Some(chunk.payload);
            }
            b"VP8 " => {
                if is_animated || still_stream.is_some() {
                    return Err(WebpError::InvalidChunk);
                }
                let hdr = vp8::parse_header(chunk.payload, limits)?;
                if hdr.width != width || hdr.height != height {
                    return Err(WebpError::InvalidDimensions);
                }
                still_stream = Some(Bitstream::Vp8 { alpha: alpha_slice.take(), data: chunk.payload });
            }
            b"VP8L" => {
                if is_animated || still_stream.is_some() || alpha_slice.is_some() {
                    return Err(WebpError::InvalidChunk);
                }
                let hdr = vp8l::parse_header(chunk.payload, limits)?;
                if hdr.width != width || hdr.height != height {
                    return Err(WebpError::InvalidDimensions);
                }
                still_stream = Some(Bitstream::Vp8l(chunk.payload));
            }
            _ => {}
        }
    }

    let icc_profile = if include_metadata { copy_metadata(icc_slice, limits)? } else { None };
    let exif = if include_metadata { copy_metadata(exif_slice, limits)? } else { None };

    if is_animated {
        let Some((background_color, loop_count)) = anim_info else {
            return Err(WebpError::MissingData);
        };
        if num_frames == 0 {
            return Err(WebpError::MissingData);
        }
        Ok(ParsedWebp {
            info: WebpInfo {
                width,
                height,
                kind: WebpKind::Extended,
                has_alpha: has_alpha_flag || background_color[3] < 255,
                is_animated: true,
                num_frames,
                loop_count,
                background_color,
                icc_profile,
                exif,
            },
            payload: ParsedPayload::Animated { body: tail, after_vp8x_budget },
        })
    } else {
        if alpha_slice.is_some() {
            return Err(WebpError::InvalidChunk);
        }
        let stream = still_stream.ok_or(WebpError::MissingData)?;
        let stream_alpha = match stream {
            Bitstream::Vp8 { alpha, .. } => alpha.is_some(),
            Bitstream::Vp8l(d) => vp8l::parse_header(d, limits)?.has_alpha,
        };
        Ok(ParsedWebp {
            info: WebpInfo {
                width,
                height,
                kind: WebpKind::Extended,
                has_alpha: has_alpha_flag || stream_alpha,
                is_animated: false,
                num_frames: 1,
                loop_count: LoopCount::default(),
                background_color: [0, 0, 0, 0],
                icc_profile,
                exif,
            },
            payload: ParsedPayload::Still(stream),
        })
    }
}

/// Parses and bounds-checks the 16-byte `ANMF` header against `(canvas_w, canvas_h)`.
pub(crate) fn validate_anmf_bounds(
    payload: &[u8],
    canvas_w: u32,
    canvas_h: u32,
    limits: DecodeLimits,
) -> Result<(u32, u32, u32, u32, u32, u8), WebpError> {
    if payload.len() < 16 {
        return Err(WebpError::InvalidAnimation);
    }
    let x = read_u24_le([payload[0], payload[1], payload[2]])
        .checked_mul(2)
        .ok_or(WebpError::InvalidAnimation)?;
    let y = read_u24_le([payload[3], payload[4], payload[5]])
        .checked_mul(2)
        .ok_or(WebpError::InvalidAnimation)?;
    let w = read_u24_le([payload[6], payload[7], payload[8]])
        .checked_add(1)
        .ok_or(WebpError::InvalidAnimation)?;
    let h = read_u24_le([payload[9], payload[10], payload[11]])
        .checked_add(1)
        .ok_or(WebpError::InvalidAnimation)?;
    let duration_ms = read_u24_le([payload[12], payload[13], payload[14]]);
    let flags = payload[15];

    let _ = limits.check_dimensions(w, h)?;
    let right = x.checked_add(w).ok_or(WebpError::InvalidAnimation)?;
    let bottom = y.checked_add(h).ok_or(WebpError::InvalidAnimation)?;
    if right > canvas_w || bottom > canvas_h {
        return Err(WebpError::InvalidAnimation);
    }
    Ok((x, y, w, h, duration_ms, flags))
}