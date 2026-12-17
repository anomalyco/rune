//! Safe SWAR `u64` word-at-a-time byte and substring search.
//!
//! Forward searches load 8-byte chunks with `u64::from_le_bytes` and locate the
//! lowest set byte lane via `trailing_zeros`. Reverse searches load with
//! `u64::from_be_bytes` so the rightmost byte sits in the least-significant
//! lane, preventing Mycroft's borrow propagation from creating false positives
//! above an earlier matching byte.

const LO_U64: u64 = 0x0101_0101_0101_0101;
const HI_U64: u64 = 0x8080_8080_8080_8080;

#[inline]
const fn splat(byte: u8) -> u64 {
    LO_U64.wrapping_mul(byte as u64)
}

/// Sets the high bit (`0x80`) of the lowest zero byte lane in `x` (Mycroft's
/// test). Higher lanes may carry false-positive `0x80` bits when a lower lane
/// is `0x00` and the lane above it is `0x01`, so callers must extract only the
/// least-significant set bit via `trailing_zeros`.
#[inline]
const fn has_zero_byte(x: u64) -> u64 {
    x.wrapping_sub(LO_U64) & !x & HI_U64
}

/// Returns the index of the first occurrence of `needle` in `haystack`.
#[inline]
#[must_use]
pub fn memchr(needle: u8, haystack: &[u8]) -> Option<usize> {
    let chunks = haystack.chunks_exact(8);
    let tail = chunks.remainder();
    let m1 = splat(needle);
    let mut offset = 0;

    for chunk in chunks {
        let word = u64::from_le_bytes(chunk.try_into().unwrap());
        let mask = has_zero_byte(word ^ m1);
        if mask != 0 {
            return Some(offset + (mask.trailing_zeros() >> 3) as usize);
        }
        offset += 8;
    }

    tail.iter().position(|&b| b == needle).map(|i| offset + i)
}

/// Returns the index of the first occurrence of either `needle1` or `needle2`
/// in `haystack`.
#[inline]
#[must_use]
pub fn memchr2(needle1: u8, needle2: u8, haystack: &[u8]) -> Option<usize> {
    let chunks = haystack.chunks_exact(8);
    let tail = chunks.remainder();
    let m1 = splat(needle1);
    let m2 = splat(needle2);
    let mut offset = 0;

    for chunk in chunks {
        let word = u64::from_le_bytes(chunk.try_into().unwrap());
        let mask = has_zero_byte(word ^ m1) | has_zero_byte(word ^ m2);
        if mask != 0 {
            return Some(offset + (mask.trailing_zeros() >> 3) as usize);
        }
        offset += 8;
    }

    tail.iter()
        .position(|&b| b == needle1 || b == needle2)
        .map(|i| offset + i)
}

/// Returns the index of the first occurrence of `needle1`, `needle2`, or
/// `needle3` in `haystack`.
#[inline]
#[must_use]
pub fn memchr3(needle1: u8, needle2: u8, needle3: u8, haystack: &[u8]) -> Option<usize> {
    let chunks = haystack.chunks_exact(8);
    let tail = chunks.remainder();
    let m1 = splat(needle1);
    let m2 = splat(needle2);
    let m3 = splat(needle3);
    let mut offset = 0;

    for chunk in chunks {
        let word = u64::from_le_bytes(chunk.try_into().unwrap());
        let mask = has_zero_byte(word ^ m1) | has_zero_byte(word ^ m2) | has_zero_byte(word ^ m3);
        if mask != 0 {
            return Some(offset + (mask.trailing_zeros() >> 3) as usize);
        }
        offset += 8;
    }

    tail.iter()
        .position(|&b| b == needle1 || b == needle2 || b == needle3)
        .map(|i| offset + i)
}

