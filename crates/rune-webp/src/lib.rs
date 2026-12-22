//! Zero-dependency, `#![forbid(unsafe_code)]`, `#![no_std]` + `alloc` WebP decoder implementing
//! RFC 9649 (WebP container, lossless `VP8L`, `ALPH`, and `ANIM`/`ANMF` animation) and RFC 6386
//! (lossy `VP8` intra-frame keyframes).
//!
//! # Capabilities
//!
//! - **Container ([`WebpInfo`]):** RIFF/`WEBP` parser supporting simple lossy (`VP8 `), simple
//!   lossless (`VP8L`), and extended (`VP8X`) files, extracting `ICCP` and `EXIF` chunks and
//!   skipping unknown chunks with odd-length 1-byte pad handling.
//! - **Lossless (`VP8L`):** Full RFC 9649 decoder with LSB-first bit reader, simple 1/2-symbol and
//!   canonical prefix codes (strictly rejecting empty, incomplete, and oversubscribed trees),
//!   meta-prefix entropy images, `1..=11`-bit color caches, LZ77 backward references with the
//!   120-entry 2D distance map, and all 4 inverse transforms (`Predictor` modes `0..=13`,
//!   `CrossColor`, `SubtractGreen`, and `ColorIndexing` with 1/2/4-bit pixel bundling).
//! - **Lossy (`VP8 `):** Full RFC 6386 keyframe decoder with Boolean arithmetic coder,
//!   segmentation, loop filter level/sharpness/deltas (normal and simple filters), multi-partition
//!   token decoding, exact integer WHT (Y2) and 4×4 IDCT + dequantization, all 16×16 Y / 8×8 UV
//!   and 10 4×4 intra prediction modes, and limited-range BT.601 YUV420-to-RGBA8/RGB8 conversion.
//! - **Alpha & Animation:** `ALPH` chunks (raw and headerless VP8L, all 4 inverse filters) fused
//!   onto `VP8 ` keyframes, plus streaming [`AnimDecoder`] for `ANIM`/`ANMF` frames with
//!   widened-`u32` bounds validation, raw sub-frame iteration, and canvas compositing.
//! - **Memory safety:** Every decode entrypoint validates [`DecodeLimits`] before allocating
//!   output, plane, or prefix-table buffers, using fallible `try_reserve_exact` reservations.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

mod alpha;
pub mod anim;
mod error;
mod riff;
mod vp8;
mod vp8l;

use alloc::vec::Vec;

pub use anim::{AnimDecoder, BlendOp, CompositedFrame, DecodedFrame, DisposeOp, FrameInfo};
pub use error::{
    DEFAULT_MAX_BYTES, DEFAULT_MAX_CHUNKS, DEFAULT_MAX_DIMENSION, DEFAULT_MAX_PIXELS, DecodeLimits,
    WebpError,
};
pub use riff::{LoopCount, WebpInfo, WebpKind};

use crate::error::try_alloc_vec;
use crate::riff::{Bitstream, ParsedPayload, parse_container};

/// Alpha channel representation requested from RGBA8 decode entrypoints.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AlphaMode {
    /// Unassociated (straight) alpha: RGB channels are independent of alpha.
    #[default]
    Straight,
    /// Associated (premultiplied) alpha: each RGB channel is rounded via
    /// `(c * a + 128 + ((c * a + 128) >> 8)) >> 8`.
    Premultiplied,
}

/// Premultiplies one 8-bit color channel `c` by 8-bit alpha `a`, matching `round(c * a / 255.0)`
/// exactly for all `256 * 256` input pairs.
#[inline]
pub const fn premultiply_channel(c: u8, a: u8) -> u8 {
    let t = (c as u32) * (a as u32) + 128;
    ((t + (t >> 8)) >> 8) as u8
}

/// Bitmask selecting the two alpha lanes (bytes 3 and 7) of a little-endian `u64` pixel pair.
pub(crate) const ALPHA_MASK_U64: u64 = 0xff00_0000_ff00_0000;

/// Loads two packed `RGBA8` pixel pairs as little-endian `u64` words from a 4-pixel block.
#[inline]
pub(crate) const fn load_u64_pair_le(chunk: &[u8; 16]) -> (u64, u64) {
    let w0 = u64::from_le_bytes([
        chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
    ]);
    let w1 = u64::from_le_bytes([
        chunk[8], chunk[9], chunk[10], chunk[11], chunk[12], chunk[13], chunk[14], chunk[15],
    ]);
    (w0, w1)
}

