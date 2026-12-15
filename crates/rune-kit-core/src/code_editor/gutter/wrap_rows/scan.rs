//! Streaming SWAR line scanning, 96-bit content-verified superblock skip-scanning, and dirty
//! line-range extraction for incremental gutter wrap diffing.

use std::ops::Range;

use super::compact::{BlockLeafAcc, SUPERBLOCK_GROUPS, SuperblockDigest, fast_hash_bytes};

const LO_BYTES: u64 = 0x0101_0101_0101_0101;
const HI_BYTES: u64 = 0x8080_8080_8080_8080;
const NL_MASK: u64 = 0x0A0A_0A0A_0A0A_0A0A;

const SB_SECRET_0: u64 = 0x2D35_8DCC_AA6C_78A5;
const SB_SECRET_1: u64 = 0x8BB8_4B93_962E_ACC9;
const SB_SECRET_2: u64 = 0x4B33_A62E_D433_D4A3;
const SB_SECRET_3: u64 = 0xA076_1D64_78BD_642F;
const SB_SECRET_4: u64 = 0xE703_7ED1_A0B4_28DB;
const SB_SECRET_5: u64 = 0x8EBC_6AF0_9C88_C6E3;

/// Borrowed view of a cached Tier 2 document's block fingerprints and superblock digests used
/// during forward superblock skip-scanning.
#[derive(Clone, Copy)]
pub(super) struct SuperblockCandidate<'a> {
    pub(super) block_hashes: &'a [u64],
    pub(super) block_lens: &'a [u32],
    pub(super) superblocks: &'a [SuperblockDigest],
}

#[cfg(test)]
thread_local! {
    static SUPERBLOCK_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static SUPERBLOCK_PROBES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static SHIFTED_SUPERBLOCK_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
#[inline]
fn record_superblock_hit() {
    SUPERBLOCK_HITS.with(|c| c.set(c.get().saturating_add(1)));
}

#[cfg(not(test))]
#[inline]
fn record_superblock_hit() {}

#[cfg(test)]
#[inline]
fn record_superblock_probe() {
    SUPERBLOCK_PROBES.with(|c| c.set(c.get().saturating_add(1)));
}

#[cfg(not(test))]
#[inline]
fn record_superblock_probe() {}

#[cfg(test)]
#[inline]
fn record_shifted_superblock_hit() {
    SHIFTED_SUPERBLOCK_HITS.with(|c| c.set(c.get().saturating_add(1)));
}

#[cfg(not(test))]
#[inline]
fn record_shifted_superblock_hit() {}

#[cfg(test)]
pub(super) fn take_superblock_hits() -> usize {
    SUPERBLOCK_HITS.with(|c| c.replace(0))
}

#[cfg(test)]
pub(super) fn take_superblock_probes() -> usize {
    SUPERBLOCK_PROBES.with(|c| c.replace(0))
}

#[cfg(test)]
pub(super) fn take_shifted_superblock_hits() -> usize {
    SHIFTED_SUPERBLOCK_HITS.with(|c| c.replace(0))
}

#[inline]
fn read_u64_le(s: &[u8]) -> u64 {
    u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]])
}

#[inline]
fn sipround(s0: &mut u64, s1: &mut u64, s2: &mut u64, s3: &mut u64) {
    *s0 = s0.wrapping_add(*s1);
    *s1 = s1.rotate_left(13) ^ *s0;
    *s0 = s0.rotate_left(32);
    *s2 = s2.wrapping_add(*s3);
    *s3 = s3.rotate_left(16) ^ *s2;
    *s0 = s0.wrapping_add(*s3);
    *s3 = s3.rotate_left(21) ^ *s0;
    *s2 = s2.wrapping_add(*s1);
    *s1 = s1.rotate_left(17) ^ *s2;
    *s2 = s2.rotate_left(32);
}

