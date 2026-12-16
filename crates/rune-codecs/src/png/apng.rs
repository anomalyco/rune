//! Streaming APNG (`acTL` / `fcTL` / `fdAT`) decoder.

use alloc::vec::Vec;

use rune_deflate::InflateScratch;

use crate::{AlphaMode, CodecError, DecodeLimits};

use super::chunks::{ChunkIter, ChunkSpan, is_critical, parse_exif, parse_fctl, parse_png, push_span};
use super::decode::decode_frame_rgba8;
use super::pixel::PaletteLut;
use super::{AnimationControl, ApngFrame, PngInfo};

/// Lazy frame-by-frame APNG decoder with reusable zlib scratch buffers.
///
/// Validates `acTL`, `fcTL`, and `fdAT` sequence numbers strictly (`0, 1, 2, ...`), verifies
/// chunk CRCs as frames are visited, and decodes each frame's sub-rectangle directly to RGBA8
/// (straight or premultiplied) without copying single-chunk `IDAT`/`fdAT` payloads.
#[derive(Debug)]
pub struct ApngDecoder<'a> {
    bytes: &'a [u8],
    info: PngInfo,
    actl: AnimationControl,
    limits: DecodeLimits,
    idat_spans: Vec<(usize, usize)>,
    iter: ChunkIter<'a>,
    peeked: Option<ChunkSpan>,
    palette_straight: Option<PaletteLut>,
    palette_premul: Option<PaletteLut>,
    scratch: InflateScratch,
    concat_buf: Vec<u8>,
    frame_spans: Vec<(usize, usize)>,
    decoded_frames: u32,
    expected_seq: u32,
    default_is_frame_zero: bool,
    finished: bool,
}

impl<'a> ApngDecoder<'a> {
    /// Opens an APNG stream and parses its header, metadata, `acTL`, and `IDAT` spans.
    ///
    /// Returns [`CodecError::MissingData`] if the PNG has no `acTL` chunk.
    pub fn new(bytes: &'a [u8], limits: DecodeLimits) -> Result<Self, CodecError> {
        let mut scratch = InflateScratch::new();
        let parsed = parse_png(bytes, limits, &mut scratch, true)?;
        let Some(actl) = parsed.info.actl else {
            return Err(CodecError::MissingData);
        };
        let palette_straight = PaletteLut::from_info(&parsed.info, AlphaMode::Straight)?;
        let palette_premul = PaletteLut::from_info(&parsed.info, AlphaMode::Premultiplied)?;
        let default_is_frame_zero = parsed.info.default_frame_control.is_some();
        let expected_seq = if default_is_frame_zero { 1 } else { 0 };
        Ok(Self {
            bytes,
            info: parsed.info,
            actl,
            limits,
            idat_spans: parsed.idat_spans,
            iter: parsed.iter,
            peeked: parsed.peeked,
            palette_straight,
            palette_premul,
            scratch,
            concat_buf: Vec::new(),
            frame_spans: Vec::new(),
            decoded_frames: 0,
            expected_seq,
            default_is_frame_zero,
            finished: false,
        })
    }

    /// Returns parsed PNG metadata (updated if a post-`IDAT` `eXIf` chunk is encountered).
    #[inline]
    pub fn info(&self) -> &PngInfo {
        &self.info
    }

    /// Returns the APNG `acTL` frame count and loop count.
    #[inline]
    pub const fn animation_control(&self) -> AnimationControl {
        self.actl
    }

    /// Returns `true` when the `IDAT` default image is a static fallback thumbnail rather than
    /// animation frame 0 (i.e. no `fcTL` preceded `IDAT`).
    #[inline]
    pub const fn has_default_image_only(&self) -> bool {
        !self.default_is_frame_zero
    }

    /// Returns the number of animation frames decoded so far.
    #[inline]
    pub const fn decoded_frames(&self) -> u32 {
        self.decoded_frames
    }

    /// Decodes the PNG's default `IDAT` image into packed RGBA8.
    pub fn read_default_image(&mut self, alpha: AlphaMode) -> Result<Vec<u8>, CodecError> {
        let lut = match alpha {
            AlphaMode::Straight => self.palette_straight.as_ref(),
            AlphaMode::Premultiplied => self.palette_premul.as_ref(),
        };
        decode_frame_rgba8(
            self.bytes,
            &self.idat_spans,
            &self.info,
            lut,
            self.info.width,
            self.info.height,
            self.limits,
            alpha,
            &mut self.scratch,
            &mut self.concat_buf,
        )
    }

