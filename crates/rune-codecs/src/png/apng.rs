//! Streaming APNG (`acTL` / `fcTL` / `fdAT`) decoder.

use alloc::vec::Vec;

use rune_deflate::InflateScratch;

use crate::{AlphaMode, CodecError, DecodeLimits};

use super::chunks::{ChunkIter, ChunkRun, ChunkSpan, ParseMode, is_critical, parse_exif, parse_fctl, parse_png};
use super::decode::{FrameDecode, decode_frame_rgba8_into};
use super::pixel::PaletteLut;
use super::stream::RowPumpScratch;
use super::{AnimationControl, ApngFrame, FrameControl, PngInfo};

/// Lazy frame-by-frame APNG decoder borrowing the encoded PNG bytes.
///
/// Validates `acTL`, `fcTL`, and `fdAT` sequence numbers strictly (`0, 1, 2, ...`), verifies
/// chunk CRCs as frames are visited, and decodes each frame's sub-rectangle directly to RGBA8
/// (straight or premultiplied) without copying single-chunk `IDAT`/`fdAT` payloads.
#[derive(Debug)]
pub struct ApngDecoder<'a> {
    inner: OwnedApngDecoder<&'a [u8]>,
}

impl<'a> ApngDecoder<'a> {
    /// Opens an APNG stream and parses its header, metadata, `acTL`, and `IDAT` spans.
    ///
    /// Returns [`CodecError::MissingData`] if the PNG has no `acTL` chunk.
    pub fn new(bytes: &'a [u8], limits: DecodeLimits) -> Result<Self, CodecError> {
        Ok(Self { inner: OwnedApngDecoder::new(bytes, limits)? })
    }

    /// Returns parsed PNG metadata (updated if a post-`IDAT` `eXIf` chunk is encountered).
    #[inline]
    pub fn info(&self) -> &PngInfo {
        self.inner.info()
    }

    /// Returns the APNG `acTL` frame count and loop count.
    #[inline]
    pub const fn animation_control(&self) -> AnimationControl {
        self.inner.animation_control()
    }

    /// Returns `true` when the `IDAT` default image is a static fallback thumbnail rather than
    /// animation frame 0 (i.e. no `fcTL` preceded `IDAT`).
    #[inline]
    pub const fn has_default_image_only(&self) -> bool {
        self.inner.has_default_image_only()
    }

    /// Returns the number of animation frames decoded so far.
    #[inline]
    pub const fn decoded_frames(&self) -> u32 {
        self.inner.decoded_frames()
    }

    /// Decodes the PNG's default `IDAT` image into packed RGBA8.
    pub fn read_default_image(&mut self, alpha: AlphaMode) -> Result<Vec<u8>, CodecError> {
        self.inner.read_default_image(alpha)
    }

    /// Decodes and returns the next animation frame, or `Ok(None)` once all `num_frames` frames
    /// and the trailing `IEND` chunk have been validated.
    pub fn next_frame(&mut self, alpha: AlphaMode) -> Result<Option<ApngFrame>, CodecError> {
        self.inner.next_frame(alpha)
    }

    /// Decodes the next animation frame's RGBA8 pixels into `out` (reusing its capacity),
    /// returning its [`FrameControl`] or `Ok(None)` once all `num_frames` frames and the trailing
    /// `IEND` chunk have been validated.
    ///
    /// Enforces [`DecodeLimits::max_bytes`] even when `out` already has sufficient capacity, and
    /// clears `out` if decoding fails.
    pub fn next_frame_into(
        &mut self,
        alpha: AlphaMode,
        out: &mut Vec<u8>,
    ) -> Result<Option<FrameControl>, CodecError> {
        self.inner.next_frame_into(alpha, out)
    }
}

/// Lifetime-free streaming APNG decoder owning or sharing its encoded PNG backing buffer `B`
/// (such as `Arc<[u8]>` or `Vec<u8>`).
#[derive(Debug)]
pub struct OwnedApngDecoder<B> {
    bytes: B,
    core: ApngCore,
}

impl<B> OwnedApngDecoder<B> {
    /// Returns parsed PNG metadata (updated if a post-`IDAT` `eXIf` chunk is encountered).
    #[inline]
    pub fn info(&self) -> &PngInfo {
        &self.core.info
    }

    /// Returns the APNG `acTL` frame count and loop count.
    #[inline]
    pub const fn animation_control(&self) -> AnimationControl {
        self.core.actl
    }

    /// Returns `true` when the `IDAT` default image is a static fallback thumbnail rather than
    /// animation frame 0 (i.e. no `fcTL` preceded `IDAT`).
    #[inline]
    pub const fn has_default_image_only(&self) -> bool {
        !self.core.default_is_frame_zero
    }

    /// Returns the number of animation frames decoded so far.
    #[inline]
    pub const fn decoded_frames(&self) -> u32 {
        self.core.decoded_frames
    }
}