/// Safe 4-lane 256-bit bijective + nonlinear 64x64->128-bit content digest with SipHash
/// finalization. Every input word has an isolated bijective addition lane so no zero factor
/// in `u128` multiplication can ever suppress an input byte.
#[inline]
pub(super) fn superblock_digest_bytes(bytes: &[u8]) -> (u64, u32) {
    let len = bytes.len() as u64;
    let mut s0 = SB_SECRET_0 ^ len;
    let mut s1 = SB_SECRET_1 ^ len.rotate_left(17);
    let mut s2 = SB_SECRET_2 ^ len.rotate_left(33);
    let mut s3 = SB_SECRET_3 ^ len.rotate_left(49);

    let mut chunks = bytes.chunks_exact(32);
    for c in &mut chunks {
        let w0 = read_u64_le(&c[0..8]);
        let w1 = read_u64_le(&c[8..16]);
        let w2 = read_u64_le(&c[16..24]);
        let w3 = read_u64_le(&c[24..32]);

        let p0 = u128::from(w0 ^ SB_SECRET_0).wrapping_mul(u128::from(w1 ^ s0));
        let p1 = u128::from(w2 ^ SB_SECRET_1).wrapping_mul(u128::from(w3 ^ s1));
        let m0 = (p0 as u64) ^ ((p0 >> 64) as u64);
        let m1 = (p1 as u64) ^ ((p1 >> 64) as u64);

        let prev2 = s2;
        let prev3 = s3;
        s0 = s0.rotate_left(13).wrapping_add(w2 ^ SB_SECRET_2).wrapping_add(m0) ^ prev3;
        s1 = s1.rotate_left(17).wrapping_add(w0 ^ SB_SECRET_3).wrapping_add(m1) ^ prev2;
        s2 = prev2.rotate_left(23).wrapping_add(w3 ^ SB_SECRET_4) ^ s0;
        s3 = prev3.rotate_left(29).wrapping_add(w1 ^ SB_SECRET_5) ^ s1;
    }

    let mut rem = chunks.remainder();
    while rem.len() >= 8 {
        let w = read_u64_le(&rem[0..8]);
        s3 ^= w;
        sipround(&mut s0, &mut s1, &mut s2, &mut s3);
        sipround(&mut s0, &mut s1, &mut s2, &mut s3);
        s0 ^= w;
        rem = &rem[8..];
    }
    let mut tail = [0u8; 8];
    tail[..rem.len()].copy_from_slice(rem);
    let last = u64::from_le_bytes(tail) ^ ((rem.len() as u64) << 56);
    s3 ^= last;
    sipround(&mut s0, &mut s1, &mut s2, &mut s3);
    sipround(&mut s0, &mut s1, &mut s2, &mut s3);
    s0 ^= last;

    s3 ^= len;
    for _ in 0..4 {
        sipround(&mut s0, &mut s1, &mut s2, &mut s3);
    }
    let lo = s0 ^ s1 ^ s2 ^ s3;

    s2 ^= 0xff;
    sipround(&mut s0, &mut s1, &mut s2, &mut s3);
    sipround(&mut s0, &mut s1, &mut s2, &mut s3);
    let hi_full = s0 ^ s1 ^ s2 ^ s3;
    let hi = (hi_full ^ (hi_full >> 32)) as u32;
    (lo, hi)
}

#[inline]
fn find_next_newline(bytes: &[u8], mut pos: usize) -> Option<usize> {
    let len = bytes.len();
    while pos + 8 <= len {
        let b = &bytes[pos..pos + 8];
        let word = u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
        let x = word ^ NL_MASK;
        let has_zero = x.wrapping_sub(LO_BYTES) & !x & HI_BYTES;
        if has_zero != 0 {
            return Some(pos + (has_zero.trailing_zeros() as usize >> 3));
        }
        pos += 8;
    }
    while pos < len {
        if bytes[pos] == b'\n' {
            return Some(pos);
        }
        pos += 1;
    }
    None
}

#[inline]
fn strip_line_ending(bytes: &[u8], start: usize, raw_end: usize) -> usize {
    let mut e = raw_end.max(start);
    if e > start && bytes[e - 1] == b'\n' {
        e -= 1;
        if e > start && bytes[e - 1] == b'\r' {
            e -= 1;
        }
    }
    e
}

