//! RFC 9649 Section 3 WebP Lossless (`VP8L`) decoder.

mod bit;
mod huffman;
mod stream;
mod transform;

use alloc::vec::Vec;
use core::mem::size_of;

use crate::error::{ByteBudget, DecodeLimits, WebpError, try_alloc_vec, try_reserve_typed};
use crate::vp8l::bit::BitReader;
use crate::vp8l::huffman::HuffmanGroup;
use crate::vp8l::stream::decode_image_stream;
#[cfg(test)]
use crate::vp8l::stream::{PixelSink, hash_rgba, mask_and_sync, refill_if_needed};
use crate::vp8l::transform::{Transform, add_pixels, subsample_size};

const VP8L_SIGNATURE: u8 = 0x2f;
const NUM_LITERAL_CODES: u32 = 256;
const NUM_LENGTH_CODES: u32 = 24;
const MAX_COLOR_CACHE_BITS: u32 = 11;
/// Minimum encoded size of one 5-tree prefix-code group (five 1-symbol 1-bit simple codes).
const MIN_HUFFMAN_GROUP_BITS: u64 = 20;

/// Parsed 5-byte `VP8L` bitstream header.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Vp8lHeader {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) has_alpha: bool,
}

/// Parses and validates a 5-byte `VP8L` chunk header against `limits`.
pub(crate) fn parse_header(data: &[u8], limits: DecodeLimits) -> Result<Vp8lHeader, WebpError> {
    if data.len() < 5 {
        return Err(WebpError::UnexpectedEof);
    }
    if data[0] != VP8L_SIGNATURE {
        return Err(WebpError::InvalidHeader);
    }
    let bits = u32::from_le_bytes([data[1], data[2], data[3], data[4]]);
    let width = (bits & 0x3fff) + 1;
    let height = ((bits >> 14) & 0x3fff) + 1;
    let has_alpha = ((bits >> 28) & 1) != 0;
    let version = (bits >> 29) & 0x07;
    if version != 0 {
        return Err(WebpError::UnsupportedFormat);
    }
    let _ = limits.check_dimensions(width, height)?;
    Ok(Vp8lHeader { width, height, has_alpha })
}

struct StreamHeader {
    cache_bits: u32,
    cache_size: usize,
    huffman_bits: usize,
    meta_w: usize,
    meta_img: Vec<[u8; 4]>,
    groups: Vec<HuffmanGroup>,
}

struct ParsedPayloadStream<'a> {
    br: BitReader<'a>,
    transforms: [Option<Transform>; 4],
    num_transforms: usize,
    cur_width: u32,
    header: StreamHeader,
    out_bytes: usize,
}

/// Decodes a complete `VP8L` chunk (including its 5-byte header) directly into packed `RGBA8`
/// `dst` without allocating an intermediate full-frame pixel buffer.
pub(crate) fn decode_rgba8(
    data: &[u8],
    limits: DecodeLimits,
    dst: &mut [u8],
) -> Result<(), WebpError> {
    let hdr = parse_header(data, limits)?;
    decode_payload_rgba_into(&data[5..], hdr.width, hdr.height, limits, dst)
}

/// Decodes a complete `VP8L` chunk (including its 5-byte header) directly into a single newly
/// allocated packed `RGBA8` buffer, deferring allocation until transform and prefix headers parse.
pub(crate) fn decode_rgba8_alloc(
    data: &[u8],
    limits: DecodeLimits,
) -> Result<Vec<u8>, WebpError> {
    let hdr = parse_header(data, limits)?;
    decode_payload_rgba(&data[5..], hdr.width, hdr.height, limits)
}

/// Decodes a complete `VP8L` chunk (including its 5-byte header) into packed `RGB8` `dst`.
pub(crate) fn decode_rgb8(
    data: &[u8],
    limits: DecodeLimits,
    dst: &mut [u8],
) -> Result<(), WebpError> {
    let hdr = parse_header(data, limits)?;
    let expected = limits.check_image_bytes(hdr.width, hdr.height, 3)?;
    if dst.len() != expected {
        return Err(WebpError::InvalidBufferLength { expected, actual: dst.len() });
    }
    let rgba = decode_payload_rgba(&data[5..], hdr.width, hdr.height, limits)?;
    unpack_rgba8_to_rgb8(&rgba, dst);
    Ok(())
}

/// Decodes a complete `VP8L` chunk (including its 5-byte header) into a newly allocated packed
/// `RGB8` buffer, deferring the output allocation until the payload decodes.
pub(crate) fn decode_rgb8_alloc(
    data: &[u8],
    limits: DecodeLimits,
) -> Result<Vec<u8>, WebpError> {
    let hdr = parse_header(data, limits)?;
    let len = limits.check_image_bytes(hdr.width, hdr.height, 3)?;
    let rgba = decode_payload_rgba(&data[5..], hdr.width, hdr.height, limits)?;
    let mut dst = try_alloc_vec(len, limits.max_bytes)?;
    push_rgba8_to_rgb8(&rgba, &mut dst);
    Ok(dst)
}

