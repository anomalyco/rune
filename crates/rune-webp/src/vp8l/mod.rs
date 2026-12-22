//! RFC 9649 Section 3 WebP Lossless (`VP8L`) decoder.

mod bit;
mod huffman;
mod transform;

use alloc::vec::Vec;
use core::mem::size_of;

use crate::error::{
    ByteBudget, DecodeLimits, WebpError, try_alloc_filled, try_alloc_vec, try_reserve_typed,
};
use crate::vp8l::bit::BitReader;
use crate::vp8l::huffman::HuffmanGroup;
use crate::vp8l::transform::{Transform, add_pixels, subsample_size};

const VP8L_SIGNATURE: u8 = 0x2f;
const NUM_LITERAL_CODES: u32 = 256;
const NUM_LENGTH_CODES: u32 = 24;
const COLOR_CACHE_HASH_MUL: u32 = 0x1e35_a7bd;
const MAX_COLOR_CACHE_BITS: u32 = 11;
/// Minimum encoded size of one 5-tree prefix-code group (five 1-symbol 1-bit simple codes).
const MIN_HUFFMAN_GROUP_BITS: u64 = 20;

/// RFC 9649 Section 3.4.1 2D backward-reference distance map (`(dx, dy)` offsets).
static DISTANCE_MAP: [(i8, i8); 120] = [
    (0, 1), (1, 0), (1, 1), (-1, 1), (0, 2), (2, 0), (1, 2), (-1, 2),
    (2, 1), (-2, 1), (2, 2), (-2, 2), (0, 3), (3, 0), (1, 3), (-1, 3),
    (3, 1), (-3, 1), (2, 3), (-2, 3), (3, 2), (-3, 2), (0, 4), (4, 0),
    (1, 4), (-1, 4), (4, 1), (-4, 1), (3, 3), (-3, 3), (2, 4), (-2, 4),
    (4, 2), (-4, 2), (0, 5), (3, 4), (-3, 4), (4, 3), (-4, 3), (5, 0),
    (1, 5), (-1, 5), (5, 1), (-5, 1), (2, 5), (-2, 5), (5, 2), (-5, 2),
    (4, 4), (-4, 4), (3, 5), (-3, 5), (5, 3), (-5, 3), (0, 6), (6, 0),
    (1, 6), (-1, 6), (6, 1), (-6, 1), (2, 6), (-2, 6), (6, 2), (-6, 2),
    (4, 5), (-4, 5), (5, 4), (-5, 4), (3, 6), (-3, 6), (6, 3), (-6, 3),
    (0, 7), (7, 0), (1, 7), (-1, 7), (5, 5), (-5, 5), (7, 1), (-7, 1),
    (4, 6), (-4, 6), (6, 4), (-6, 4), (2, 7), (-2, 7), (7, 2), (-7, 2),
    (3, 7), (-3, 7), (7, 3), (-7, 3), (5, 6), (-5, 6), (6, 5), (-6, 5),
    (8, 0), (4, 7), (-4, 7), (7, 4), (-7, 4), (8, 1), (8, 2), (6, 6),
    (-6, 6), (8, 3), (5, 7), (-5, 7), (7, 5), (-7, 5), (8, 4), (6, 7),
    (-6, 7), (7, 6), (-7, 6), (8, 5), (7, 7), (-7, 7), (8, 6), (8, 7),
];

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

/// Sequential `RGBA8` pixel sink allowing `decode_image_stream` to append straight into a
/// pre-reserved `Vec<[u8; 4]>` without pre-zeroing or write into a caller-supplied slice.
trait PixelSink {
    fn write_px(&mut self, pos: usize, px: [u8; 4]);
    fn copy_cached(
        &mut self,
        pos: usize,
        dist: usize,
        length: usize,
        cache: &mut [[u8; 4]],
        cache_bits: u32,
    );
    fn fill_prev(&mut self, pos: usize, length: usize);
    fn copy_nonoverlapping(&mut self, pos: usize, dist: usize, length: usize);
    fn copy_overlapping(&mut self, pos: usize, dist: usize, length: usize);
}

impl PixelSink for Vec<[u8; 4]> {
    #[inline]
    fn write_px(&mut self, _pos: usize, px: [u8; 4]) {
        self.push(px);
    }