/// Scans `display_text` into Tier 1 per-line `(hashes, lens)` and `ranges`.
/// Returns `false` if explicit `line_starts` land mid-UTF-8-codepoint.
pub(super) fn scan_per_line_into(
    display_text: &str,
    line_count: usize,
    line_starts: Option<&[usize]>,
    hashes: &mut Vec<u64>,
    lens: &mut Vec<u32>,
    ranges: &mut Vec<Range<usize>>,
) -> bool {
    let bytes = display_text.as_bytes();
    let len = bytes.len();
    hashes.clear();
    lens.clear();
    ranges.clear();
    hashes.reserve(line_count);
    lens.reserve(line_count);
    ranges.reserve(line_count);

    if let Some(starts) = line_starts {
        let base = starts[0];
        for i in 0..line_count {
            let s = starts[i].saturating_sub(base).min(len);
            let raw_e = if i + 1 < line_count { starts[i + 1].saturating_sub(base).min(len) } else { len };
            let e = strip_line_ending(bytes, s, raw_e);
            if !display_text.is_char_boundary(s) || !display_text.is_char_boundary(e) {
                return false;
            }
            hashes.push(fast_hash_bytes(&bytes[s..e]));
            lens.push((e - s).min(u32::MAX as usize) as u32);
            ranges.push(s..e);
        }
        return true;
    }

    let mut start = 0usize;
    while hashes.len() < line_count {
        if let Some(nl) = find_next_newline(bytes, start) {
            let e = if nl > start && bytes[nl - 1] == b'\r' { nl - 1 } else { nl };
            hashes.push(fast_hash_bytes(&bytes[start..e]));
            lens.push((e - start).min(u32::MAX as usize) as u32);
            ranges.push(start..e);
            start = nl + 1;
        } else {
            hashes.push(fast_hash_bytes(&bytes[start..len]));
            lens.push((len - start).min(u32::MAX as usize) as u32);
            ranges.push(start..len);
            break;
        }
    }
    let empty_hash = fast_hash_bytes(&[]);
    while hashes.len() < line_count {
        hashes.push(empty_hash);
        lens.push(0);
        ranges.push(len..len);
    }
    true
}

/// Streams `display_text` into Tier 2 block fingerprints using only `O(num_blocks)` scratch.
/// Returns `false` if explicit `line_starts` land mid-UTF-8-codepoint.
pub(super) fn scan_grouped_into(
    display_text: &str,
    line_count: usize,
    line_starts: Option<&[usize]>,
    block_lines: u32,
    block_hashes: &mut Vec<u64>,
    block_lens: &mut Vec<u32>,
    block_byte_starts: &mut Vec<usize>,
) -> bool {
    let bytes = display_text.as_bytes();
    let len = bytes.len();
    let bs = block_lines as usize;
    let num_blocks = line_count.div_ceil(bs);
    block_hashes.clear();
    block_lens.clear();
    block_byte_starts.clear();
    block_hashes.reserve(num_blocks);
    block_lens.reserve(num_blocks);
    block_byte_starts.reserve(num_blocks + 1);

    let mut acc = BlockLeafAcc::new();
    if let Some(starts) = line_starts {
        let base = starts[0];
        for b in 0..num_blocks {
            let lo = b * bs;
            let hi = (lo + bs).min(line_count);
            block_byte_starts.push(starts[lo].saturating_sub(base).min(len));
            for i in lo..hi {
                let s = starts[i].saturating_sub(base).min(len);
                let raw_e = if i + 1 < line_count { starts[i + 1].saturating_sub(base).min(len) } else { len };
                let e = strip_line_ending(bytes, s, raw_e);
                if !display_text.is_char_boundary(s) || !display_text.is_char_boundary(e) {
                    return false;
                }
                acc.push_line(fast_hash_bytes(&bytes[s..e]), (e - s).min(u32::MAX as usize) as u32);
            }
            let (bh, bl) = acc.finish();
            block_hashes.push(bh);
            block_lens.push(bl);
        }
        block_byte_starts.push(len);
        return true;
    }

    let empty_hash = fast_hash_bytes(&[]);
    let mut start = 0usize;
    let mut eof = false;
    let mut line_idx = 0usize;
    while line_idx < line_count {
        block_byte_starts.push(if eof { len } else { start });
        let hi = (line_idx + bs).min(line_count);
        while line_idx < hi {
            if eof {
                acc.push_line(empty_hash, 0);
            } else if let Some(nl) = find_next_newline(bytes, start) {
                let e = if nl > start && bytes[nl - 1] == b'\r' { nl - 1 } else { nl };
                acc.push_line(fast_hash_bytes(&bytes[start..e]), (e - start).min(u32::MAX as usize) as u32);
                start = nl + 1;
            } else {
                acc.push_line(fast_hash_bytes(&bytes[start..len]), (len - start).min(u32::MAX as usize) as u32);
                eof = true;
            }
            line_idx += 1;
        }
        let (bh, bl) = acc.finish();
        block_hashes.push(bh);
        block_lens.push(bl);
    }
    block_byte_starts.push(len);
    true
}

