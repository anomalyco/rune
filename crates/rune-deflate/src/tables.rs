//! Shared RFC 1951 DEFLATE constants and code lookup tables.

pub(crate) const MAX_BITS: usize = 15;
pub(crate) const MAX_CL_BITS: usize = 7;
pub(crate) const MAX_LITLEN_SYMS: usize = 286;
pub(crate) const MAX_DIST_SYMS: usize = 30;
pub(crate) const MAX_DIST_HEADER_SYMS: usize = 32;
pub(crate) const MAX_CL_SYMS: usize = 19;
pub(crate) const FIXED_LITLEN_SYMS: usize = 288;
pub(crate) const FIXED_DIST_SYMS: usize = 32;
pub(crate) const END_OF_BLOCK: u16 = 256;

/// Transmission order of the 19 code-length alphabet symbols (RFC 1951 §3.2.7).
pub(crate) static CODE_LEN_ORDER: [usize; MAX_CL_SYMS] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// Base match lengths for literal/length symbols `257..=285`.
pub(crate) const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];

/// Extra-bit counts for literal/length symbols `257..=285`.
pub(crate) const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];

/// Base distances for distance symbols `0..=29`.
pub(crate) const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];

/// Extra-bit counts for distance symbols `0..=29`.
pub(crate) const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

/// Fixed Huffman literal/length bit lengths (RFC 1951 §3.2.6).
pub(crate) static FIXED_LITLEN_LENGTHS: [u8; FIXED_LITLEN_SYMS] = {
    let mut lens = [0u8; FIXED_LITLEN_SYMS];
    let mut i = 0;
    while i < 144 {
        lens[i] = 8;
        i += 1;
    }
    while i < 256 {
        lens[i] = 9;
        i += 1;
    }
    while i < 280 {
        lens[i] = 7;
        i += 1;
    }
    while i < 288 {
        lens[i] = 8;
        i += 1;
    }
    lens
};

/// Fixed Huffman distance bit lengths (RFC 1951 §3.2.6).
pub(crate) const FIXED_DIST_LENGTHS: [u8; FIXED_DIST_SYMS] = [5u8; FIXED_DIST_SYMS];

/// Maps `len - 3` (`0..=255`) to index `0..=28` into [`LEN_BASE`] / [`LEN_EXTRA`].
static LEN_CODE: [u8; 256] = {
    let mut lut = [0u8; 256];
    let mut code = 0usize;
    while code < 29 {
        let base = (LEN_BASE[code] - 3) as usize;
        let span = 1usize << LEN_EXTRA[code];
        let mut k = 0usize;
        while k < span && base + k < 256 {
            lut[base + k] = code as u8;
            k += 1;
        }
        code += 1;
    }
    lut
};

/// Maps `d = dist - 1`: `DIST_CODE[d]` for `d < 256`, `DIST_CODE[256 + (d >> 7)]` for `d >= 256`.
///
/// Every distance bucket starting at `d >= 256` (`dist >= 257`, code `>= 16`) has `DIST_EXTRA >= 7`,
/// so its span is an exact multiple of 128 bytes.
static DIST_CODE: [u8; 512] = {
    let mut lut = [0u8; 512];
    let mut code = 0usize;
    while code < 30 {
        let base = (DIST_BASE[code] - 1) as usize;
        let span = 1usize << DIST_EXTRA[code];
        if base < 256 {
            let mut k = 0usize;
            while k < span {
                lut[base + k] = code as u8;
                k += 1;
            }
        } else {
            let start = base >> 7;
            let count = span >> 7;
            let mut k = 0usize;
            while k < count {
                lut[256 + start + k] = code as u8;
                k += 1;
            }
        }
        code += 1;
    }
    lut
};

/// Returns `(symbol_257_to_285, extra_bits, extra_value)` for a match length in `3..=258`.
#[inline(always)]
pub(crate) fn length_to_code(len: usize) -> (usize, u8, u16) {
    let idx = usize::from(LEN_CODE[len - 3]);
    (257 + idx, LEN_EXTRA[idx], (len as u16) - LEN_BASE[idx])
}

/// Returns `(symbol_0_to_29, extra_bits, extra_value)` for a match distance in `1..=32768`.
#[inline(always)]
pub(crate) fn dist_to_code(dist: usize) -> (usize, u8, u16) {
    let d = dist - 1;
    let idx = if d < 256 {
        usize::from(DIST_CODE[d])
    } else {
        usize::from(DIST_CODE[256 + (d >> 7)])
    };
    (idx, DIST_EXTRA[idx], (dist as u16) - DIST_BASE[idx])
}