#[inline]
fn premultiply_pixel_in_place(px: &mut [u8; 4]) {
    let a = px[3];
    if a == 0 {
        *px = [0, 0, 0, 0];
    } else if a != 255 {
        px[0] = premultiply_channel(px[0], a);
        px[1] = premultiply_channel(px[1], a);
        px[2] = premultiply_channel(px[2], a);
    }
}

#[inline]
fn premultiply_pixel_into(src: &[u8; 4], dst: &mut [u8; 4]) {
    let a = src[3];
    if a == 255 {
        *dst = *src;
    } else if a == 0 {
        *dst = [0, 0, 0, 0];
    } else {
        dst[0] = premultiply_channel(src[0], a);
        dst[1] = premultiply_channel(src[1], a);
        dst[2] = premultiply_channel(src[2], a);
        dst[3] = a;
    }
}

/// Premultiplies a packed `RGBA8` buffer in place using [`premultiply_channel`].
///
/// Any trailing bytes past a multiple of 4 are ignored.
#[inline]
pub fn premultiply_rgba8(rgba: &mut [u8]) {
    let (blocks, tail) = rgba.as_chunks_mut::<16>();
    for chunk in blocks {
        let (w0, w1) = load_u64_pair_le(chunk);
        if (w0 & w1 & ALPHA_MASK_U64) == ALPHA_MASK_U64 {
            continue;
        }
        if ((w0 | w1) & ALPHA_MASK_U64) == 0 {
            *chunk = [0u8; 16];
            continue;
        }
        for px in chunk.as_chunks_mut::<4>().0 {
            premultiply_pixel_in_place(px);
        }
    }
    for px in tail.as_chunks_mut::<4>().0 {
        premultiply_pixel_in_place(px);
    }
}

/// Premultiplies packed `RGBA8` pixels from `src` into `dst` using [`premultiply_channel`].
///
/// Processes `min(src.len(), dst.len())` bytes; any trailing bytes past a multiple of 4 are
/// ignored.
#[inline]
pub(crate) fn premultiply_rgba8_into(src: &[u8], dst: &mut [u8]) {
    let len = src.len().min(dst.len());
    let (s_blocks, s_tail) = src[..len].as_chunks::<16>();
    let (d_blocks, d_tail) = dst[..len].as_chunks_mut::<16>();
    for (dc, sc) in d_blocks.iter_mut().zip(s_blocks) {
        let (w0, w1) = load_u64_pair_le(sc);
        if (w0 & w1 & ALPHA_MASK_U64) == ALPHA_MASK_U64 {
            dc.copy_from_slice(sc);
        } else if ((w0 | w1) & ALPHA_MASK_U64) == 0 {
            *dc = [0u8; 16];
        } else {
            for (dp, sp) in dc.as_chunks_mut::<4>().0.iter_mut().zip(sc.as_chunks::<4>().0) {
                premultiply_pixel_into(sp, dp);
            }
        }
    }
    for (dp, sp) in d_tail.as_chunks_mut::<4>().0.iter_mut().zip(s_tail.as_chunks::<4>().0) {
        premultiply_pixel_into(sp, dp);
    }
}

/// Decoded WebP metadata paired with tightly packed output pixels (top-to-bottom scanline order).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedWebp {
    /// Parsed container metadata, dimensions, and extracted `ICCP` / `EXIF` payloads.
    pub info: WebpInfo,
    /// Tightly packed pixels (`width * height * channels` bytes).
    pub pixels: Vec<u8>,
}

/// Parses WebP headers, animation metadata, `ICCP`, and `EXIF` without decoding any pixels.
pub fn decode_info(bytes: &[u8], limits: DecodeLimits) -> Result<WebpInfo, WebpError> {
    Ok(parse_container(bytes, limits, true)?.info)
}

/// Decodes a still WebP (or frame 0 of an animated WebP) into straight-alpha packed `RGBA8`.
pub fn decode_rgba8(bytes: &[u8], limits: DecodeLimits) -> Result<DecodedWebp, WebpError> {
    decode_with_alpha(bytes, limits, AlphaMode::Straight)
}