/// Attempts a 96-bit content-verified superblock hit at byte offset `cur` for `sb_idx`.
/// On hit, bulk-copies 16 canonical block fingerprints, reconstructs exact `block_byte_starts`
/// for uniform LF (`term = 1`) or uniform CRLF (`term = 2`), and returns the next byte offset.
fn try_superblock_hit(
    bytes: &[u8],
    cur: usize,
    bs: usize,
    sb_idx: usize,
    d: SuperblockDigest,
    cand: SuperblockCandidate<'_>,
    block_hashes: &mut Vec<u64>,
    block_lens: &mut Vec<u32>,
    block_byte_starts: &mut Vec<usize>,
    out_superblocks: &mut Vec<SuperblockDigest>,
) -> Option<usize> {
    let b = sb_idx * SUPERBLOCK_GROUPS;
    if b + SUPERBLOCK_GROUPS > cand.block_hashes.len() || b + SUPERBLOCK_GROUPS > cand.block_lens.len() {
        return None;
    }
    let raw = d.raw_len as usize;
    let end = cur.checked_add(raw)?;
    if end > bytes.len() || bytes[end - 1] != b'\n' {
        return None;
    }
    let n_lines = SUPERBLOCK_GROUPS * bs;
    let cand_lens = &cand.block_lens[b..b + SUPERBLOCK_GROUPS];
    let sum_content: usize = cand_lens.iter().map(|&l| l as usize).sum();
    let term = if raw == sum_content.saturating_add(n_lines) {
        1usize
    } else if raw == sum_content.saturating_add(n_lines.saturating_mul(2)) {
        2usize
    } else {
        return None;
    };
    if superblock_digest_bytes(&bytes[cur..end]) != (d.hash_lo, d.hash_hi) {
        return None;
    }
    block_hashes.extend_from_slice(&cand.block_hashes[b..b + SUPERBLOCK_GROUPS]);
    block_lens.extend_from_slice(cand_lens);
    let mut pos = cur;
    let block_term = bs * term;
    for &bl in cand_lens {
        block_byte_starts.push(pos);
        pos += bl as usize + block_term;
    }
    debug_assert_eq!(pos, end);
    out_superblocks.push(d);
    record_superblock_hit();
    Some(end)
}