    /// Decodes and returns the next animation frame, or `Ok(None)` once all `num_frames` frames
    /// and the trailing `IEND` chunk have been validated.
    pub fn next_frame(&mut self, alpha: AlphaMode) -> Result<Option<ApngFrame>, CodecError> {
        if self.finished {
            return Ok(None);
        }
        if self.decoded_frames == self.actl.num_frames {
            self.verify_trailing_chunks()?;
            self.finished = true;
            return Ok(None);
        }

        if self.decoded_frames == 0 && self.default_is_frame_zero {
            let control = self.info.default_frame_control.ok_or(CodecError::InvalidAnimation)?;
            let lut = match alpha {
                AlphaMode::Straight => self.palette_straight.as_ref(),
                AlphaMode::Premultiplied => self.palette_premul.as_ref(),
            };
            let pixels = decode_frame_rgba8(
                self.bytes,
                &self.idat_spans,
                &self.info,
                lut,
                control.width,
                control.height,
                self.limits,
                alpha,
                &mut self.scratch,
                &mut self.concat_buf,
            )?;
            self.decoded_frames = 1;
            return Ok(Some(ApngFrame { control, pixels }));
        }

        // Locate the next `fcTL` chunk.
        let control = loop {
            let Some(chunk) = self.take_chunk()? else {
                return Err(CodecError::InvalidAnimation);
            };
            match &chunk.kind {
                b"fcTL" => {
                    let fc = parse_fctl(chunk.data(self.bytes), self.info.width, self.info.height)?;
                    if fc.sequence_number != self.expected_seq {
                        return Err(CodecError::InvalidAnimation);
                    }
                    self.expected_seq =
                        self.expected_seq.checked_add(1).ok_or(CodecError::InvalidAnimation)?;
                    break fc;
                }
                b"fdAT" | b"IEND" => return Err(CodecError::InvalidAnimation),
                _ => self.handle_post_idat_chunk(chunk)?,
            }
        };

        // Collect all `fdAT` chunks until the next `fcTL` or `IEND`, validating any intervening
        // ancillary chunks and rejecting unknown critical chunks or misplaced pre-IDAT chunks.
        self.frame_spans.clear();
        let mut saw_fdat = false;
        while let Some(chunk) = self.take_chunk()? {
            match &chunk.kind {
                b"fdAT" => {
                    let data = chunk.data(self.bytes);
                    if data.len() < 4 {
                        return Err(CodecError::InvalidAnimation);
                    }
                    let seq = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                    if seq != self.expected_seq {
                        return Err(CodecError::InvalidAnimation);
                    }
                    self.expected_seq =
                        self.expected_seq.checked_add(1).ok_or(CodecError::InvalidAnimation)?;
                    saw_fdat = true;
                    if chunk.start + 4 < chunk.end {
                        push_span(
                            &mut self.frame_spans,
                            (chunk.start + 4, chunk.end),
                            self.limits.max_bytes,
                        )?;
                    }
                }
                b"fcTL" => {
                    if !saw_fdat {
                        return Err(CodecError::InvalidAnimation);
                    }
                    self.peeked = Some(chunk);
                    break;
                }
                b"IEND" => {
                    if !saw_fdat {
                        return Err(CodecError::InvalidAnimation);
                    }
                    break;
                }
                _ => self.handle_post_idat_chunk(chunk)?,
            }
        }

        if !saw_fdat {
            return Err(CodecError::InvalidAnimation);
        }

        let lut = match alpha {
            AlphaMode::Straight => self.palette_straight.as_ref(),
            AlphaMode::Premultiplied => self.palette_premul.as_ref(),
        };
        let pixels = decode_frame_rgba8(
            self.bytes,
            &self.frame_spans,
            &self.info,
            lut,
            control.width,
            control.height,
            self.limits,
            alpha,
            &mut self.scratch,
            &mut self.concat_buf,
        )?;
        self.decoded_frames += 1;
        Ok(Some(ApngFrame { control, pixels }))
    }

    fn take_chunk(&mut self) -> Result<Option<ChunkSpan>, CodecError> {
        if let Some(c) = self.peeked.take() {
            return Ok(Some(c));
        }
        self.iter.next_chunk()
    }

    fn handle_post_idat_chunk(&mut self, chunk: ChunkSpan) -> Result<(), CodecError> {
        match &chunk.kind {
            b"IHDR" | b"PLTE" | b"IDAT" | b"tRNS" | b"iCCP" | b"sRGB" | b"cICP" | b"gAMA"
            | b"cHRM" | b"pHYs" => Err(CodecError::InvalidChunk),
            b"acTL" => Err(CodecError::InvalidAnimation),
            b"eXIf" => {
                if self.info.exif.is_some() {
                    return Err(CodecError::InvalidChunk);
                }
                self.info.exif = Some(parse_exif(chunk.data(self.bytes), self.limits.max_bytes)?);
                Ok(())
            }
            _ if is_critical(chunk.kind) => Err(CodecError::UnsupportedCriticalChunk(chunk.kind)),
            _ => Ok(()),
        }
    }

    fn verify_trailing_chunks(&mut self) -> Result<(), CodecError> {
        while let Some(chunk) = self.take_chunk()? {
            match &chunk.kind {
                b"IEND" => return Ok(()),
                b"fcTL" | b"fdAT" => return Err(CodecError::InvalidAnimation),
                _ => self.handle_post_idat_chunk(chunk)?,
            }
        }
        if self.iter.is_done() {
            Ok(())
        } else {
            Err(CodecError::UnexpectedEof)
        }
    }
}