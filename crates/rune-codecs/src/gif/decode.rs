//! GIF87a/89a header, extension, and streaming frame decoder.

use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::error::try_alloc_vec;
use crate::{CodecError, DecodeLimits};

use super::lzw::{FramePixelSink, LzwState};
use super::{DisposalMethod, GifFrame, GifFrameInfo, GifInfo, GifVersion, Repeat};

const EXTENSION_INTRODUCER: u8 = 0x21;
const IMAGE_SEPARATOR: u8 = 0x2C;
const TRAILER: u8 = 0x3B;

const EXT_PLAIN_TEXT: u8 = 0x01;
const EXT_GRAPHIC_CONTROL: u8 = 0xF9;
const EXT_APPLICATION: u8 = 0xFF;

#[derive(Clone, Copy, Debug)]
struct GraphicControl {
    delay: u16,
    dispose: DisposalMethod,
    transparent: Option<u8>,
}

/// Parses a GIF header and leading extensions (`NETSCAPE2.0`/`ANIMEXTS1.0` repeat count and
/// `ICCRGBG1012` ICC profile) without decoding any frame pixels.
pub fn read_info(bytes: &[u8], limits: DecodeLimits) -> Result<GifInfo, CodecError> {
    Ok(GifCore::new(bytes, limits)?.info)
}

/// Decodes the first frame of a GIF into RGBA8 (de-interlaced), returning `(info, frame)`.
pub fn decode_first_frame_rgba8(
    bytes: &[u8],
    limits: DecodeLimits,
) -> Result<(GifInfo, GifFrame), CodecError> {
    let mut core = GifCore::new(bytes, limits)?;
    let frame = core.next_frame(bytes)?.ok_or(CodecError::MissingData)?;
    Ok((core.info, frame))
}

/// Streaming frame-by-frame GIF87a/89a decoder borrowing the encoded GIF bytes.
#[derive(Debug)]
pub struct GifDecoder<'a> {
    inner: OwnedGifDecoder<&'a [u8]>,
}

impl<'a> GifDecoder<'a> {
    /// Opens a GIF stream, parses the logical screen descriptor and optional global color table,
    /// enforces `limits.check_dimensions`, and reads any leading extensions up to the first frame.
    pub fn new(bytes: &'a [u8], limits: DecodeLimits) -> Result<Self, CodecError> {
        Ok(Self { inner: OwnedGifDecoder::new(bytes, limits)? })
    }

    /// Returns parsed logical screen metadata (including `repeat` and `icc_profile`).
    #[inline]
    pub fn info(&self) -> &GifInfo {
        self.inner.info()
    }

    /// Returns the logical screen width in pixels.
    #[inline]
    pub const fn width(&self) -> u16 {
        self.inner.width()
    }

    /// Returns the logical screen height in pixels.
    #[inline]
    pub const fn height(&self) -> u16 {
        self.inner.height()
    }

    /// Returns the parsed animation repeat policy.
    #[inline]
    pub const fn repeat(&self) -> Repeat {
        self.inner.repeat()
    }

    /// Returns the embedded ICC profile bytes (`ICCRGBG1012`), if present.
    #[inline]
    pub fn icc_profile(&self) -> Option<&[u8]> {
        self.inner.icc_profile()
    }

    /// Decodes and returns the next frame as a freshly allocated [`GifFrame`], or `Ok(None)` when
    /// the GIF trailer (`0x3B`) is reached.
    pub fn next_frame(&mut self) -> Result<Option<GifFrame>, CodecError> {
        self.inner.next_frame()
    }

    /// Decodes the next frame's RGBA8 pixels into `out` (reusing its capacity), returning its
    /// [`GifFrameInfo`] or `Ok(None)` at the end of the GIF stream.
    pub fn next_frame_into(&mut self, out: &mut Vec<u8>) -> Result<Option<GifFrameInfo>, CodecError> {
        self.inner.next_frame_into(out)
    }
}