/// Streams `display_text` into Tier 2 block fingerprints while recording 96-bit content-verified
/// superblock digests and skipping unchanged 16-block windows from `cand` with exponential probe
/// backoff (`1, 1, 1, 2, 4, 8...`, resetting to `1` on any hit).
pub(super) fn scan_grouped_with_superblocks(
    display_text: &str,
    line_count: usize,
    line_starts: Option<&[usize]>,
    block_lines: u32,
    cand: Option<SuperblockCandidate<'_>>,
    block_hashes: &mut Vec<u64>,
    block_lens: &mut Vec<u32>,
    block_byte_starts: &mut Vec<usize>,
    out_superblocks: &mut Vec<SuperblockDigest>,
) -> bool {
    out_superblocks.clear();
    if line_starts.is_some() {
        return scan_grouped_into(
            display_text, line_count, line_starts, block_lines, block_hashes, block_lens, block_byte_starts,
        );
    }

    let bytes = display_text.as_bytes();
    let len = bytes.len();
    let bs = block_lines as usize;
    let num_blocks = line_count.div_ceil(bs);
    let num_full_sbs = (line_count / bs) / SUPERBLOCK_GROUPS;
    let sb_lines = SUPERBLOCK_GROUPS * bs;

    block_hashes.clear();
    block_lens.clear();
    block_byte_starts.clear();
    block_hashes.reserve(num_blocks);
    block_lens.reserve(num_blocks);
    block_byte_starts.reserve(num_blocks + 1);
    out_superblocks.reserve(num_full_sbs);

    let mut acc = BlockLeafAcc::new();
    let empty_hash = fast_hash_bytes(&[]);
    let mut start = 0usize;
    let mut eof = false;
    let mut line_idx = 0usize;
    let mut miss_streak = 0u32;
    let mut next_probe_sb = 0usize;

    for sb_idx in 0..num_full_sbs {
        if !eof
            && let Some(c) = cand
            && sb_idx >= next_probe_sb
            && let Some(&d) = c.superblocks.get(sb_idx)
            && d.is_valid()
        {
            record_superblock_probe();
            if let Some(end) = try_superblock_hit(
                bytes, start, bs, sb_idx, d, c, block_hashes, block_lens, block_byte_starts, out_superblocks,
            ) {
                start = end;
                line_idx += sb_lines;
                miss_streak = 0;
                next_probe_sb = sb_idx + 1;
                continue;
            }
            miss_streak = miss_streak.saturating_add(1);
            let stride = if miss_streak <= 3 { 1usize } else { 1usize << (miss_streak - 3).min(20) };
            next_probe_sb = sb_idx.saturating_add(stride);
        }

        let sb_start = if eof { len } else { start };
        let was_eof = eof;
        let mut sum_content = 0usize;
        for _ in 0..SUPERBLOCK_GROUPS {
            block_byte_starts.push(if eof { len } else { start });
            let hi = line_idx + bs;
            while line_idx < hi {
                if eof {
                    acc.push_line(empty_hash, 0);
                } else if let Some(nl) = find_next_newline(bytes, start) {
                    let e = if nl > start && bytes[nl - 1] == b'\r' { nl - 1 } else { nl };
                    acc.push_line(fast_hash_bytes(&bytes[start..e]), (e - start).min(u32::MAX as usize) as u32);
                    start = nl + 1;
                } else {
                    acc.push_line(fast_hash_bytes(&bytes[start..len]), (len - start).min(u32::MAX as usize) as u32);
                    eof = true;
                }
                line_idx += 1;
            }
            let (bh, bl) = acc.finish();
            block_hashes.push(bh);
            block_lens.push(bl);
            sum_content = sum_content.saturating_add(bl as usize);
        }

        let digest = if !was_eof && !eof {
            let sb_end = start;
            let raw_len = sb_end - sb_start;
            let uniform_ending = raw_len == sum_content.saturating_add(sb_lines)
                || raw_len == sum_content.saturating_add(sb_lines.saturating_mul(2));
            if uniform_ending
                && let Ok(raw_u32) = u32::try_from(raw_len)
                && raw_u32 > 0
            {
                let (hash_lo, hash_hi) = superblock_digest_bytes(&bytes[sb_start..sb_end]);
                SuperblockDigest { hash_lo, hash_hi, raw_len: raw_u32 }
            } else {
                SuperblockDigest::INELIGIBLE
            }
        } else {
            SuperblockDigest::INELIGIBLE
        };
        out_superblocks.push(digest);
    }

    while line_idx < line_count {
        block_byte_starts.push(if eof { len } else { start });
        let hi = (line_idx + bs).min(line_count);
        while line_idx < hi {
            if eof {
                acc.push_line(empty_hash, 0);
            } else if let Some(nl) = find_next_newline(bytes, start) {
                let e = if nl > start && bytes[nl - 1] == b'\r' { nl - 1 } else { nl };
                acc.push_line(fast_hash_bytes(&bytes[start..e]), (e - start).min(u32::MAX as usize) as u32);
                start = nl + 1;
            } else {
                acc.push_line(fast_hash_bytes(&bytes[start..len]), (len - start).min(u32::MAX as usize) as u32);
                eof = true;
            }
            line_idx += 1;
        }
        let (bh, bl) = acc.finish();
        block_hashes.push(bh);
        block_lens.push(bl);
    }
    block_byte_starts.push(len);
    true
}

/// Locates the starting byte offset of logical line `target` using `block_byte_starts`.
fn locate_line_byte_start(
    bytes: &[u8],
    line_count: usize,
    line_starts: Option<&[usize]>,
    block_byte_starts: &[usize],
    block_lines: u32,
    target: usize,
) -> Option<usize> {
    let len = bytes.len();
    if let Some(starts) = line_starts {
        let base = starts[0];
        return Some(if target < line_count { starts[target].saturating_sub(base).min(len) } else { len });
    }
    let bs = block_lines as usize;
    let b = target / bs;
    let rem = target % bs;
    let mut pos = *block_byte_starts.get(b)?;
    for _ in 0..rem {
        if let Some(nl) = find_next_newline(bytes, pos) {
            pos = nl + 1;
        } else {
            return None;
        }
    }
    Some(pos)
}

