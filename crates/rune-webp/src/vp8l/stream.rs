//! Register-resident VP8L entropy-stream decoding and sequential `RGBA8` pixel sinks
//! (RFC 9649 Section 3.4).

use alloc::vec::Vec;

use crate::error::{DecodeLimits, WebpError, try_alloc_filled};
use crate::vp8l::bit::BitReader;
use crate::vp8l::huffman::HuffmanGroup;
use crate::vp8l::{NUM_LENGTH_CODES, NUM_LITERAL_CODES, StreamHeader, meta_group};

const COLOR_CACHE_HASH_MUL: u32 = 0x1e35_a7bd;
/// Minimum unread trailing bytes required to enter a fast-path iteration.
///
/// Each iteration calls [`refill_if_needed`] at most twice: once before decoding the green symbol,
/// plus once optionally before a 15-bit alpha symbol (`literal_max_bits > 56`) or before up to 18
/// distance extra bits (`bits < 18`). Each call advances `byte_pos` by at most 7 bytes
/// (`(63 - bits) >> 3` for `bits < 56`) and reads 8 bytes, so the second call reads at most
/// `byte_pos + 7 + 8 = byte_pos + 15`. Reserving 16 bytes (one guard byte above the tight 15-byte
/// bound) keeps both 8-byte loads strictly in bounds and keeps every token (at most 60 bits for a
/// literal or 58 bits for a back-reference) clear of EOF (`>= 128` trailing bits).
pub(super) const FAST_TAIL_BYTES: usize = 16;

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

/// Sequential `RGBA8` pixel sink allowing [`decode_image_stream`] to append straight into a
/// pre-reserved `Vec<[u8; 4]>` without pre-zeroing or write into a caller-supplied slice.
pub(super) trait PixelSink {
    fn write_px(&mut self, pos: usize, px: [u8; 4]);
    fn as_pixels(&self) -> &[[u8; 4]];
    fn fill_prev(&mut self, pos: usize, length: usize);
    fn copy_nonoverlapping(&mut self, pos: usize, dist: usize, length: usize);
    fn copy_overlapping(&mut self, pos: usize, dist: usize, length: usize);

    /// Copies `length` pixels from `pos - dist` into `pos..pos + length` in bulk, then inserts the
    /// copied pixels into `cache`.
    ///
    /// When `dist < length`, the copied run is periodic with period `dist`, so every distinct
    /// pixel's final write occurs inside the trailing `dist` pixels in the exact same relative
    /// order; hashing only that suffix (`1` pixel for `dist == 1`) yields the identical final
    /// `cache` state as per-pixel insertion, including hash collisions.
    #[inline]
    fn copy_cached(
        &mut self,
        pos: usize,
        dist: usize,
        length: usize,
        cache: &mut [[u8; 4]],
        cache_bits: u32,
    ) {
        if length == 0 {
            return;
        }
        if dist == 1 {
            self.fill_prev(pos, length);
            let px = self.as_pixels()[pos];
            cache[hash_rgba(px, cache_bits)] = px;
        } else if dist >= length {
            self.copy_nonoverlapping(pos, dist, length);
            insert_cache_slice(&self.as_pixels()[pos..pos + length], cache, cache_bits);
        } else {
            self.copy_overlapping(pos, dist, length);
            let tail_start = pos + (length - dist);
            insert_cache_slice(&self.as_pixels()[tail_start..pos + length], cache, cache_bits);
        }
    }
}

#[inline]
fn insert_cache_slice(pixels: &[[u8; 4]], cache: &mut [[u8; 4]], cache_bits: u32) {
    for &px in pixels {
        cache[hash_rgba(px, cache_bits)] = px;
    }
}

impl PixelSink for Vec<[u8; 4]> {
    #[inline]
    fn write_px(&mut self, _pos: usize, px: [u8; 4]) {
        self.push(px);
    }