#[inline]
fn unpack_rgba8_to_rgb8(rgba: &[u8], dst: &mut [u8]) {
    for (out, px) in dst.chunks_exact_mut(3).zip(rgba.chunks_exact(4)) {
        out[0] = px[0];
        out[1] = px[1];
        out[2] = px[2];
    }
}

#[inline]
pub(crate) fn push_rgba8_to_rgb8(rgba: &[u8], dst: &mut Vec<u8>) {
    let mut buf = [0u8; 64 * 3];
    for chunk in rgba.chunks(64 * 4) {
        let count = chunk.len() / 4;
        for (out, px) in buf[..count * 3].chunks_exact_mut(3).zip(chunk.chunks_exact(4)) {
            out[0] = px[0];
            out[1] = px[1];
            out[2] = px[2];
        }
        dst.extend_from_slice(&buf[..count * 3]);
    }
}

/// Decodes a headerless `VP8L` payload (transforms + entropy-coded pixel stream) directly into
/// packed `RGBA8` bytes. Shared by `VP8L` chunks and lossless `ALPH` chunks (`method = 1`).
pub(crate) fn decode_payload_rgba(
    payload: &[u8],
    width: u32,
    height: u32,
    limits: DecodeLimits,
) -> Result<Vec<u8>, WebpError> {
    let mut parsed = parse_payload_stream(payload, width, height, limits)?;
    let total_pixels = parsed.out_bytes / size_of::<[u8; 4]>();
    let h = height as usize;
    let stream_pixels = parsed.cur_width as usize * h;
    let mut pixels = try_reserve_typed::<[u8; 4]>(total_pixels, limits.max_bytes)?;
    decode_image_stream(
        &mut parsed.br,
        parsed.cur_width,
        stream_pixels,
        parsed.header,
        &mut pixels,
        limits,
    )?;
    if parsed.cur_width < width {
        pixels.resize(total_pixels, [0u8; 4]);
    }
    apply_inverse_transforms(&parsed.transforms[..parsed.num_transforms], &mut pixels, h)?;
    Ok(pixels.into_flattened())
}

/// Decodes a headerless `VP8L` payload directly into caller-supplied packed `RGBA8` `dst`.
pub(crate) fn decode_payload_rgba_into(
    payload: &[u8],
    width: u32,
    height: u32,
    limits: DecodeLimits,
    dst: &mut [u8],
) -> Result<(), WebpError> {
    let expected = limits.check_image_bytes(width, height, size_of::<[u8; 4]>())?;
    if dst.len() != expected {
        return Err(WebpError::InvalidBufferLength { expected, actual: dst.len() });
    }
    let mut parsed = parse_payload_stream(payload, width, height, limits)?;
    let h = height as usize;
    let pixels = dst.as_chunks_mut::<4>().0;
    let stream_pixels = parsed.cur_width as usize * h;
    decode_image_stream(
        &mut parsed.br,
        parsed.cur_width,
        stream_pixels,
        parsed.header,
        &mut pixels[..stream_pixels],
        limits,
    )?;
    apply_inverse_transforms(&parsed.transforms[..parsed.num_transforms], pixels, h)
}

fn parse_payload_stream(
    payload: &[u8],
    width: u32,
    height: u32,
    limits: DecodeLimits,
) -> Result<ParsedPayloadStream<'_>, WebpError> {
    let out_bytes = limits.check_image_bytes(width, height, size_of::<[u8; 4]>())?;
    let mut budget = ByteBudget::new(limits.max_bytes);
    budget.charge(out_bytes)?;

    let mut br = BitReader::new(payload);
    let (transforms, num_transforms, cur_width) =
        read_transforms(&mut br, width, height, limits, &mut budget)?;
    let header = read_stream_header(&mut br, cur_width, height, true, limits, &mut budget)?;
    Ok(ParsedPayloadStream { br, transforms, num_transforms, cur_width, header, out_bytes })
}

fn apply_inverse_transforms(
    transforms: &[Option<Transform>],
    pixels: &mut [[u8; 4]],
    height: usize,
) -> Result<(), WebpError> {
    for transform in transforms.iter().rev().flatten() {
        transform.apply_inverse(pixels, height)?;
    }
    Ok(())
}