/// Returns `nl + 1` (the byte immediately following the `\n` terminator of real logical line
/// `target`), or `None` if `target` is EOF-terminated or EOF-padded.
fn locate_line_byte_end_nl(
    bytes: &[u8],
    line_count: usize,
    block_byte_starts: &[usize],
    block_lines: u32,
    target: usize,
) -> Option<usize> {
    let start = locate_line_byte_start(bytes, line_count, None, block_byte_starts, block_lines, target)?;
    find_next_newline(bytes, start).map(|nl| nl + 1)
}

/// Computes the canonical 32-line-leaf block fingerprint of logical lines `[lo..hi)`.
pub(super) fn hash_line_span_direct(
    bytes: &[u8],
    line_count: usize,
    line_starts: Option<&[usize]>,
    block_byte_starts: &[usize],
    block_lines: u32,
    lo: usize,
    hi: usize,
) -> (u64, u32) {
    let len = bytes.len();
    let mut acc = BlockLeafAcc::new();
    if let Some(starts) = line_starts {
        let base = starts[0];
        for i in lo..hi {
            let s = starts[i].saturating_sub(base).min(len);
            let raw_e = if i + 1 < line_count { starts[i + 1].saturating_sub(base).min(len) } else { len };
            let e = strip_line_ending(bytes, s, raw_e);
            acc.push_line(fast_hash_bytes(&bytes[s..e]), (e - s).min(u32::MAX as usize) as u32);
        }
        return acc.finish();
    }

    let empty_hash = fast_hash_bytes(&[]);
    let Some(mut pos) = locate_line_byte_start(bytes, line_count, None, block_byte_starts, block_lines, lo) else {
        for _ in lo..hi { acc.push_line(empty_hash, 0); }
        return acc.finish();
    };
    let mut eof = false;
    for _ in lo..hi {
        if eof {
            acc.push_line(empty_hash, 0);
        } else if let Some(nl) = find_next_newline(bytes, pos) {
            let e = if nl > pos && bytes[nl - 1] == b'\r' { nl - 1 } else { nl };
            acc.push_line(fast_hash_bytes(&bytes[pos..e]), (e - pos).min(u32::MAX as usize) as u32);
            pos = nl + 1;
        } else {
            acc.push_line(fast_hash_bytes(&bytes[pos..len]), (len - pos).min(u32::MAX as usize) as u32);
            eof = true;
        }
    }
    acc.finish()
}

/// Extracts byte ranges for only the dirty logical lines `[lo..hi)` using `block_byte_starts`.
pub(super) fn extract_line_ranges_into(
    bytes: &[u8],
    line_count: usize,
    line_starts: Option<&[usize]>,
    block_byte_starts: &[usize],
    block_lines: u32,
    lo: usize,
    hi: usize,
    out: &mut Vec<Range<usize>>,
) {
    out.clear();
    let count = hi.saturating_sub(lo);
    if count == 0 {
        return;
    }
    out.reserve(count);
    let len = bytes.len();
    if let Some(starts) = line_starts {
        let base = starts[0];
        for i in lo..hi {
            let s = starts[i].saturating_sub(base).min(len);
            let raw_e = if i + 1 < line_count { starts[i + 1].saturating_sub(base).min(len) } else { len };
            out.push(s..strip_line_ending(bytes, s, raw_e));
        }
        return;
    }

    let Some(mut pos) = locate_line_byte_start(bytes, line_count, None, block_byte_starts, block_lines, lo) else {
        out.resize(count, len..len);
        return;
    };
    let mut eof = false;
    for _ in lo..hi {
        if eof {
            out.push(len..len);
        } else if let Some(nl) = find_next_newline(bytes, pos) {
            let e = if nl > pos && bytes[nl - 1] == b'\r' { nl - 1 } else { nl };
            out.push(pos..e);
            pos = nl + 1;
        } else {
            out.push(pos..len);
            eof = true;
        }
    }
}