    #[inline]
    fn copy_cached(
        &mut self,
        pos: usize,
        dist: usize,
        length: usize,
        cache: &mut [[u8; 4]],
        cache_bits: u32,
    ) {
        let mut src = pos - dist;
        for _ in 0..length {
            let px = self[src];
            self.push(px);
            cache[hash_rgba(px, cache_bits)] = px;
            src += 1;
        }
    }

    #[inline]
    fn fill_prev(&mut self, pos: usize, length: usize) {
        let px = self[pos - 1];
        self.resize(pos + length, px);
    }

    #[inline]
    fn copy_nonoverlapping(&mut self, pos: usize, dist: usize, length: usize) {
        let src = pos - dist;
        self.extend_from_within(src..src + length);
    }

    #[inline]
    fn copy_overlapping(&mut self, pos: usize, dist: usize, length: usize) {
        let src_start = pos - dist;
        let mut rem = length;
        while rem > 0 {
            let avail = self.len() - src_start;
            let take = rem.min(avail);
            self.extend_from_within(src_start..src_start + take);
            rem -= take;
        }
    }
}

impl PixelSink for [[u8; 4]] {
    #[inline]
    fn write_px(&mut self, pos: usize, px: [u8; 4]) {
        self[pos] = px;
    }

    #[inline]
    fn copy_cached(
        &mut self,
        pos: usize,
        dist: usize,
        length: usize,
        cache: &mut [[u8; 4]],
        cache_bits: u32,
    ) {
        let mut src = pos - dist;
        for i in 0..length {
            let px = self[src];
            self[pos + i] = px;
            cache[hash_rgba(px, cache_bits)] = px;
            src += 1;
        }
    }

    #[inline]
    fn fill_prev(&mut self, pos: usize, length: usize) {
        let px = self[pos - 1];
        self[pos..pos + length].fill(px);
    }

    #[inline]
    fn copy_nonoverlapping(&mut self, pos: usize, dist: usize, length: usize) {
        let src = pos - dist;
        self.copy_within(src..src + length, pos);
    }

    #[inline]
    fn copy_overlapping(&mut self, pos: usize, dist: usize, length: usize) {
        let src_start = pos - dist;
        let mut cur_pos = pos;
        let mut rem = length;
        while rem > 0 {
            let take = rem.min(cur_pos - src_start);
            self.copy_within(src_start..src_start + take, cur_pos);
            cur_pos += take;
            rem -= take;
        }
    }
}

/// Top-up helper requiring `byte_pos + 8 <= data.len()`; keeps `bits` in `56..=63` (or leaves
/// `bits == 64` untouched on entry) without shifting by 64. Uncounted high bits in `[bits, 64)`
/// remain a prefix of `data[byte_pos..]`, so a subsequent OR reproduces identical bits until
/// [`mask_and_sync`] clears them.
#[inline]
fn refill_if_needed(data: &[u8], byte_pos: &mut usize, buf: &mut u64, bits: &mut u32) {
    if *bits < 56 {
        let p = *byte_pos;
        let word = u64::from_le_bytes([
            data[p],
            data[p + 1],
            data[p + 2],
            data[p + 3],
            data[p + 4],
            data[p + 5],
            data[p + 6],
            data[p + 7],
        ]);
        *buf |= word << *bits;
        *byte_pos = p + (((63 - *bits) >> 3) as usize);
        *bits |= 56;
    }
}

#[inline]
fn mask_and_sync(br: &mut BitReader<'_>, byte_pos: usize, buf: u64, bits: u32) {
    let masked = if bits < 64 { buf & ((1u64 << bits) - 1) } else { buf };
    br.set_raw_parts(byte_pos, masked, bits);
}