/// Lifetime-free streaming GIF87a/89a decoder owning or sharing its encoded backing buffer `B`
/// (such as `Arc<[u8]>` or `Vec<u8>`).
#[derive(Debug)]
pub struct OwnedGifDecoder<B> {
    bytes: B,
    core: GifCore,
}

impl<B> OwnedGifDecoder<B> {
    /// Returns parsed logical screen metadata (including `repeat` and `icc_profile`).
    #[inline]
    pub fn info(&self) -> &GifInfo {
        &self.core.info
    }

    /// Returns the logical screen width in pixels.
    #[inline]
    pub const fn width(&self) -> u16 {
        self.core.info.width
    }

    /// Returns the logical screen height in pixels.
    #[inline]
    pub const fn height(&self) -> u16 {
        self.core.info.height
    }

    /// Returns the parsed animation repeat policy.
    #[inline]
    pub const fn repeat(&self) -> Repeat {
        self.core.info.repeat
    }

    /// Returns the embedded ICC profile bytes (`ICCRGBG1012`), if present.
    #[inline]
    pub fn icc_profile(&self) -> Option<&[u8]> {
        self.core.info.icc_profile.as_deref()
    }
}

impl<B: AsRef<[u8]>> OwnedGifDecoder<B> {
    /// Opens a GIF stream backed by `bytes`, parses the logical screen descriptor and optional
    /// global color table, enforces `limits.check_dimensions`, and reads any leading extensions.
    pub fn new(bytes: B, limits: DecodeLimits) -> Result<Self, CodecError> {
        let core = GifCore::new(bytes.as_ref(), limits)?;
        Ok(Self { bytes, core })
    }

    /// Decodes and returns the next frame as a freshly allocated [`GifFrame`], or `Ok(None)` when
    /// the GIF trailer (`0x3B`) is reached.
    pub fn next_frame(&mut self) -> Result<Option<GifFrame>, CodecError> {
        self.core.next_frame(self.bytes.as_ref())
    }

    /// Decodes the next frame's RGBA8 pixels into `out` (reusing its capacity), returning its
    /// [`GifFrameInfo`] or `Ok(None)` at the end of the GIF stream.
    pub fn next_frame_into(&mut self, out: &mut Vec<u8>) -> Result<Option<GifFrameInfo>, CodecError> {
        self.core.next_frame_into(self.bytes.as_ref(), out)
    }
}

#[derive(Debug)]
struct GifCore {
    pos: usize,
    limits: DecodeLimits,
    info: GifInfo,
    pending_gce: Option<GraphicControl>,
    lzw: Option<Box<LzwState>>,
    finished: bool,
    failed: Option<CodecError>,
}

impl GifCore {
    fn new(bytes: &[u8], limits: DecodeLimits) -> Result<Self, CodecError> {
        if bytes.len() < 13 {
            return Err(CodecError::UnexpectedEof);
        }
        let version = match &bytes[0..6] {
            b"GIF87a" => GifVersion::Gif87a,
            b"GIF89a" => GifVersion::Gif89a,
            _ => return Err(CodecError::InvalidSignature),
        };
        let width = u16::from_le_bytes([bytes[6], bytes[7]]);
        let height = u16::from_le_bytes([bytes[8], bytes[9]]);
        let packed = bytes[10];
        let background_color_index = bytes[11];
        let pixel_aspect_ratio = bytes[12];

        limits.check_dimensions(u32::from(width), u32::from(height))?;

        let mut pos = 13usize;
        let global_color_table = if packed & 0x80 != 0 {
            let (table, next_pos) = read_color_table(bytes, pos, packed & 0x07, limits.max_bytes)?;
            pos = next_pos;
            Some(table)
        } else {
            None
        };

        let mut core = Self {
            pos,
            limits,
            info: GifInfo {
                version,
                width,
                height,
                global_color_table,
                background_color_index,
                pixel_aspect_ratio,
                repeat: Repeat::Finite(0),
                icc_profile: None,
            },
            pending_gce: None,
            lzw: None,
            finished: false,
            failed: None,
        };
        core.advance_to_block(bytes)?;
        Ok(core)
    }