/// Backward superblock-accelerated suffix matcher for line-count-changing Tier 2 edits when
/// `line_starts.is_none()` and `delta % block_lines != 0`.
///
/// Verifies the `<= 16` trailing tail blocks via [`hash_line_span_direct`], then jumps backward
/// across full old superblocks in O(1) offset steps verified by 96-bit content digest, falling
/// back to per-block [`hash_line_span_direct`] only inside the single dirty (or ineligible)
/// superblock.
pub(super) fn match_grouped_shifted_suffix(
    old_n: usize,
    oh: &[u64],
    ol: &[u32],
    old_sbs: &[SuperblockDigest],
    new_n: usize,
    block_lines: u32,
    bytes: &[u8],
    block_byte_starts: &[usize],
    prefix: usize,
) -> usize {
    let bs = block_lines as usize;
    let delta = new_n as isize - old_n as isize;
    let num_old_sbs = old_sbs.len().min((old_n / bs) / SUPERBLOCK_GROUPS);
    let tail_start_block = num_old_sbs * SUPERBLOCK_GROUPS;
    let mut suffix = 0usize;

    // 1. Verify the <= 16 trailing tail blocks after the last full old superblock.
    for b in (tail_start_block..oh.len()).rev() {
        let (s, e) = (b * bs, ((b + 1) * bs).min(old_n));
        if s < prefix {
            return suffix;
        }
        let s_new_i = s as isize + delta;
        if s_new_i < prefix as isize {
            return suffix;
        }
        let (s_new, e_new) = (s_new_i as usize, (e as isize + delta) as usize);
        let (sh, sl) = hash_line_span_direct(bytes, new_n, None, block_byte_starts, block_lines, s_new, e_new);
        if oh[b] != sh || ol[b] != sl {
            return suffix;
        }
        suffix += e - s;
    }

    if num_old_sbs == 0 {
        return suffix;
    }

    let tail_new_line_i = (tail_start_block * bs) as isize + delta;
    if tail_new_line_i <= prefix as isize {
        return suffix;
    }
    let mut cur_new_byte = locate_line_byte_end_nl(
        bytes,
        new_n,
        block_byte_starts,
        block_lines,
        (tail_new_line_i - 1) as usize,
    );

    // 2. Step backward across full old superblocks in O(1) offset jumps.
    let sb_lines = SUPERBLOCK_GROUPS * bs;
    for sb_idx in (0..num_old_sbs).rev() {
        let b_lo = sb_idx * SUPERBLOCK_GROUPS;
        let b_hi = b_lo + SUPERBLOCK_GROUPS;
        let sb_old_start = b_lo * bs;
        let sb_new_start_i = sb_old_start as isize + delta;
        let d = old_sbs[sb_idx];

        if sb_old_start >= prefix
            && sb_new_start_i >= prefix as isize
            && d.is_valid()
            && let Some(end_byte) = cur_new_byte
        {
            let raw = d.raw_len as usize;
            if end_byte >= raw && bytes[end_byte - 1] == b'\n' {
                let cand_start = end_byte - raw;
                if (cand_start == 0 || bytes[cand_start - 1] == b'\n')
                    && superblock_digest_bytes(&bytes[cand_start..end_byte]) == (d.hash_lo, d.hash_hi)
                {
                    suffix += sb_lines;
                    cur_new_byte = Some(cand_start);
                    record_shifted_superblock_hit();
                    continue;
                }
            }
        }

        // Fall back to per-block verification only inside this dirty/ineligible/straddling superblock.
        let mut matched_all = true;
        for b in (b_lo..b_hi).rev() {
            let (s, e) = (b * bs, (b + 1) * bs);
            if s < prefix {
                matched_all = false;
                break;
            }
            let s_new_i = s as isize + delta;
            if s_new_i < prefix as isize {
                matched_all = false;
                break;
            }
            let (s_new, e_new) = (s_new_i as usize, (e as isize + delta) as usize);
            let (sh, sl) = hash_line_span_direct(bytes, new_n, None, block_byte_starts, block_lines, s_new, e_new);
            if oh[b] != sh || ol[b] != sl {
                matched_all = false;
                break;
            }
            suffix += e - s;
        }
        if !matched_all {
            break;
        }
        cur_new_byte = if sb_new_start_i > 0 {
            locate_line_byte_end_nl(bytes, new_n, block_byte_starts, block_lines, (sb_new_start_i - 1) as usize)
        } else {
            Some(0)
        };
    }
    suffix
}