#[inline]
fn copy_backref<S: PixelSink + ?Sized>(
    br: &mut BitReader<'_>,
    g: &HuffmanGroup,
    code: u32,
    width: usize,
    num_pixels: usize,
    pos: usize,
    out: &mut S,
    cache: &mut [[u8; 4]],
    cache_bits: u32,
) -> Result<usize, WebpError> {
    let length = read_copy_value(code - NUM_LITERAL_CODES, br)? as usize;
    let dist_sym = u32::from(g.decode(g.dist, br)?);
    let plane_code = read_copy_value(dist_sym, br)?;
    let dist = plane_code_to_distance(width, plane_code);
    if dist == 0 || dist > pos || length > num_pixels - pos {
        return Err(WebpError::InvalidBitstream);
    }
    if cache_bits > 0 {
        out.copy_cached(pos, dist, length, cache, cache_bits);
    } else if dist == 1 {
        out.fill_prev(pos, length);
    } else if dist >= length {
        out.copy_nonoverlapping(pos, dist, length);
    } else {
        out.copy_overlapping(pos, dist, length);
    }
    Ok(length)
}

fn decode_single_group<S: PixelSink + ?Sized>(
    br: &mut BitReader<'_>,
    width: usize,
    num_pixels: usize,
    g: &HuffmanGroup,
    out: &mut S,
    cache: &mut [[u8; 4]],
    cache_bits: u32,
) -> Result<(), WebpError> {
    let mut pos = 0usize;
    let entries = g.entries.as_slice();
    let (green, red, blue, alpha) = (g.green, g.red, g.blue, g.alpha);
    let needs_alpha_refill = g.literal_max_bits > 56;
    // Reserve 7 extra bytes when literal_max_bits > 56 so an optional mid-literal refill before
    // alpha stays in bounds after the initial refill advances byte_pos by at most 7 bytes.
    let min_tail = if needs_alpha_refill { 15 } else { 8 };

    let (data, mut byte_pos, mut buf, mut bits) = br.as_raw_parts();
    if let Some(limit) = data.len().checked_sub(min_tail) {
        while pos < num_pixels && byte_pos <= limit {
            refill_if_needed(data, &mut byte_pos, &mut buf, &mut bits);
            let code = u32::from(HuffmanGroup::decode_fast(entries, green, &mut buf, &mut bits));
            if code < NUM_LITERAL_CODES {
                let r = HuffmanGroup::decode_fast(entries, red, &mut buf, &mut bits) as u8;
                let b = HuffmanGroup::decode_fast(entries, blue, &mut buf, &mut bits) as u8;
                if needs_alpha_refill && bits < 15 {
                    refill_if_needed(data, &mut byte_pos, &mut buf, &mut bits);
                }
                let a = HuffmanGroup::decode_fast(entries, alpha, &mut buf, &mut bits) as u8;
                let px = [r, code as u8, b, a];
                out.write_px(pos, px);
                if cache_bits > 0 {
                    cache[hash_rgba(px, cache_bits)] = px;
                }
                pos += 1;
            } else if code < NUM_LITERAL_CODES + NUM_LENGTH_CODES {
                mask_and_sync(br, byte_pos, buf, bits);
                pos += copy_backref(br, g, code, width, num_pixels, pos, out, cache, cache_bits)?;
                let parts = br.as_raw_parts();
                byte_pos = parts.1;
                buf = parts.2;
                bits = parts.3;
            } else {
                let key = (code - NUM_LITERAL_CODES - NUM_LENGTH_CODES) as usize;
                let Some(&px) = cache.get(key) else {
                    return Err(WebpError::InvalidBitstream);
                };
                // RFC 9649 Section 3.4.1: cache lookups are not re-inserted into the cache.
                out.write_px(pos, px);
                pos += 1;
            }
        }
        mask_and_sync(br, byte_pos, buf, bits);
    }

    while pos < num_pixels {
        let code = u32::from(g.decode(green, br)?);
        if code < NUM_LITERAL_CODES {
            let r = g.decode(red, br)? as u8;
            let b = g.decode(blue, br)? as u8;
            let a = g.decode(alpha, br)? as u8;
            let px = [r, code as u8, b, a];
            out.write_px(pos, px);
            if cache_bits > 0 {
                cache[hash_rgba(px, cache_bits)] = px;
            }
            pos += 1;
        } else if code < NUM_LITERAL_CODES + NUM_LENGTH_CODES {
            pos += copy_backref(br, g, code, width, num_pixels, pos, out, cache, cache_bits)?;
        } else {
            let key = (code - NUM_LITERAL_CODES - NUM_LENGTH_CODES) as usize;
            let Some(&px) = cache.get(key) else {
                return Err(WebpError::InvalidBitstream);
            };
            // RFC 9649 Section 3.4.1: cache lookups are not re-inserted into the cache.
            out.write_px(pos, px);
            pos += 1;
        }
    }
    Ok(())
}

