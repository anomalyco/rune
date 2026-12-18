#![forbid(unsafe_code)]
//! Bounded-memory LZ77 backward-reference + 2D distance map + color-cache tokenizer for VP8L
//! (RFC 9649 Section 3.4.1).

use crate::ImageError;

use super::huffman::{BitWriter, PrefixCode};

const NUM_LITERAL_CODES: usize = 256;
const NUM_LENGTH_CODES: usize = 24;
const NUM_DIST_CODES: usize = 40;
const COLOR_CACHE_HASH_MUL: u32 = 0x1e35_a7bd;

/// Maximum VP8L backward-reference copy length (RFC 9649 Section 3.4.1: prefix code 23).
const MAX_MATCH_LEN: usize = 4096;
/// Fixed hash-chain table size (128 KiB).
const HASH_BITS: u32 = 15;
const HASH_SIZE: usize = 1 << HASH_BITS;
const HASH_MASK: usize = HASH_SIZE - 1;
/// Fixed LZ77 sliding window (32,768 pixels = 128 KiB `prev` ring buffer).
const WINDOW_SIZE: usize = 1 << 15;
const WINDOW_MASK: usize = WINDOW_SIZE - 1;
/// Maximum hash-chain candidates examined per pixel (bounds worst-case runtime to O(N)).
const MAX_CHAIN_STEPS: usize = 16;
/// Sentinel value for empty hash-chain links.
const NO_POS: u32 = u32::MAX;

/// Token tag bits for the compact `u32` token stream:
/// - `bit 31 == 1`: backward reference (`bits 19..31 = len - 1`, `bits 0..19 = plane_code - 1`).
/// - `bit 31 == 0, bit 30 == 1`: color-cache hit (`bits 0..11 = cache_key`).
/// - `bits 30..32 == 00`: run of `bits 0..30` consecutive literal pixels from `pixels[pos..]`.
const TAG_COPY: u32 = 0x8000_0000;
const TAG_CACHE: u32 = 0x4000_0000;
const MAX_LITERAL_RUN: u32 = 0x3fff_ffff;
const MAX_PLANE_CODE: u32 = 1 << 19;