impl<B: AsRef<[u8]>> OwnedApngDecoder<B> {
    /// Opens an APNG stream backed by `bytes` and parses its header, metadata, `acTL`, and `IDAT`
    /// spans.
    ///
    /// Returns [`CodecError::MissingData`] if the PNG has no `acTL` chunk.
    pub fn new(bytes: B, limits: DecodeLimits) -> Result<Self, CodecError> {
        let core = ApngCore::new(bytes.as_ref(), limits)?;
        Ok(Self { bytes, core })
    }

    /// Decodes the PNG's default `IDAT` image into packed RGBA8.
    pub fn read_default_image(&mut self, alpha: AlphaMode) -> Result<Vec<u8>, CodecError> {
        self.core.read_default_image(self.bytes.as_ref(), alpha)
    }

    /// Decodes and returns the next animation frame, or `Ok(None)` once all `num_frames` frames
    /// and the trailing `IEND` chunk have been validated.
    pub fn next_frame(&mut self, alpha: AlphaMode) -> Result<Option<ApngFrame>, CodecError> {
        self.core.next_frame(self.bytes.as_ref(), alpha)
    }

    /// Decodes the next animation frame's RGBA8 pixels into `out` (reusing its capacity),
    /// returning its [`FrameControl`] or `Ok(None)` once all `num_frames` frames and the trailing
    /// `IEND` chunk have been validated.
    ///
    /// Enforces [`DecodeLimits::max_bytes`] even when `out` already has sufficient capacity, and
    /// clears `out` if decoding fails.
    pub fn next_frame_into(
        &mut self,
        alpha: AlphaMode,
        out: &mut Vec<u8>,
    ) -> Result<Option<FrameControl>, CodecError> {
        self.core.next_frame_into(self.bytes.as_ref(), alpha, out)
    }
}

#[derive(Debug)]
struct ApngCore {
    info: PngInfo,
    actl: AnimationControl,
    limits: DecodeLimits,
    idat_run: ChunkRun,
    iter_pos: usize,
    iter_done: bool,
    peeked: Option<ChunkSpan>,
    palette_straight: Option<PaletteLut>,
    palette_premul: Option<PaletteLut>,
    scratch: InflateScratch,
    pump_scratch: RowPumpScratch,
    decoded_frames: u32,
    expected_seq: u32,
    default_is_frame_zero: bool,
    finished: bool,
    failed: Option<CodecError>,
}

impl ApngCore {
    fn new(bytes: &[u8], limits: DecodeLimits) -> Result<Self, CodecError> {
        let mut scratch = InflateScratch::new();
        let parsed = parse_png(bytes, limits, &mut scratch, ParseMode::Apng)?;
        let Some(actl) = parsed.info.actl else {
            return Err(CodecError::MissingData);
        };
        let palette_straight = PaletteLut::from_info(&parsed.info, AlphaMode::Straight)?;
        let palette_premul = PaletteLut::from_info(&parsed.info, AlphaMode::Premultiplied)?;
        let default_is_frame_zero = parsed.info.default_frame_control.is_some();
        let expected_seq = if default_is_frame_zero { 1 } else { 0 };
        let (iter_pos, iter_done) = parsed.iter.state();
        Ok(Self {
            info: parsed.info,
            actl,
            limits,
            idat_run: parsed.idat_run,
            iter_pos,
            iter_done,
            peeked: parsed.peeked,
            palette_straight,
            palette_premul,
            scratch,
            pump_scratch: RowPumpScratch::default(),
            decoded_frames: 0,
            expected_seq,
            default_is_frame_zero,
            finished: false,
            failed: None,
        })
    }

    fn decode_frame_into(
        &mut self,
        bytes: &[u8],
        run: ChunkRun,
        dims: (u32, u32),
        alpha: AlphaMode,
        out: &mut Vec<u8>,
    ) -> Result<(), CodecError> {
        let palette = match alpha {
            AlphaMode::Straight => self.palette_straight.as_ref(),
            AlphaMode::Premultiplied => self.palette_premul.as_ref(),
        };
        let frame = FrameDecode {
            bytes,
            run,
            info: &self.info,
            palette,
            width: dims.0,
            height: dims.1,
            limits: self.limits,
            alpha,
        };
        decode_frame_rgba8_into(frame, &mut self.scratch, &mut self.pump_scratch, out)
    }

    fn read_default_image(&mut self, bytes: &[u8], alpha: AlphaMode) -> Result<Vec<u8>, CodecError> {
        let mut pixels = Vec::new();
        let (run, dims) = (self.idat_run, (self.info.width, self.info.height));
        self.decode_frame_into(bytes, run, dims, alpha, &mut pixels)?;
        Ok(pixels)
    }

    fn next_frame(&mut self, bytes: &[u8], alpha: AlphaMode) -> Result<Option<ApngFrame>, CodecError> {
        let mut pixels = Vec::new();
        let Some(control) = self.next_frame_into(bytes, alpha, &mut pixels)? else {
            return Ok(None);
        };
        Ok(Some(ApngFrame { control, pixels }))
    }