/// Decodes a still WebP (or frame 0 of an animated WebP) into premultiplied packed `RGBA8`.
pub fn decode_premul_rgba8(bytes: &[u8], limits: DecodeLimits) -> Result<DecodedWebp, WebpError> {
    decode_with_alpha(bytes, limits, AlphaMode::Premultiplied)
}

/// Decodes a still WebP (or frame 0 of an animated WebP) into packed `RGBA8` using `alpha_mode`.
pub fn decode_with_alpha(
    bytes: &[u8],
    limits: DecodeLimits,
    alpha_mode: AlphaMode,
) -> Result<DecodedWebp, WebpError> {
    let parsed = parse_container(bytes, limits, true)?;
    let _ = limits.check_image_bytes(parsed.info.width, parsed.info.height, 4)?;
    let pixels = decode_parsed_rgba8_alloc(&parsed.info, parsed.payload, limits, alpha_mode)?;
    Ok(DecodedWebp { info: parsed.info, pixels })
}

/// Decodes a still WebP (or frame 0 of an animated WebP) into caller-supplied straight-alpha
/// `RGBA8` storage without copying `ICCP` / `EXIF` metadata blobs.
pub fn decode_rgba8_into(
    bytes: &[u8],
    dst: &mut [u8],
    limits: DecodeLimits,
) -> Result<WebpInfo, WebpError> {
    let parsed = parse_container(bytes, limits, false)?;
    decode_parsed_rgba8(&parsed.info, parsed.payload, limits, AlphaMode::Straight, dst)?;
    Ok(parsed.info)
}

/// Decodes a still WebP (or frame 0 of an animated WebP) into caller-supplied premultiplied
/// `RGBA8` storage without copying `ICCP` / `EXIF` metadata blobs.
pub fn decode_premul_rgba8_into(
    bytes: &[u8],
    dst: &mut [u8],
    limits: DecodeLimits,
) -> Result<WebpInfo, WebpError> {
    let parsed = parse_container(bytes, limits, false)?;
    decode_parsed_rgba8(&parsed.info, parsed.payload, limits, AlphaMode::Premultiplied, dst)?;
    Ok(parsed.info)
}

/// Decodes a still WebP (or frame 0 of an animated WebP using its `ANIM` background) into packed
/// straight-alpha `RGBA8` pixels without cloning `ICCP` / `EXIF` metadata blobs.
#[doc(hidden)]
pub fn decode_rgba8_pixels(bytes: &[u8], limits: DecodeLimits) -> Result<Vec<u8>, WebpError> {
    let parsed = parse_container(bytes, limits, false)?;
    limits.check_image_bytes(parsed.info.width, parsed.info.height, 4)?;
    decode_parsed_rgba8_alloc(&parsed.info, parsed.payload, limits, AlphaMode::Straight)
}

/// Decodes frame 0 of an animated WebP (or a still WebP) directly into packed straight-alpha
/// `RGBA8` pixels composited onto `background`, without cloning `ICCP` / `EXIF` metadata blobs or
/// allocating separate [`AnimDecoder`] canvas and scratch buffers.
#[doc(hidden)]
pub fn decode_first_frame_rgba8(
    bytes: &[u8],
    background: [u8; 4],
    limits: DecodeLimits,
) -> Result<Vec<u8>, WebpError> {
    let parsed = parse_container(bytes, limits, false)?;
    limits.check_image_bytes(parsed.info.width, parsed.info.height, 4)?;
    match parsed.payload {
        ParsedPayload::Still(bs) => {
            decode_bitstream_rgba8_alloc(bs, parsed.info.width, parsed.info.height, limits)
        }
        ParsedPayload::Animated { body, after_vp8x_budget } => anim::decode_first_frame_alloc(
            anim::FirstFrameSpec {
                width: parsed.info.width,
                height: parsed.info.height,
                background,
                alpha_mode: AlphaMode::Straight,
            },
            body,
            limits,
            after_vp8x_budget,
        ),
    }
}

/// Decodes a still WebP (or frame 0 of an animated WebP) into packed `RGB8` pixels (discarding
/// alpha) without cloning `ICCP` / `EXIF` metadata blobs.
#[doc(hidden)]
pub fn decode_rgb8_pixels(bytes: &[u8], limits: DecodeLimits) -> Result<Vec<u8>, WebpError> {
    let parsed = parse_container(bytes, limits, false)?;
    decode_parsed_rgb8_alloc(&parsed.info, parsed.payload, limits)
}