/// RFC 9649 Section 3.4.1 2D backward-reference distance map (`(dx, dy)` offsets).
const DISTANCE_MAP: [(i8, i8); 120] = [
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

/// Compile-time inverse lookup table: `INV_DIST_MAP[dy * 16 + (dx + 7)] = plane_code (1..=120)`.
const INV_DIST_MAP: [u8; 8 * 16] = {
    let mut table = [0u8; 8 * 16];
    let mut i = 0usize;
    while i < DISTANCE_MAP.len() {
        let (dx, dy) = DISTANCE_MAP[i];
        let idx = (dy as usize) * 16 + ((dx as isize + 7) as usize);
        table[idx] = (i + 1) as u8;
        i += 1;
    }
    table
};

/// Encodes a copy length or plane code `val >= 1` into `(prefix_code, extra_bits, extra_val)`
/// (exact inverse of RFC 9649 Section 3.4.1 `read_copy_value`).
#[inline]
pub(super) const fn encode_copy_value(val: u32) -> (u32, u32, u32) {
    if val <= 4 {
        (val - 1, 0, 0)
    } else {
        let v = val - 1;
        let highest_bit = 31 - v.leading_zeros();
        let second_bit = (v >> (highest_bit - 1)) & 1;
        let extra_bits = highest_bit - 1;
        let prefix_code = 2 * highest_bit + second_bit;
        let extra_val = v & ((1u32 << extra_bits) - 1);
        (prefix_code, extra_bits, extra_val)
    }
}

/// Maps a linear pixel distance `dist >= 1` to its most compact VP8L `plane_code`.
#[inline]
pub(super) fn distance_to_plane_code(width: usize, dist: usize) -> u32 {
    if width >= 16 {
        let shifted = dist + 7;
        let dy = shifted / width;
        if dy <= 7 {
            let rem = shifted - dy * width;
            if rem < 16 {
                let code = INV_DIST_MAP[dy * 16 + rem];
                if code != 0 {
                    return u32::from(code);
                }
            }
        }
    } else if dist <= 7 * width + 8 {
        let target = dist as isize;
        let w = width as isize;
        for (i, &(dx, dy)) in DISTANCE_MAP.iter().enumerate() {
            if isize::from(dy) * w + isize::from(dx) == target {
                return (i + 1) as u32;
            }
        }
    }
    (dist + 120) as u32
}

#[inline]
const fn hash_argb(argb: u32, cache_bits: u32) -> usize {
    (argb.wrapping_mul(COLOR_CACHE_HASH_MUL) >> (32 - cache_bits)) as usize
}

#[inline]
const fn hash_pair(a: u32, b: u32) -> usize {
    let mixed = a.wrapping_mul(0x1e35_a7bd) ^ b.wrapping_mul(0x9e37_79b1);
    ((mixed ^ (mixed >> 16)) as usize) & HASH_MASK
}

#[inline]
fn push_token(tokens: &mut Vec<u32>, tok: u32) -> Result<(), ImageError> {
    if tokens.len() == tokens.capacity() {
        let grow = tokens.len().clamp(256, 65_536);
        tokens
            .try_reserve(grow)
            .map_err(|_| ImageError("WebP image exceeds available memory".into()))?;
    }
    tokens.push(tok);
    Ok(())
}

/// Tokenized VP8L image stream ready for Huffman construction and bitstream emission.
pub(super) struct EncodedStream {
    pub(super) cache_bits: u32,
    pub(super) tokens: Vec<u32>,
    pub(super) green: PrefixCode,
    pub(super) red: PrefixCode,
    pub(super) blue: PrefixCode,
    pub(super) alpha: PrefixCode,
    pub(super) dist: PrefixCode,
    /// Exact number of payload bits for stream header + all symbols + all extra bits.
    pub(super) total_bits: usize,
}

impl EncodedStream {
    /// Builds a compressed VP8L stream for `pixels` (`width * height` `0xAARRGGBB` words).
    ///
    /// `allow_meta_bit` is `true` for the top-level image stream and `false` for transform
    /// subimages (Predictor mode grid, ColorIndexing palette).
    pub(super) fn build(
        width: u32,
        pixels: &[u32],
        allow_meta_bit: bool,
        use_lz77: bool,
        cache_bits: u32,
        min_match_len: usize,
    ) -> Result<Self, ImageError> {
        let cache_size = if cache_bits > 0 { 1usize << cache_bits } else { 0 };
        let green_alphabet = NUM_LITERAL_CODES + NUM_LENGTH_CODES + cache_size;

        let mut green_counts = vec![0u32; green_alphabet];
        let mut red_counts = [0u32; NUM_LITERAL_CODES];
        let mut blue_counts = [0u32; NUM_LITERAL_CODES];
        let mut alpha_counts = [0u32; NUM_LITERAL_CODES];
        let mut dist_counts = [0u32; NUM_DIST_CODES];

        let mut tokens = Vec::new();
        let mut extra_bits_total = 0usize;

        if !use_lz77 || pixels.len() < 4 {
            // Direct literal-only stream (used for tiny transform subimages like palettes).
            if !pixels.is_empty() {
                let mut rem = pixels.len();
                while rem > 0 {
                    let take = rem.min(MAX_LITERAL_RUN as usize);
                    push_token(&mut tokens, take as u32)?;
                    rem -= take;
                }
                for &argb in pixels {
                    count_literal(
                        argb,
                        &mut green_counts,
                        &mut red_counts,
                        &mut blue_counts,
                        &mut alpha_counts,
                    );
                }
            }
        } else {
            extra_bits_total = tokenize_lz77(
                width as usize,
                pixels,
                cache_bits,
                min_match_len,
                &mut tokens,
                &mut green_counts,
                &mut red_counts,
                &mut blue_counts,
                &mut alpha_counts,
                &mut dist_counts,
            )?;
        }

        let green = PrefixCode::from_counts(&green_counts)?;
        let red = PrefixCode::from_counts(&red_counts)?;
        let blue = PrefixCode::from_counts(&blue_counts)?;
        let alpha = PrefixCode::from_counts(&alpha_counts)?;
        let dist = PrefixCode::from_counts(&dist_counts)?;

        let mut total_bits = if cache_bits > 0 { 5 } else { 1 };
        if allow_meta_bit {
            total_bits += 1;
        }
        total_bits += green.header_bits(green_alphabet)?;
        total_bits += red.header_bits(NUM_LITERAL_CODES)?;
        total_bits += blue.header_bits(NUM_LITERAL_CODES)?;
        total_bits += alpha.header_bits(NUM_LITERAL_CODES)?;
        total_bits += dist.header_bits(NUM_DIST_CODES)?;
        total_bits += green.data_bits(&green_counts);
        total_bits += red.data_bits(&red_counts);
        total_bits += blue.data_bits(&blue_counts);
        total_bits += alpha.data_bits(&alpha_counts);
        total_bits += dist.data_bits(&dist_counts);
        total_bits += extra_bits_total;

        Ok(Self { cache_bits, tokens, green, red, blue, alpha, dist, total_bits })
    }

    /// Writes the stream header and all encoded tokens into `bw`.
    pub(super) fn write(
        &self,
        bw: &mut BitWriter<'_>,
        pixels: &[u32],
        allow_meta_bit: bool,
    ) -> Result<(), ImageError> {
        let cache_size = if self.cache_bits > 0 { 1usize << self.cache_bits } else { 0 };
        let green_alphabet = NUM_LITERAL_CODES + NUM_LENGTH_CODES + cache_size;

        if self.cache_bits > 0 {
            bw.write_bits(1, 1);
            bw.write_bits(self.cache_bits, 4);
        } else {
            bw.write_bits(0, 1);
        }
        if allow_meta_bit {
            bw.write_bits(0, 1); // single prefix-code group
        }

        self.green.write_header(bw, green_alphabet)?;
        self.red.write_header(bw, NUM_LITERAL_CODES)?;
        self.blue.write_header(bw, NUM_LITERAL_CODES)?;
        self.alpha.write_header(bw, NUM_LITERAL_CODES)?;
        self.dist.write_header(bw, NUM_DIST_CODES)?;

        let mut pos = 0usize;
        for &tok in &self.tokens {
            if (tok & TAG_COPY) != 0 {
                let len = ((tok >> 19) & 0xfff) + 1;
                let plane_code = (tok & 0x7_ffff) + 1;
                let (len_pc, len_eb, len_ev) = encode_copy_value(len);
                let (dist_pc, dist_eb, dist_ev) = encode_copy_value(plane_code);
                self.green.write_symbol(bw, (NUM_LITERAL_CODES as u32 + len_pc) as u16);
                if len_eb > 0 {
                    bw.write_bits(len_ev, len_eb);
                }
                self.dist.write_symbol(bw, dist_pc as u16);
                if dist_eb > 0 {
                    bw.write_bits(dist_ev, dist_eb);
                }
                pos += len as usize;
            } else if (tok & TAG_CACHE) != 0 {
                let key = (tok & 0x7ff) as u16;
                self.green
                    .write_symbol(bw, (NUM_LITERAL_CODES + NUM_LENGTH_CODES) as u16 + key);
                pos += 1;
            } else {
                let count = tok as usize;
                for &argb in &pixels[pos..pos + count] {
                    let g = ((argb >> 8) & 0xff) as u16;
                    let r = ((argb >> 16) & 0xff) as u16;
                    let b = (argb & 0xff) as u16;
                    let a = ((argb >> 24) & 0xff) as u16;
                    self.green.write_symbol(bw, g);
                    self.red.write_symbol(bw, r);
                    self.blue.write_symbol(bw, b);
                    self.alpha.write_symbol(bw, a);
                }
                pos += count;
            }
        }
        debug_assert_eq!(pos, pixels.len());
        Ok(())
    }
}

#[inline]
fn count_literal(
    argb: u32,
    green_counts: &mut [u32],
    red_counts: &mut [u32; 256],
    blue_counts: &mut [u32; 256],
    alpha_counts: &mut [u32; 256],
) {
    green_counts[((argb >> 8) & 0xff) as usize] += 1;
    red_counts[((argb >> 16) & 0xff) as usize] += 1;
    blue_counts[(argb & 0xff) as usize] += 1;
    alpha_counts[((argb >> 24) & 0xff) as usize] += 1;
}

/// Finds the best LZ77 backward match at `pos` within `WINDOW_SIZE`.
#[inline]
fn find_best_match(
    pixels: &[u32],
    width: usize,
    pos: usize,
    head: &[u32],
    prev: &[u32],
) -> (usize, usize) {
    let n = pixels.len();
    let max_len = (n - pos).min(MAX_MATCH_LEN);
    if max_len < 2 {
        return (0, 0);
    }

    let mut best_len = 0usize;
    let mut best_dist = 0usize;
    let first = pixels[pos];

    // Fast path 1: RLE repeat of immediately preceding pixel (dist == 1).
    if pos >= 1 && pixels[pos - 1] == first {
        let mut l = 1usize;
        while l < max_len && pixels[pos + l] == first {
            l += 1;
        }
        best_len = l;
        best_dist = 1;
        if best_len == max_len {
            return (best_len, best_dist);
        }
    }

    // Fast path 2: pixel directly above (dist == width, plane_code == 1 -> 0 extra bits).
    if width > 1 && pos >= width && pixels[pos - width] == first {
        let src = pos - width;
        let mut l = 1usize;
        while l < max_len && pixels[src + l] == pixels[pos + l] {
            l += 1;
        }
        if l > best_len {
            best_len = l;
            best_dist = width;
            if best_len == max_len {
                return (best_len, best_dist);
            }
        }
    }

    // Hash-chain search keyed on the 2-pixel pair `(pixels[pos], pixels[pos + 1])`.
    let second = pixels[pos + 1];
    let mut cand = head[hash_pair(first, second)];
    let mut steps = 0usize;
    let min_pos = pos.saturating_sub(WINDOW_SIZE);

    while cand != NO_POS && steps < MAX_CHAIN_STEPS {
        let c = cand as usize;
        if c < min_pos || c >= pos {
            break;
        }
        if pixels[c] == first && pixels[c + 1] == second {
            // Quick rejection on the byte that must beat `best_len`.
            if best_len < 2 || (best_len < max_len && pixels[c + best_len] == pixels[pos + best_len])
            {
                let mut l = 2usize;
                while l < max_len && pixels[c + l] == pixels[pos + l] {
                    l += 1;
                }
                let dist = pos - c;
                // Prefer strictly longer matches, or equal-length matches that are closer.
                if l > best_len || (l == best_len && dist < best_dist) {
                    best_len = l;
                    best_dist = dist;
                    if best_len == max_len {
                        break;
                    }
                }
            }
        }
        let next = prev[c & WINDOW_MASK];
        if next >= cand {
            break;
        }
        cand = next;
        steps += 1;
    }

    (best_len, best_dist)
}

#[inline]
fn insert_hash(pixels: &[u32], pos: usize, head: &mut [u32], prev: &mut [u32]) {
    if pos + 1 < pixels.len() {
        let h = hash_pair(pixels[pos], pixels[pos + 1]);
        prev[pos & WINDOW_MASK] = head[h];
        head[h] = pos as u32;
    }
}

#[inline]
fn match_acceptable(len: usize, plane_code: u32, min_match_len: usize) -> bool {
    if len < 2 || plane_code > MAX_PLANE_CODE {
        return false;
    }
    if len >= min_match_len {
        return true;
    }
    // Length-2 matches are still worthwhile when they hit the compact 2D distance map.
    plane_code <= 120
}

#[allow(clippy::too_many_arguments)]
fn tokenize_lz77(
    width: usize,
    pixels: &[u32],
    cache_bits: u32,
    min_match_len: usize,
    tokens: &mut Vec<u32>,
    green_counts: &mut [u32],
    red_counts: &mut [u32; 256],
    blue_counts: &mut [u32; 256],
    alpha_counts: &mut [u32; 256],
    dist_counts: &mut [u32; 40],
) -> Result<usize, ImageError> {
    let mut head = Vec::new();
    head.try_reserve_exact(HASH_SIZE)
        .map_err(|_| ImageError("WebP image exceeds available memory".into()))?;
    head.resize(HASH_SIZE, NO_POS);

    let mut prev = Vec::new();
    prev.try_reserve_exact(WINDOW_SIZE)
        .map_err(|_| ImageError("WebP image exceeds available memory".into()))?;
    prev.resize(WINDOW_SIZE, NO_POS);

    let cache_size = if cache_bits > 0 { 1usize << cache_bits } else { 0 };
    let mut cache = vec![0u32; cache_size];
    let mut cache_valid = [0u64; 32]; // up to 2048 entries

    let mut extra_bits_total = 0usize;
    let mut literal_run = 0u32;
    let mut pos = 0usize;
    let n = pixels.len();

    let flush_literals = |tokens: &mut Vec<u32>, run: &mut u32| -> Result<(), ImageError> {
        if *run > 0 {
            push_token(tokens, *run)?;
            *run = 0;
        }
        Ok(())
    };

    while pos < n {
        let (mut best_len, mut best_dist) = find_best_match(pixels, width, pos, &head, &prev);
        let mut plane_code = if best_len >= 2 {
            distance_to_plane_code(width, best_dist)
        } else {
            0
        };

        // 1-pixel lazy lookahead: if the next pixel yields a strictly better match, emit `pos`
        // as a literal/cache hit and take the longer match at `pos + 1`.
        if match_acceptable(best_len, plane_code, min_match_len) && best_len < 64 && pos + 1 < n {
            insert_hash(pixels, pos, &mut head, &mut prev);
            let (next_len, next_dist) = find_best_match(pixels, width, pos + 1, &head, &prev);
            let next_pc = if next_len >= 2 {
                distance_to_plane_code(width, next_dist)
            } else {
                0
            };
            if next_len > best_len + 1 && match_acceptable(next_len, next_pc, min_match_len) {
                emit_single_pixel(
                    pixels[pos],
                    cache_bits,
                    &mut cache,
                    &mut cache_valid,
                    tokens,
                    &mut literal_run,
                    green_counts,
                    red_counts,
                    blue_counts,
                    alpha_counts,
                )?;
                pos += 1;
                best_len = next_len;
                best_dist = next_dist;
                plane_code = next_pc;
            }
        } else {
            insert_hash(pixels, pos, &mut head, &mut prev);
        }

        if match_acceptable(best_len, plane_code, min_match_len) {
            flush_literals(tokens, &mut literal_run)?;
            let tok = TAG_COPY | (((best_len as u32) - 1) << 19) | (plane_code - 1);
            push_token(tokens, tok)?;

            let (len_pc, len_eb, _) = encode_copy_value(best_len as u32);
            let (dist_pc, dist_eb, _) = encode_copy_value(plane_code);
            green_counts[NUM_LITERAL_CODES + len_pc as usize] += 1;
            dist_counts[dist_pc as usize] += 1;
            extra_bits_total += (len_eb + dist_eb) as usize;

            // Update color cache for every copied pixel (RFC 9649 Section 3.4.1).
            if cache_bits > 0 {
                for &argb in &pixels[pos..pos + best_len] {
                    let key = hash_argb(argb, cache_bits);
                    cache[key] = argb;
                    cache_valid[key >> 6] |= 1u64 << (key & 63);
                }
            }

            // Keep hash chains fresh without scanning entire massive flat runs.
            if best_len <= 32 {
                for p in (pos + 1)..(pos + best_len) {
                    insert_hash(pixels, p, &mut head, &mut prev);
                }
            } else {
                for p in (pos + 1)..(pos + 8) {
                    insert_hash(pixels, p, &mut head, &mut prev);
                }
                for p in (pos + best_len - 4)..(pos + best_len) {
                    insert_hash(pixels, p, &mut head, &mut prev);
                }
            }
            let _ = best_dist;
            pos += best_len;
        } else {
            emit_single_pixel(
                pixels[pos],
                cache_bits,
                &mut cache,
                &mut cache_valid,
                tokens,
                &mut literal_run,
                green_counts,
                red_counts,
                blue_counts,
                alpha_counts,
            )?;
            pos += 1;
        }
    }

    flush_literals(tokens, &mut literal_run)?;
    Ok(extra_bits_total)
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn emit_single_pixel(
    argb: u32,
    cache_bits: u32,
    cache: &mut [u32],
    cache_valid: &mut [u64; 32],
    tokens: &mut Vec<u32>,
    literal_run: &mut u32,
    green_counts: &mut [u32],
    red_counts: &mut [u32; 256],
    blue_counts: &mut [u32; 256],
    alpha_counts: &mut [u32; 256],
) -> Result<(), ImageError> {
    if cache_bits > 0 {
        let key = hash_argb(argb, cache_bits);
        let valid = ((cache_valid[key >> 6] >> (key & 63)) & 1) != 0;
        if valid && cache[key] == argb {
            if *literal_run > 0 {
                push_token(tokens, *literal_run)?;
                *literal_run = 0;
            }
            push_token(tokens, TAG_CACHE | (key as u32))?;
            green_counts[NUM_LITERAL_CODES + NUM_LENGTH_CODES + key] += 1;
            return Ok(());
        }
        cache[key] = argb;
        cache_valid[key >> 6] |= 1u64 << (key & 63);
    }

    if *literal_run == MAX_LITERAL_RUN {
        push_token(tokens, *literal_run)?;
        *literal_run = 0;
    }
    *literal_run += 1;
    count_literal(argb, green_counts, red_counts, blue_counts, alpha_counts);
    Ok(())
}