    fn next_frame(&mut self, bytes: &[u8]) -> Result<Option<GifFrame>, CodecError> {
        let mut pixels = Vec::new();
        let Some(info) = self.next_frame_into(bytes, &mut pixels)? else {
            return Ok(None);
        };
        Ok(Some(GifFrame { info, pixels }))
    }

    fn next_frame_into(
        &mut self,
        bytes: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<Option<GifFrameInfo>, CodecError> {
        if let Some(err) = self.failed {
            return Err(err);
        }
        let res = self.next_frame_into_inner(bytes, out);
        if let Err(err) = &res {
            self.failed = Some(*err);
        }
        res
    }

    fn next_frame_into_inner(
        &mut self,
        bytes: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<Option<GifFrameInfo>, CodecError> {
        if self.finished {
            return Ok(None);
        }
        self.advance_to_block(bytes)?;
        if self.finished {
            return Ok(None);
        }
        let intro = *bytes.get(self.pos).ok_or(CodecError::UnexpectedEof)?;
        if intro != IMAGE_SEPARATOR {
            return Err(CodecError::InvalidChunk);
        }
        self.pos += 1;

        let desc_end = self.pos.checked_add(9).ok_or(CodecError::UnexpectedEof)?;
        if desc_end > bytes.len() {
            return Err(CodecError::UnexpectedEof);
        }
        let left = u16::from_le_bytes([bytes[self.pos], bytes[self.pos + 1]]);
        let top = u16::from_le_bytes([bytes[self.pos + 2], bytes[self.pos + 3]]);
        let width = u16::from_le_bytes([bytes[self.pos + 4], bytes[self.pos + 5]]);
        let height = u16::from_le_bytes([bytes[self.pos + 6], bytes[self.pos + 7]]);
        let packed = bytes[self.pos + 8];
        self.pos = desc_end;

        if width == 0
            || height == 0
            || u32::from(left) + u32::from(width) > u32::from(self.info.width)
            || u32::from(top) + u32::from(height) > u32::from(self.info.height)
        {
            return Err(CodecError::InvalidDimensions);
        }
        let rgba_len = self.limits.check_image_bytes(u32::from(width), u32::from(height), 4)?;
        let has_local = packed & 0x80 != 0;
        let interlaced = packed & 0x40 != 0;

        let mut local_table = None;
        if has_local {
            let (table, next_pos) =
                read_color_table(bytes, self.pos, packed & 0x07, self.limits.max_bytes)?;
            self.pos = next_pos;
            local_table = Some(table);
        }
        let active_palette = local_table
            .as_deref()
            .or(self.info.global_color_table.as_deref())
            .ok_or(CodecError::InvalidPalette)?;

        let gce = self.pending_gce.take();
        let transparent = gce.and_then(|g| g.transparent);
        let mut lut = [[0u8, 0, 0, 255]; 256];
        for (i, &[r, g, b]) in active_palette.iter().enumerate() {
            lut[i] = [r, g, b, 255];
        }
        if let Some(t) = transparent {
            lut[usize::from(t)] = [0, 0, 0, 0];
        }

        let min_code_size = *bytes.get(self.pos).ok_or(CodecError::UnexpectedEof)?;
        self.pos += 1;

        if self.lzw.is_none() {
            let lzw_bytes = core::mem::size_of::<LzwState>();
            if lzw_bytes > self.limits.max_bytes {
                return Err(CodecError::MemoryLimitExceeded {
                    needed: Some(lzw_bytes),
                    max: self.limits.max_bytes,
                });
            }
            self.lzw = Some(Box::new(LzwState::new()));
        }

        out.clear();
        if out.capacity() < rgba_len {
            out.try_reserve_exact(rgba_len).map_err(|_| CodecError::OutOfMemory)?;
        }

        let Some(lzw) = self.lzw.as_mut() else {
            return Err(CodecError::OutOfMemory);
        };
        let mut sink = if interlaced {
            out.resize(rgba_len, 0);
            FramePixelSink::new_interlaced(
                out.as_mut_slice(),
                &lut,
                usize::from(width),
                usize::from(height),
            )
        } else {
            FramePixelSink::new_linear(out, rgba_len, &lut)
        };
        self.pos = lzw.decode_into(bytes, self.pos, min_code_size, &mut sink)?;
        debug_assert_eq!(out.len(), rgba_len);

        Ok(Some(GifFrameInfo {
            left,
            top,
            width,
            height,
            interlaced,
            delay: gce.map_or(0, |g| g.delay),
            dispose: gce.map_or(DisposalMethod::None, |g| g.dispose),
            transparent,
            has_local_color_table: has_local,
        }))
    }

    fn advance_to_block(&mut self, bytes: &[u8]) -> Result<(), CodecError> {
        loop {
            let b = *bytes.get(self.pos).ok_or(CodecError::UnexpectedEof)?;
            match b {
                IMAGE_SEPARATOR => return Ok(()),
                TRAILER => {
                    self.pos += 1;
                    self.finished = true;
                    return Ok(());
                }
                EXTENSION_INTRODUCER => {
                    self.pos += 1;
                    self.parse_extension(bytes)?;
                }
                _ => return Err(CodecError::InvalidChunk),
            }
        }
    }

    fn parse_extension(&mut self, bytes: &[u8]) -> Result<(), CodecError> {
        let label = *bytes.get(self.pos).ok_or(CodecError::UnexpectedEof)?;
        self.pos += 1;
        match label {
            EXT_GRAPHIC_CONTROL => {
                let end = self.pos.checked_add(6).ok_or(CodecError::UnexpectedEof)?;
                if end > bytes.len() {
                    return Err(CodecError::UnexpectedEof);
                }
                if bytes[self.pos] != 4 || bytes[self.pos + 5] != 0 {
                    return Err(CodecError::InvalidChunk);
                }
                let packed = bytes[self.pos + 1];
                let delay = u16::from_le_bytes([bytes[self.pos + 2], bytes[self.pos + 3]]);
                let transparent = if packed & 1 != 0 { Some(bytes[self.pos + 4]) } else { None };
                let dispose = match (packed >> 2) & 0x07 {
                    0 => DisposalMethod::None,
                    1 => DisposalMethod::Keep,
                    2 => DisposalMethod::Background,
                    3 => DisposalMethod::Previous,
                    _ => DisposalMethod::None,
                };
                self.pending_gce = Some(GraphicControl { delay, dispose, transparent });
                self.pos = end;
                Ok(())
            }
            EXT_APPLICATION => self.parse_application_extension(bytes),
            EXT_PLAIN_TEXT => {
                // Per GIF89a, a GCE applies only to the next graphic rendering block.
                self.pending_gce = None;
                self.skip_sub_blocks(bytes)
            }
            _ => self.skip_sub_blocks(bytes),
        }
    }

    fn parse_application_extension(&mut self, bytes: &[u8]) -> Result<(), CodecError> {
        let block_size = usize::from(*bytes.get(self.pos).ok_or(CodecError::UnexpectedEof)?);
        self.pos += 1;
        let id_end = self.pos.checked_add(block_size).ok_or(CodecError::UnexpectedEof)?;
        if id_end > bytes.len() {
            return Err(CodecError::UnexpectedEof);
        }
        let app_id = &bytes[self.pos..id_end];
        self.pos = id_end;

        if app_id == b"NETSCAPE2.0" || app_id == b"ANIMEXTS1.0" || app_id == b"ANIMEXTS2.0" {
            let sub_len = usize::from(*bytes.get(self.pos).ok_or(CodecError::UnexpectedEof)?);
            self.pos += 1;
            if sub_len == 0 {
                return Ok(());
            }
            let sub_end = self.pos.checked_add(sub_len).ok_or(CodecError::UnexpectedEof)?;
            if sub_end > bytes.len() {
                return Err(CodecError::UnexpectedEof);
            }
            let sub = &bytes[self.pos..sub_end];
            if sub.len() >= 3 && sub[0] == 0x01 {
                let count = u16::from_le_bytes([sub[1], sub[2]]);
                self.info.repeat = if count == 0 { Repeat::Infinite } else { Repeat::Finite(count) };
            }
            self.pos = sub_end;
            self.skip_sub_blocks(bytes)
        } else if app_id == b"ICCRGBG1012" {
            if self.info.icc_profile.is_some() {
                return self.skip_sub_blocks(bytes);
            }
            let max_bytes = self.limits.max_bytes;
            let mut profile = try_alloc_vec(0, max_bytes)?;
            loop {
                let sub_len = usize::from(*bytes.get(self.pos).ok_or(CodecError::UnexpectedEof)?);
                self.pos += 1;
                if sub_len == 0 {
                    break;
                }
                let sub_end = self.pos.checked_add(sub_len).ok_or(CodecError::UnexpectedEof)?;
                if sub_end > bytes.len() {
                    return Err(CodecError::UnexpectedEof);
                }
                let new_len = profile.len().checked_add(sub_len).ok_or(
                    CodecError::MemoryLimitExceeded { needed: None, max: max_bytes },
                )?;
                if new_len > max_bytes {
                    return Err(CodecError::MemoryLimitExceeded {
                        needed: Some(new_len),
                        max: max_bytes,
                    });
                }
                if profile.capacity() < new_len {
                    let grow = profile.capacity().max(sub_len).min(max_bytes - profile.len());
                    profile.try_reserve_exact(grow).map_err(|_| CodecError::OutOfMemory)?;
                }
                profile.extend_from_slice(&bytes[self.pos..sub_end]);
                self.pos = sub_end;
            }
            if !profile.is_empty() {
                self.info.icc_profile = Some(profile);
            }
            Ok(())
        } else {
            self.skip_sub_blocks(bytes)
        }
    }

    fn skip_sub_blocks(&mut self, bytes: &[u8]) -> Result<(), CodecError> {
        loop {
            let len = usize::from(*bytes.get(self.pos).ok_or(CodecError::UnexpectedEof)?);
            self.pos += 1;
            if len == 0 {
                return Ok(());
            }
            let end = self.pos.checked_add(len).ok_or(CodecError::UnexpectedEof)?;
            if end > bytes.len() {
                return Err(CodecError::UnexpectedEof);
            }
            self.pos = end;
        }
    }
}

fn read_color_table(
    bytes: &[u8],
    pos: usize,
    size_bits: u8,
    max_bytes: usize,
) -> Result<(Vec<[u8; 3]>, usize), CodecError> {
    let entries = 1usize << (usize::from(size_bits) + 1);
    let byte_len = entries * 3;
    if byte_len > max_bytes {
        return Err(CodecError::MemoryLimitExceeded { needed: Some(byte_len), max: max_bytes });
    }
    let end = pos.checked_add(byte_len).ok_or(CodecError::UnexpectedEof)?;
    if end > bytes.len() {
        return Err(CodecError::UnexpectedEof);
    }
    let mut table = Vec::new();
    table.try_reserve_exact(entries).map_err(|_| CodecError::OutOfMemory)?;
    for rgb in bytes[pos..end].chunks_exact(3) {
        table.push([rgb[0], rgb[1], rgb[2]]);
    }
    Ok((table, end))
}

#[cfg(test)]
#[path = "decode_fast_tests.rs"]
mod fast_tests;