/// Decodes a still WebP (or frame 0 of an animated WebP) into packed `RGB8` (discarding alpha).
pub fn decode_rgb8(bytes: &[u8], limits: DecodeLimits) -> Result<DecodedWebp, WebpError> {
    let parsed = parse_container(bytes, limits, true)?;
    let pixels = decode_parsed_rgb8_alloc(&parsed.info, parsed.payload, limits)?;
    Ok(DecodedWebp { info: parsed.info, pixels })
}

/// Decodes a still WebP (or frame 0 of an animated WebP) into caller-supplied packed `RGB8`
/// storage without copying `ICCP` / `EXIF` metadata blobs.
pub fn decode_rgb8_into(
    bytes: &[u8],
    dst: &mut [u8],
    limits: DecodeLimits,
) -> Result<WebpInfo, WebpError> {
    let parsed = parse_container(bytes, limits, false)?;
    decode_parsed_rgb8(&parsed.info, parsed.payload, limits, dst)?;
    Ok(parsed.info)
}

fn decode_parsed_rgba8(
    info: &WebpInfo,
    payload: ParsedPayload<'_>,
    limits: DecodeLimits,
    alpha_mode: AlphaMode,
    dst: &mut [u8],
) -> Result<(), WebpError> {
    let expected = limits.check_image_bytes(info.width, info.height, 4)?;
    if dst.len() != expected {
        return Err(WebpError::InvalidBufferLength { expected, actual: dst.len() });
    }
    match payload {
        ParsedPayload::Still(bs) => {
            let maybe_alpha = info.has_alpha || matches!(bs, Bitstream::Vp8l(_));
            decode_bitstream_rgba8(bs, info.width, info.height, limits, dst)?;
            if alpha_mode == AlphaMode::Premultiplied && maybe_alpha {
                premultiply_rgba8(dst);
            }
        }
        ParsedPayload::Animated { body, after_vp8x_budget } => {
            anim::decode_first_frame_into(
                anim::FirstFrameSpec {
                    width: info.width,
                    height: info.height,
                    background: info.background_color,
                    alpha_mode,
                },
                body,
                limits,
                after_vp8x_budget,
                dst,
            )?;
        }
    }
    Ok(())
}

fn decode_parsed_rgba8_alloc(
    info: &WebpInfo,
    payload: ParsedPayload<'_>,
    limits: DecodeLimits,
    alpha_mode: AlphaMode,
) -> Result<Vec<u8>, WebpError> {
    match payload {
        ParsedPayload::Still(bs) => {
            let maybe_alpha = info.has_alpha || matches!(bs, Bitstream::Vp8l(_));
            let mut pixels = decode_bitstream_rgba8_alloc(bs, info.width, info.height, limits)?;
            if alpha_mode == AlphaMode::Premultiplied && maybe_alpha {
                premultiply_rgba8(&mut pixels);
            }
            Ok(pixels)
        }
        ParsedPayload::Animated { body, after_vp8x_budget } => anim::decode_first_frame_alloc(
            anim::FirstFrameSpec {
                width: info.width,
                height: info.height,
                background: info.background_color,
                alpha_mode,
            },
            body,
            limits,
            after_vp8x_budget,
        ),
    }
}

fn decode_parsed_rgb8_alloc(
    info: &WebpInfo,
    payload: ParsedPayload<'_>,
    limits: DecodeLimits,
) -> Result<Vec<u8>, WebpError> {
    let len = limits.check_image_bytes(info.width, info.height, 3)?;
    match payload {
        ParsedPayload::Still(Bitstream::Vp8 { data, .. }) => vp8::decode_rgb8_alloc(data, limits),
        ParsedPayload::Still(Bitstream::Vp8l(data)) => vp8l::decode_rgb8_alloc(data, limits),
        ParsedPayload::Animated { body, after_vp8x_budget } => {
            let rgba = anim::decode_first_frame_alloc(
                anim::FirstFrameSpec {
                    width: info.width,
                    height: info.height,
                    background: info.background_color,
                    alpha_mode: AlphaMode::Straight,
                },
                body,
                limits,
                after_vp8x_budget,
            )?;
            let mut rgb = try_alloc_vec(len, limits.max_bytes)?;
            vp8l::push_rgba8_to_rgb8(&rgba, &mut rgb);
            Ok(rgb)
        }
    }
}