fn read_transforms(
    br: &mut BitReader<'_>,
    width: u32,
    height: u32,
    limits: DecodeLimits,
    budget: &mut ByteBudget,
) -> Result<([Option<Transform>; 4], usize, u32), WebpError> {
    // At most 4 unique transforms can appear in a VP8L stream; keep them inline on the stack.
    let mut transforms: [Option<Transform>; 4] = [None, None, None, None];
    let mut count = 0usize;
    let mut seen_mask = 0u8;
    let mut cur_width = width;

    while br.read_bit()? {
        let kind = br.read_bits(2)? as u8;
        let bit = 1u8 << kind;
        if (seen_mask & bit) != 0 || count >= transforms.len() {
            return Err(WebpError::InvalidBitstream);
        }
        seen_mask |= bit;
        let transform = match kind {
            0 | 1 => {
                let size_bits = br.read_bits(3)? + 2;
                let bw = subsample_size(cur_width, size_bits);
                let bh = subsample_size(height, size_bits);
                let _ = limits.check_image_bytes(bw, bh, size_of::<[u8; 4]>())?;
                let data = decode_subimage_alloc(br, bw, bh, limits, budget)?;
                if kind == 0 {
                    Transform::Predictor {
                        width: cur_width as usize,
                        size_bits,
                        block_w: bw as usize,
                        data,
                    }
                } else {
                    Transform::CrossColor {
                        width: cur_width as usize,
                        size_bits,
                        block_w: bw as usize,
                        data,
                    }
                }
            }
            2 => Transform::SubtractGreen { width: cur_width as usize },
            3 => {
                let table_size = br.read_bits(8)? + 1;
                let mut palette = decode_subimage_alloc(br, table_size, 1, limits, budget)?;
                for i in 1..palette.len() {
                    palette[i] = add_pixels(palette[i], palette[i - 1]);
                }
                let width_bits = if table_size <= 2 {
                    3
                } else if table_size <= 4 {
                    2
                } else if table_size <= 16 {
                    1
                } else {
                    0
                };
                let unpacked_width = cur_width as usize;
                cur_width = subsample_size(cur_width, width_bits);
                Transform::ColorIndexing {
                    unpacked_width,
                    packed_width: cur_width as usize,
                    width_bits,
                    palette,
                }
            }
            _ => return Err(WebpError::InvalidBitstream),
        };
        transforms[count] = Some(transform);
        count += 1;
    }
    Ok((transforms, count, cur_width))
}

fn decode_subimage_alloc(
    br: &mut BitReader<'_>,
    width: u32,
    height: u32,
    limits: DecodeLimits,
    budget: &mut ByteBudget,
) -> Result<Vec<[u8; 4]>, WebpError> {
    let count = (width as usize)
        .checked_mul(height as usize)
        .ok_or(WebpError::MemoryLimitExceeded { needed: None, max: budget.max() })?;
    let bytes = count
        .checked_mul(size_of::<[u8; 4]>())
        .ok_or(WebpError::MemoryLimitExceeded { needed: None, max: budget.max() })?;
    budget.charge(bytes)?;
    let header = read_stream_header(br, width, height, false, limits, budget)?;
    let mut pixels = try_reserve_typed::<[u8; 4]>(count, limits.max_bytes)?;
    decode_image_stream(br, width, count, header, &mut pixels, limits)?;
    Ok(pixels)
}

fn read_stream_header(
    br: &mut BitReader<'_>,
    width: u32,
    height: u32,
    read_meta: bool,
    limits: DecodeLimits,
    budget: &mut ByteBudget,
) -> Result<StreamHeader, WebpError> {
    let cache_bits = if br.read_bit()? {
        let cb = br.read_bits(4)?;
        if cb == 0 || cb > MAX_COLOR_CACHE_BITS {
            return Err(WebpError::InvalidBitstream);
        }
        cb
    } else {
        0
    };
    let cache_size = if cache_bits > 0 { 1usize << cache_bits } else { 0 };
    budget.charge(cache_size * size_of::<[u8; 4]>())?;

    let (huffman_bits, meta_w, meta_img, num_groups) = if read_meta && br.read_bit()? {
        let hb = br.read_bits(3)? + 2;
        let mw = subsample_size(width, hb);
        let mh = subsample_size(height, hb);
        let _ = limits.check_image_bytes(mw, mh, size_of::<[u8; 4]>())?;
        let meta = decode_subimage_alloc(br, mw, mh, limits, budget)?;
        let mut max_code = 0usize;
        for &px in &meta {
            let code = meta_group(px);
            if code > max_code {
                max_code = code;
            }
        }
        (hb as usize, mw as usize, meta, max_code + 1)
    } else {
        (0usize, 0usize, Vec::new(), 1usize)
    };

    let groups_bytes = num_groups
        .checked_mul(size_of::<HuffmanGroup>())
        .ok_or(WebpError::MemoryLimitExceeded { needed: None, max: budget.max() })?;
    // Charge the budget first so MemoryLimitExceeded takes precedence over truncated inputs.
    budget.charge(groups_bytes)?;
    if (num_groups as u64).saturating_mul(MIN_HUFFMAN_GROUP_BITS) > br.remaining_bits() {
        return Err(WebpError::UnexpectedEof);
    }
    let mut groups = try_reserve_typed::<HuffmanGroup>(num_groups, limits.max_bytes)?;
    let green_size = (NUM_LITERAL_CODES + NUM_LENGTH_CODES) as usize + cache_size;
    for _ in 0..num_groups {
        groups.push(HuffmanGroup::read(br, green_size, budget)?);
    }

    Ok(StreamHeader { cache_bits, cache_size, huffman_bits, meta_w, meta_img, groups })
}

#[inline]
const fn meta_group(px: [u8; 4]) -> usize {
    ((px[0] as usize) << 8) | (px[1] as usize)
}

#[cfg(test)]
#[path = "huffman_fast_tests.rs"]
mod huffman_fast_tests;

#[cfg(test)]
#[path = "stream_fast_tests.rs"]
mod stream_fast_tests;