    #[inline]
    fn as_pixels(&self) -> &[[u8; 4]] {
        self.as_slice()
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
    fn as_pixels(&self) -> &[[u8; 4]] {
        self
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

#[derive(Clone, Copy)]
struct FastCursor {
    byte_pos: usize,
    buf: u64,
    bits: u32,
}

/// Top-up helper requiring `byte_pos + 8 <= data.len()`; keeps `bits` in `56..=63` (or leaves
/// `bits == 64` untouched on entry) without shifting by 64. Uncounted high bits in `[bits, 64)`
/// remain a prefix of `data[byte_pos..]`, so a subsequent OR reproduces identical bits until
/// [`mask_and_sync`] clears them.
#[inline]
pub(super) fn refill_if_needed(data: &[u8], byte_pos: &mut usize, buf: &mut u64, bits: &mut u32) {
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
pub(super) fn mask_and_sync(br: &mut BitReader<'_>, byte_pos: usize, buf: u64, bits: u32) {
    let masked = if bits < 64 { buf & ((1u64 << bits) - 1) } else { buf };
    br.set_raw_parts(byte_pos, masked, bits);
}

#[inline]
fn write_backref<S: PixelSink + ?Sized>(
    width: usize,
    num_pixels: usize,
    pos: usize,
    length: usize,
    plane_code: u32,
    out: &mut S,
    cache: &mut [[u8; 4]],
    cache_bits: u32,
) -> Result<(), WebpError> {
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
    Ok(())
}

/// Decodes tokens within `pos..span_end` using one prefix-code group `g` while
/// `cur.byte_pos <= limit`, keeping `(byte_pos, buf, bits)` in local registers.
///
/// A back-reference starting before `span_end` may advance `*pos` past `span_end` (up to
/// `num_pixels`), ending the span so the caller refreshes `(x, y)` and the active meta-prefix tile.
#[inline]
fn decode_span_fast<S: PixelSink + ?Sized>(
    data: &[u8],
    limit: usize,
    cur: &mut FastCursor,
    width: usize,
    num_pixels: usize,
    span_end: usize,
    pos: &mut usize,
    g: &HuffmanGroup,
    out: &mut S,
    cache: &mut [[u8; 4]],
    cache_bits: u32,
) -> Result<(), WebpError> {
    let entries = g.entries.as_slice();
    let (green, red, blue, alpha, dist_tree) = (g.green, g.red, g.blue, g.alpha, g.dist);
    let needs_alpha_refill = g.literal_max_bits > 56;
    let mut byte_pos = cur.byte_pos;
    let mut buf = cur.buf;
    let mut bits = cur.bits;
    let mut p = *pos;

    while p < span_end && byte_pos <= limit {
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
            out.write_px(p, px);
            if cache_bits > 0 {
                cache[hash_rgba(px, cache_bits)] = px;
            }
            p += 1;
        } else if code < NUM_LITERAL_CODES + NUM_LENGTH_CODES {
            // After the initial refill (`bits >= 56`): green (<= 15) + length extra (<= 10 for
            // prefix 0..=23) + dist symbol (<= 15 for alphabet 40) consume <= 40 bits, leaving
            // >= 16 bits. Top up before distance extra bits (<= 18 for prefix 0..=39) when needed.
            let length =
                read_copy_value_fast(code - NUM_LITERAL_CODES, &mut buf, &mut bits) as usize;
            let dist_sym =
                u32::from(HuffmanGroup::decode_fast(entries, dist_tree, &mut buf, &mut bits));
            if bits < 18 {
                refill_if_needed(data, &mut byte_pos, &mut buf, &mut bits);
            }
            let plane_code = read_copy_value_fast(dist_sym, &mut buf, &mut bits);
            if let Err(err) =
                write_backref(width, num_pixels, p, length, plane_code, out, cache, cache_bits)
            {
                *cur = FastCursor { byte_pos, buf, bits };
                *pos = p;
                return Err(err);
            }
            p += length;
        } else {
            let key = (code - NUM_LITERAL_CODES - NUM_LENGTH_CODES) as usize;
            let Some(&px) = cache.get(key) else {
                *cur = FastCursor { byte_pos, buf, bits };
                *pos = p;
                return Err(WebpError::InvalidBitstream);
            };
            // RFC 9649 Section 3.4.1: cache lookups are not re-inserted into the cache.
            out.write_px(p, px);
            p += 1;
        }
    }

    *cur = FastCursor { byte_pos, buf, bits };
    *pos = p;
    Ok(())
}

#[inline]
fn decode_token_slow<S: PixelSink + ?Sized>(
    br: &mut BitReader<'_>,
    g: &HuffmanGroup,
    width: usize,
    num_pixels: usize,
    pos: usize,
    out: &mut S,
    cache: &mut [[u8; 4]],
    cache_bits: u32,
) -> Result<usize, WebpError> {
    let code = u32::from(g.decode(g.green, br)?);
    if code < NUM_LITERAL_CODES {
        let r = g.decode(g.red, br)? as u8;
        let b = g.decode(g.blue, br)? as u8;
        let a = g.decode(g.alpha, br)? as u8;
        let px = [r, code as u8, b, a];
        out.write_px(pos, px);
        if cache_bits > 0 {
            cache[hash_rgba(px, cache_bits)] = px;
        }
        Ok(1)
    } else if code < NUM_LITERAL_CODES + NUM_LENGTH_CODES {
        let length = read_copy_value(code - NUM_LITERAL_CODES, br)? as usize;
        let dist_sym = u32::from(g.decode(g.dist, br)?);
        let plane_code = read_copy_value(dist_sym, br)?;
        write_backref(width, num_pixels, pos, length, plane_code, out, cache, cache_bits)?;
        Ok(length)
    } else {
        let key = (code - NUM_LITERAL_CODES - NUM_LENGTH_CODES) as usize;
        let Some(&px) = cache.get(key) else {
            return Err(WebpError::InvalidBitstream);
        };
        // RFC 9649 Section 3.4.1: cache lookups are not re-inserted into the cache.
        out.write_px(pos, px);
        Ok(1)
    }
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
    let (data, byte_pos, buf, bits) = br.as_raw_parts();
    if let Some(limit) = data.len().checked_sub(FAST_TAIL_BYTES) {
        let mut cur = FastCursor { byte_pos, buf, bits };
        let res = decode_span_fast(
            data, limit, &mut cur, width, num_pixels, num_pixels, &mut pos, g, out, cache,
            cache_bits,
        );
        mask_and_sync(br, cur.byte_pos, cur.buf, cur.bits);
        res?;
    }
    while pos < num_pixels {
        pos += decode_token_slow(br, g, width, num_pixels, pos, out, cache, cache_bits)?;
    }
    Ok(())
}

fn decode_multi_group<S: PixelSink + ?Sized>(
    br: &mut BitReader<'_>,
    width: usize,
    num_pixels: usize,
    huffman_bits: usize,
    meta_w: usize,
    meta_img: &[[u8; 4]],
    groups: &[HuffmanGroup],
    out: &mut S,
    cache: &mut [[u8; 4]],
    cache_bits: u32,
) -> Result<(), WebpError> {
    let tile_w = 1usize << huffman_bits;
    let tile_mask = tile_w - 1;
    let mut pos = 0usize;
    let mut x = 0usize;
    let mut y = 0usize;

    let (data, byte_pos, buf, bits) = br.as_raw_parts();
    if let Some(limit) = data.len().checked_sub(FAST_TAIL_BYTES) {
        let mut cur = FastCursor { byte_pos, buf, bits };
        while pos < num_pixels && cur.byte_pos <= limit {
            let group_idx =
                meta_group(meta_img[(y >> huffman_bits) * meta_w + (x >> huffman_bits)]);
            let Some(g) = groups.get(group_idx) else {
                mask_and_sync(br, cur.byte_pos, cur.buf, cur.bits);
                return Err(WebpError::InvalidBitstream);
            };
            let tile_rem = (tile_w - (x & tile_mask)).min(width - x);
            let span_start = pos;
            let span_end = span_start + tile_rem.min(num_pixels - span_start);
            if let Err(err) = decode_span_fast(
                data, limit, &mut cur, width, num_pixels, span_end, &mut pos, g, out, cache,
                cache_bits,
            ) {
                mask_and_sync(br, cur.byte_pos, cur.buf, cur.bits);
                return Err(err);
            }
            (x, y) = advance_xy(x, y, width, pos - span_start);
        }
        mask_and_sync(br, cur.byte_pos, cur.buf, cur.bits);
    }

    if pos < num_pixels {
        let mut group_idx =
            meta_group(meta_img[(y >> huffman_bits) * meta_w + (x >> huffman_bits)]);
        while pos < num_pixels {
            if (x & tile_mask) == 0 {
                group_idx =
                    meta_group(meta_img[(y >> huffman_bits) * meta_w + (x >> huffman_bits)]);
            }
            let Some(g) = groups.get(group_idx) else {
                return Err(WebpError::InvalidBitstream);
            };
            let step = decode_token_slow(br, g, width, num_pixels, pos, out, cache, cache_bits)?;
            pos += step;
            if step == 1 {
                x += 1;
                if x == width {
                    x = 0;
                    y += 1;
                }
            } else {
                (x, y) = advance_xy(x, y, width, step);
                if pos < num_pixels {
                    group_idx =
                        meta_group(meta_img[(y >> huffman_bits) * meta_w + (x >> huffman_bits)]);
                }
            }
        }
    }
    Ok(())
}

pub(super) fn decode_image_stream<S: PixelSink + ?Sized>(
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
        let Some(g) = groups.first() else {
            return Err(WebpError::InvalidBitstream);
        };
        return decode_single_group(br, w, num_pixels, g, out, &mut cache, cache_bits);
    }
    decode_multi_group(
        br, w, num_pixels, huffman_bits, meta_w, &meta_img, &groups, out, &mut cache, cache_bits,
    )
}

#[inline]
const fn advance_xy(x: usize, y: usize, width: usize, delta: usize) -> (usize, usize) {
    let nx = x + delta;
    if nx < width {
        return (nx, y);
    }
    if nx == width { (0, y + 1) } else { (nx % width, y + nx / width) }
}

#[inline]
pub(super) const fn hash_rgba(px: [u8; 4], cache_bits: u32) -> usize {
    // RFC 9649 Section 3.4.1 hashes the packed `0xAARRGGBB` word.
    let argb = u32::from_be_bytes([px[3], px[0], px[1], px[2]]);
    (argb.wrapping_mul(COLOR_CACHE_HASH_MUL) >> (32 - cache_bits)) as usize
}

#[inline]
fn read_copy_value_fast(prefix_code: u32, buf: &mut u64, bits: &mut u32) -> u32 {
    if prefix_code < 4 {
        prefix_code + 1
    } else {
        let extra_bits = (prefix_code - 2) >> 1;
        let offset = (2 + (prefix_code & 1)) << extra_bits;
        let extra = (*buf & ((1u64 << extra_bits) - 1)) as u32;
        *buf >>= extra_bits;
        *bits -= extra_bits;
        offset + extra + 1
    }
}

#[inline]
pub(super) fn read_copy_value(prefix_code: u32, br: &mut BitReader<'_>) -> Result<u32, WebpError> {
    if prefix_code < 4 {
        Ok(prefix_code + 1)
    } else {
        let extra_bits = (prefix_code - 2) >> 1;
        let offset = (2 + (prefix_code & 1)) << extra_bits;
        Ok(offset + br.read_bits(extra_bits)? + 1)
    }
}

#[inline]
pub(super) fn plane_code_to_distance(width: usize, plane_code: u32) -> usize {
    if plane_code > 120 {
        (plane_code - 120) as usize
    } else {
        let (dx, dy) = DISTANCE_MAP[(plane_code - 1) as usize];
        let dist = (isize::from(dy)) * (width as isize) + isize::from(dx);
        if dist < 1 { 1 } else { dist as usize }
    }
}