fn decode_parsed_rgb8(
    info: &WebpInfo,
    payload: ParsedPayload<'_>,
    limits: DecodeLimits,
    dst: &mut [u8],
) -> Result<(), WebpError> {
    let expected = limits.check_image_bytes(info.width, info.height, 3)?;
    if dst.len() != expected {
        return Err(WebpError::InvalidBufferLength { expected, actual: dst.len() });
    }
    match payload {
        ParsedPayload::Still(Bitstream::Vp8 { data, .. }) => vp8::decode_rgb8(data, limits, dst),
        ParsedPayload::Still(Bitstream::Vp8l(data)) => vp8l::decode_rgb8(data, limits, dst),
        ParsedPayload::Animated { body, after_vp8x_budget } => {
            let rgba = anim::decode_first_frame_alloc(
                anim::FirstFrameSpec {
                    width: info.width,
                    height: info.height,
                    background: info.background_color,
                    alpha_mode: AlphaMode::Straight,
                },
                body,
                limits,
                after_vp8x_budget,
            )?;
            copy_rgba8_to_rgb8(&rgba, dst);
            Ok(())
        }
    }
}

#[inline]
fn copy_rgba8_to_rgb8(rgba: &[u8], dst: &mut [u8]) {
    for (out, px) in dst.chunks_exact_mut(3).zip(rgba.chunks_exact(4)) {
        out[0] = px[0];
        out[1] = px[1];
        out[2] = px[2];
    }
}

pub(crate) fn decode_bitstream_rgba8(
    bs: Bitstream<'_>,
    width: u32,
    height: u32,
    limits: DecodeLimits,
    dst: &mut [u8],
) -> Result<(), WebpError> {
    match bs {
        Bitstream::Vp8 { alpha: None, data } => vp8::decode_rgba8(data, limits, dst),
        Bitstream::Vp8 { alpha: Some(chunk), data } => {
            let planes = vp8::decode_planes(data, limits)?;
            if planes.width != width as usize || planes.height != height as usize {
                return Err(WebpError::InvalidDimensions);
            }
            alpha::decode_alpha_into_rgba8(chunk, width, height, limits, dst)?;
            planes.write_rgba8_keep_alpha(dst);
            Ok(())
        }
        Bitstream::Vp8l(data) => vp8l::decode_rgba8(data, limits, dst),
    }
}

pub(crate) fn decode_bitstream_rgba8_alloc(
    bs: Bitstream<'_>,
    width: u32,
    height: u32,
    limits: DecodeLimits,
) -> Result<Vec<u8>, WebpError> {
    match bs {
        Bitstream::Vp8 { alpha: None, data } => vp8::decode_rgba8_alloc(data, limits),
        Bitstream::Vp8 { alpha: Some(chunk), data } => {
            let expected = limits.check_image_bytes(width, height, 4)?;
            let planes = vp8::decode_planes(data, limits)?;
            if planes.width != width as usize || planes.height != height as usize {
                return Err(WebpError::InvalidDimensions);
            }
            let w = width as usize;
            let h = height as usize;
            match alpha::parse_alpha(chunk, width, height, limits)? {
                alpha::ParsedAlpha::Raw { filter, payload } => {
                    let mut dst = try_alloc_vec(expected, limits.max_bytes)?;
                    planes.write_rgba8_vec(&mut dst);
                    drop(planes);
                    alpha::apply_raw_alpha_rgba8(&mut dst, w, h, filter, payload)?;
                    Ok(dst)
                }
                alpha::ParsedAlpha::Lossless { filter, payload } => {
                    let mut dst = vp8l::decode_payload_rgba(payload, width, height, limits)?;
                    alpha::extract_and_unfilter_rgba8(&mut dst, w, h, filter)?;
                    planes.write_rgba8_keep_alpha(&mut dst);
                    Ok(dst)
                }
            }
        }
        Bitstream::Vp8l(data) => vp8l::decode_rgba8_alloc(data, limits),
    }
}

#[cfg(test)]
#[path = "alpha_anim_fast_tests.rs"]
mod alpha_anim_fast_tests;
