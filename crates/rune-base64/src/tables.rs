//! Compile-time RFC 4648 base64 encoding and decoding lookup tables.

/// RFC 4648 §3.2 padding byte (`=`).
pub(crate) const PAD: u8 = b'=';

/// Sentinel entry in a shifted decode lookup table for bytes outside the alphabet.
///
/// The high bit (`0x8000_0000`) is disjoint from every valid shifted 6-bit lane, so a
/// bitwise OR across one or more quads has this bit set if and only if at least one
/// input byte is outside the alphabet (including `=` and whitespace).
pub(crate) const DECODE_INVALID: u32 = 0x8000_0000;

/// 4096-entry 12-bit pair-encoding lookup table (`8 KiB`, cache-line aligned).
///
/// Indexing by `(hi_sextet << 6) | lo_sextet` yields `[alphabet[hi], alphabet[lo]]`
/// in endian-independent byte order without splitting a cache line across any pair.
#[repr(align(64))]
pub(crate) struct EncodePairLut(pub(crate) [[u8; 2]; 4096]);

/// Four pre-shifted 256-entry decode lookup tables (`4 KiB` total, cache-line aligned).
///
/// Lane `k` holds `sextet << (18 - 6 * k)` for valid alphabet bytes and
/// [`DECODE_INVALID`] for every other byte, enabling a 4-byte quad to decode with four
/// loads and a single bitwise OR whose sign bit flags any invalid byte.
#[repr(C, align(64))]
pub(crate) struct DecodeLut {
    pub(crate) d0: [u32; 256],
    pub(crate) d1: [u32; 256],
    pub(crate) d2: [u32; 256],
    pub(crate) d3: [u32; 256],
}

/// RFC 4648 §4 standard base64 alphabet (`+` and `/`).
const STANDARD_ALPHABET: [u8; 64] =
    *b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// RFC 4648 §5 URL- and filename-safe base64 alphabet (`-` and `_`).
const URL_SAFE_ALPHABET: [u8; 64] =
    *b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Single-copy `.rodata` 12-bit pair-encode LUT for [`STANDARD_ALPHABET`].
pub(crate) static STANDARD_ENCODE_PAIRS: EncodePairLut = build_pair_lut(&STANDARD_ALPHABET);

/// Single-copy `.rodata` 12-bit pair-encode LUT for [`URL_SAFE_ALPHABET`].
pub(crate) static URL_SAFE_ENCODE_PAIRS: EncodePairLut = build_pair_lut(&URL_SAFE_ALPHABET);

/// Single-copy `.rodata` shifted decode LUT for [`STANDARD_ALPHABET`].
pub(crate) static STANDARD_DECODE: DecodeLut = build_decode_lut(&STANDARD_ALPHABET);

/// Single-copy `.rodata` shifted decode LUT for [`URL_SAFE_ALPHABET`].
pub(crate) static URL_SAFE_DECODE: DecodeLut = build_decode_lut(&URL_SAFE_ALPHABET);

const fn build_pair_lut(alphabet: &[u8; 64]) -> EncodePairLut {
    let mut table = [[0u8; 2]; 4096];
    let mut hi = 0usize;
    while hi < 64 {
        let first = alphabet[hi];
        let row = hi << 6;
        let mut lo = 0usize;
        while lo < 64 {
            table[row | lo] = [first, alphabet[lo]];
            lo += 1;
        }
        hi += 1;
    }
    EncodePairLut(table)
}

const fn build_decode_lut(alphabet: &[u8; 64]) -> DecodeLut {
    let mut d0 = [DECODE_INVALID; 256];
    let mut d1 = [DECODE_INVALID; 256];
    let mut d2 = [DECODE_INVALID; 256];
    let mut d3 = [DECODE_INVALID; 256];
    let mut i = 0u8;
    while i < 64 {
        let byte = alphabet[i as usize] as usize;
        let val = i as u32;
        d0[byte] = val << 18;
        d1[byte] = val << 12;
        d2[byte] = val << 6;
        d3[byte] = val;
        i += 1;
    }
    DecodeLut { d0, d1, d2, d3 }
}