fn decode_image_stream<S: PixelSink + ?Sized>(
    br: &mut BitReader<'_>,
    width: u32,
    num_pixels: usize,
    header: StreamHeader,
    out: &mut S,
    limits: DecodeLimits,
) -> Result<(), WebpError> {
    let StreamHeader { cache_bits, cache_size, huffman_bits, meta_w, meta_img, groups } = header;
    let mut cache = try_alloc_filled(cache_size, [0u8; 4], limits.max_bytes)?;
    let w = width as usize;
    if huffman_bits == 0 {
        return decode_single_group(br, w, num_pixels, &groups[0], out, &mut cache, cache_bits);
    }

    let tile_mask = (1usize << huffman_bits) - 1;
    let mut pos = 0usize;
    let mut x = 0usize;
    let mut y = 0usize;
    let mut group_idx = meta_group(meta_img[0]);

    while pos < num_pixels {
        if (x & tile_mask) == 0 {
            group_idx = meta_group(meta_img[(y >> huffman_bits) * meta_w + (x >> huffman_bits)]);
        }
        let g = &groups[group_idx];
        let code = u32::from(g.decode(g.green, br)?);

        if code < NUM_LITERAL_CODES {
            let red = g.decode(g.red, br)? as u8;
            let blue = g.decode(g.blue, br)? as u8;
            let alpha = g.decode(g.alpha, br)? as u8;
            let px = [red, code as u8, blue, alpha];
            out.write_px(pos, px);
            if cache_bits > 0 {
                cache[hash_rgba(px, cache_bits)] = px;
            }
            pos += 1;
            x += 1;
            if x == w {
                x = 0;
                y += 1;
            }
        } else if code < NUM_LITERAL_CODES + NUM_LENGTH_CODES {
            let length =
                copy_backref(br, g, code, w, num_pixels, pos, out, &mut cache, cache_bits)?;
            pos += length;
            x += length;
            if x >= w {
                y += x / w;
                x %= w;
            }
            if pos < num_pixels {
                group_idx =
                    meta_group(meta_img[(y >> huffman_bits) * meta_w + (x >> huffman_bits)]);
            }
        } else {
            let key = (code - NUM_LITERAL_CODES - NUM_LENGTH_CODES) as usize;
            let Some(&px) = cache.get(key) else {
                return Err(WebpError::InvalidBitstream);
            };
            // RFC 9649 Section 3.4.1: cache lookups are not re-inserted into the cache.
            out.write_px(pos, px);
            pos += 1;
            x += 1;
            if x == w {
                x = 0;
                y += 1;
            }
        }
    }
    Ok(())
}

#[inline]
const fn hash_rgba(px: [u8; 4], cache_bits: u32) -> usize {
    // RFC 9649 Section 3.4.1 hashes the packed `0xAARRGGBB` word.
    let argb = u32::from_be_bytes([px[3], px[0], px[1], px[2]]);
    (argb.wrapping_mul(COLOR_CACHE_HASH_MUL) >> (32 - cache_bits)) as usize
}

#[inline]
const fn meta_group(px: [u8; 4]) -> usize {
    ((px[0] as usize) << 8) | (px[1] as usize)
}

#[inline]
fn read_copy_value(prefix_code: u32, br: &mut BitReader<'_>) -> Result<u32, WebpError> {
    if prefix_code < 4 {
        Ok(prefix_code + 1)
    } else {
        let extra_bits = (prefix_code - 2) >> 1;
        let offset = (2 + (prefix_code & 1)) << extra_bits;
        Ok(offset + br.read_bits(extra_bits)? + 1)
    }
}

#[inline]
fn plane_code_to_distance(width: usize, plane_code: u32) -> usize {
    if plane_code > 120 {
        (plane_code - 120) as usize
    } else {
        let (dx, dy) = DISTANCE_MAP[(plane_code - 1) as usize];
        let dist = (isize::from(dy)) * (width as isize) + isize::from(dx);
        if dist < 1 { 1 } else { dist as usize }
    }
}

#[cfg(test)]
#[path = "huffman_fast_tests.rs"]
mod huffman_fast_tests;