    fn next_frame_into(
        &mut self,
        bytes: &[u8],
        alpha: AlphaMode,
        out: &mut Vec<u8>,
    ) -> Result<Option<FrameControl>, CodecError> {
        if let Some(err) = self.failed {
            out.clear();
            return Err(err);
        }
        let res = self.next_frame_into_inner(bytes, alpha, out);
        if let Err(err) = &res {
            out.clear();
            self.failed = Some(*err);
        }
        res
    }

    fn next_frame_into_inner(
        &mut self,
        bytes: &[u8],
        alpha: AlphaMode,
        out: &mut Vec<u8>,
    ) -> Result<Option<FrameControl>, CodecError> {
        if self.finished {
            return Ok(None);
        }
        if self.decoded_frames == self.actl.num_frames {
            self.verify_trailing_chunks(bytes)?;
            self.finished = true;
            return Ok(None);
        }

        if self.decoded_frames == 0 && self.default_is_frame_zero {
            let control = self.info.default_frame_control.ok_or(CodecError::InvalidAnimation)?;
            let run = self.idat_run;
            self.decode_frame_into(bytes, run, (control.width, control.height), alpha, out)?;
            self.decoded_frames = 1;
            return Ok(Some(control));
        }

        // Locate the next `fcTL` chunk.
        let control = loop {
            let Some(chunk) = self.take_chunk(bytes)? else {
                return Err(CodecError::InvalidAnimation);
            };
            match &chunk.kind {
                b"fcTL" => {
                    let fc = parse_fctl(chunk.data(bytes), self.info.width, self.info.height)?;
                    if fc.sequence_number != self.expected_seq {
                        return Err(CodecError::InvalidAnimation);
                    }
                    self.expected_seq =
                        self.expected_seq.checked_add(1).ok_or(CodecError::InvalidAnimation)?;
                    break fc;
                }
                b"fdAT" | b"IEND" => return Err(CodecError::InvalidAnimation),
                _ => self.handle_post_idat_chunk(bytes, chunk)?,
            }
        };

        // Collect all `fdAT` chunks until the next `fcTL` or `IEND`, validating any intervening
        // ancillary chunks and rejecting unknown critical chunks or misplaced pre-IDAT chunks.
        let mut frame_run = ChunkRun::empty(*b"fdAT", 4);
        let mut saw_fdat = false;
        while let Some(chunk) = self.take_chunk(bytes)? {
            match &chunk.kind {
                b"fdAT" => {
                    let data = chunk.data(bytes);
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
                    frame_run.record(chunk, chunk.start + 4, chunk.end);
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
                _ => self.handle_post_idat_chunk(bytes, chunk)?,
            }
        }

        if !saw_fdat {
            return Err(CodecError::InvalidAnimation);
        }

        self.decode_frame_into(bytes, frame_run, (control.width, control.height), alpha, out)?;
        self.decoded_frames += 1;
        Ok(Some(control))
    }

    fn take_chunk(&mut self, bytes: &[u8]) -> Result<Option<ChunkSpan>, CodecError> {
        if let Some(c) = self.peeked.take() {
            return Ok(Some(c));
        }
        let mut iter = ChunkIter::from_state(bytes, self.iter_pos, self.iter_done);
        let res = iter.next_chunk();
        let (pos, done) = iter.state();
        self.iter_pos = pos;
        self.iter_done = done;
        res
    }

    fn handle_post_idat_chunk(&mut self, bytes: &[u8], chunk: ChunkSpan) -> Result<(), CodecError> {
        match &chunk.kind {
            b"IHDR" | b"PLTE" | b"IDAT" | b"tRNS" | b"iCCP" | b"sRGB" | b"cICP" | b"gAMA"
            | b"cHRM" | b"pHYs" => Err(CodecError::InvalidChunk),
            b"acTL" => Err(CodecError::InvalidAnimation),
            b"eXIf" => {
                if self.info.exif.is_some() {
                    return Err(CodecError::InvalidChunk);
                }
                self.info.exif = Some(parse_exif(chunk.data(bytes), self.limits.max_bytes)?);
                Ok(())
            }
            _ if is_critical(chunk.kind) => Err(CodecError::UnsupportedCriticalChunk(chunk.kind)),
            _ => Ok(()),
        }
    }

    fn verify_trailing_chunks(&mut self, bytes: &[u8]) -> Result<(), CodecError> {
        while let Some(chunk) = self.take_chunk(bytes)? {
            match &chunk.kind {
                b"IEND" => return Ok(()),
                b"fcTL" | b"fdAT" => return Err(CodecError::InvalidAnimation),
                _ => self.handle_post_idat_chunk(bytes, chunk)?,
            }
        }
        if self.iter_done {
            Ok(())
        } else {
            Err(CodecError::UnexpectedEof)
        }
    }
}