/// Returns the index of the last occurrence of `needle` in `haystack`.
#[inline]
#[must_use]
pub fn memrchr(needle: u8, haystack: &[u8]) -> Option<usize> {
    let chunks = haystack.rchunks_exact(8);
    let prefix = chunks.remainder();
    let m1 = splat(needle);
    let mut end = haystack.len();

    for chunk in chunks {
        end -= 8;
        let word = u64::from_be_bytes(chunk.try_into().unwrap());
        let mask = has_zero_byte(word ^ m1);
        if mask != 0 {
            return Some(end + 7 - (mask.trailing_zeros() >> 3) as usize);
        }
    }

    prefix.iter().rposition(|&b| b == needle)
}

/// Returns the index of the last occurrence of either `needle1` or `needle2`
/// in `haystack`.
#[inline]
#[must_use]
pub fn memrchr2(needle1: u8, needle2: u8, haystack: &[u8]) -> Option<usize> {
    let chunks = haystack.rchunks_exact(8);
    let prefix = chunks.remainder();
    let m1 = splat(needle1);
    let m2 = splat(needle2);
    let mut end = haystack.len();

    for chunk in chunks {
        end -= 8;
        let word = u64::from_be_bytes(chunk.try_into().unwrap());
        let mask = has_zero_byte(word ^ m1) | has_zero_byte(word ^ m2);
        if mask != 0 {
            return Some(end + 7 - (mask.trailing_zeros() >> 3) as usize);
        }
    }

    prefix.iter().rposition(|&b| b == needle1 || b == needle2)
}

/// Returns the index of the last occurrence of `needle1`, `needle2`, or
/// `needle3` in `haystack`.
#[inline]
#[must_use]
pub fn memrchr3(needle1: u8, needle2: u8, needle3: u8, haystack: &[u8]) -> Option<usize> {
    let chunks = haystack.rchunks_exact(8);
    let prefix = chunks.remainder();
    let m1 = splat(needle1);
    let m2 = splat(needle2);
    let m3 = splat(needle3);
    let mut end = haystack.len();

    for chunk in chunks {
        end -= 8;
        let word = u64::from_be_bytes(chunk.try_into().unwrap());
        let mask = has_zero_byte(word ^ m1) | has_zero_byte(word ^ m2) | has_zero_byte(word ^ m3);
        if mask != 0 {
            return Some(end + 7 - (mask.trailing_zeros() >> 3) as usize);
        }
    }

    prefix
        .iter()
        .rposition(|&b| b == needle1 || b == needle2 || b == needle3)
}

/// Returns the starting index of the first occurrence of `needle` in
/// `haystack`, accelerated by SWAR scanning for the first byte and checking the
/// last byte before comparing the interior.
#[must_use]
pub fn memmem(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    if needle.len() > haystack.len() {
        return None;
    }
    if needle.len() == 1 {
        return memchr(needle[0], haystack);
    }

    let first = needle[0];
    let last_idx = needle.len() - 1;
    let last = needle[last_idx];
    let limit = haystack.len() - needle.len() + 1;
    let mut pos = 0;

    while let Some(rel) = memchr(first, &haystack[pos..limit]) {
        let idx = pos + rel;
        if haystack[idx + last_idx] == last
            && haystack[idx + 1..idx + last_idx] == needle[1..last_idx]
        {
            return Some(idx);
        }
        pos = idx + 1;
    }

    None
}

/// Returns the starting index of the last occurrence of `needle` in `haystack`,
/// accelerated by reverse SWAR scanning for the first byte and checking the
/// last byte before comparing the interior.
#[must_use]
pub fn rmemmem(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(haystack.len());
    }
    if needle.len() > haystack.len() {
        return None;
    }
    if needle.len() == 1 {
        return memrchr(needle[0], haystack);
    }

    let first = needle[0];
    let last_idx = needle.len() - 1;
    let last = needle[last_idx];
    let mut end = haystack.len() - needle.len() + 1;

    while let Some(idx) = memrchr(first, &haystack[..end]) {
        if haystack[idx + last_idx] == last
            && haystack[idx + 1..idx + last_idx] == needle[1..last_idx]
        {
            return Some(idx);
        }
        end = idx;
    }

    None
}
