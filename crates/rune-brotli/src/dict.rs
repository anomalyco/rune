//! RFC 7932 Appendix A static dictionary (122,784 bytes) and Appendix B transforms (121 entries).
//!
//! The embedded `dict.bin.br` payload and transform table follow RFC 7932 Appendices A and B,
//! originally published in Google's Brotli reference implementation (MIT license; see
//! `../LICENSE-MIT`) and extracted verbatim from `brotli-decompressor` 5.0.3 (dual-licensed
//! BSD-3-Clause / MIT; its bundled BSD-3-Clause notice is preserved verbatim in
//! `../LICENSE-BSD-3-CLAUSE`).
//!
//! Note: RFC 7932 section 8 refers to the two case-folding transform kinds as `FermentFirst` and
//! `FermentAll` (corresponding to `UppercaseFirst` and `UppercaseAll` in the reference encoder).
//! All 121 transforms are encoded as `(prefix_offset, kind, suffix_offset)` where:
//! - `0`: `Identity`
//! - `1..=9`: `OmitLast1..=OmitLast9`
//! - `10`: `FermentFirst` (`UppercaseFirst`)
//! - `11`: `FermentAll` (`UppercaseAll`)
//! - `12..=20`: `OmitFirst1..=OmitFirst9` (`19` is reserved/unused in Appendix B)

use alloc::boxed::Box;
#[cfg(feature = "std")]
use std::sync::OnceLock;

use crate::decode::decompress_into_no_dict;
use crate::error::{BrotliError, try_vec_with_capacity};

pub(crate) const MIN_WORD_LEN: usize = 4;
pub(crate) const MAX_WORD_LEN: usize = 24;
/// Maximum transformed dictionary word length is 37 bytes (24-byte base + 13-byte affixes).
pub(crate) const MAX_TRANSFORMED_WORD_LEN: usize = 40;

const NUM_TRANSFORMS: usize = 121;
const KIND_OMIT_LAST_MAX: u8 = 9;
const KIND_FERMENT_FIRST: u8 = 10;
const KIND_FERMENT_ALL: u8 = 11;
const KIND_OMIT_FIRST_1: u8 = 12;

const DICTIONARY_LEN: usize = 122_784;

/// Compressed RFC 7932 Appendix A static dictionary (62,407 bytes vs. 122,784 bytes raw;
/// decompressed SHA-256 `20e42eb1b511c21806d4d227d07e5dd06877d8ce7b3a817f378f313653f35c70`).
///
/// Encoded with `brotli -q 3 -w 18 -c dict.bin > dict.bin.br` so it uses only LZ77 back-references
/// (`0` static-dictionary lookups) and bootstraps under [`StaticDict::disabled`] without recursing.
static COMPRESSED_DICTIONARY: &[u8; 62_407] = include_bytes!("dict.bin.br");

#[cfg(feature = "std")]
static DICTIONARY: OnceLock<Box<[u8]>> = OnceLock::new();

/// Per-stream handle for lazily loading the RFC 7932 Appendix A static dictionary.
///
/// With `feature = "std"`, decompressed bytes are cached once in a process-wide
/// `std::sync::OnceLock`. Under `#![no_std]` (`alloc`), they are cached in this handle on the first
/// static-dictionary reference and released when the stream finishes. [`Self::disabled`] rejects
/// lookups without loading so bootstrap decompression of [`COMPRESSED_DICTIONARY`] cannot recurse.
pub(crate) enum StaticDict {
    Disabled,
    #[cfg(feature = "std")]
    Allowed,
    #[cfg(not(feature = "std"))]
    Allowed(Option<Box<[u8]>>),
}

impl StaticDict {
    #[inline]
    pub(crate) fn allowed() -> Self {
        #[cfg(feature = "std")]
        {
            Self::Allowed
        }
        #[cfg(not(feature = "std"))]
        {
            Self::Allowed(None)
        }
    }

    #[inline]
    pub(crate) fn disabled() -> Self {
        Self::Disabled
    }

    fn get(&mut self) -> Result<&[u8], BrotliError> {
        match self {
            Self::Disabled => Err(BrotliError::InvalidDistance),
            #[cfg(feature = "std")]
            Self::Allowed => load_dict(),
            #[cfg(not(feature = "std"))]
            Self::Allowed(Some(dict)) => Ok(dict),
            #[cfg(not(feature = "std"))]
            Self::Allowed(slot) => {
                let decoded = decompress_dictionary()?;
                Ok(slot.insert(decoded))
            }
        }
    }
}

#[cfg(feature = "std")]
#[cold]
#[inline(never)]
fn load_dict() -> Result<&'static [u8], BrotliError> {
    if let Some(dict) = DICTIONARY.get() {
        return Ok(dict);
    }
    let decoded = decompress_dictionary()?;
    Ok(DICTIONARY.get_or_init(|| decoded))
}

#[cold]
#[inline(never)]
fn decompress_dictionary() -> Result<Box<[u8]>, BrotliError> {
    let mut out = try_vec_with_capacity(DICTIONARY_LEN)?;
    let consumed = decompress_into_no_dict(COMPRESSED_DICTIONARY, &mut out, DICTIONARY_LEN)?;
    if consumed != COMPRESSED_DICTIONARY.len() || out.len() != DICTIONARY_LEN {
        return Err(BrotliError::InvalidHeader);
    }
    Ok(out.into_boxed_slice())
}

static OFFSETS_BY_LEN: [usize; 25] = [
    0, 0, 0, 0, 0, 4_096, 9_216, 21_504, 35_840, 44_032, 53_248, 63_488, 74_752, 87_040, 93_696,
    100_864, 104_704, 106_752, 108_928, 113_536, 115_968, 118_528, 119_872, 121_280, 122_016,
];

const SIZE_BITS_BY_LEN: [u8; 25] = [
    0, 0, 0, 0, 10, 10, 11, 11, 10, 10, 10, 10, 10, 9, 9, 8, 7, 7, 8, 7, 7, 6, 6, 5, 5,
];

static PREFIX_SUFFIX: [u8; 208] = [
    0x00, 0x20, 0x00, 0x2c, 0x20, 0x00, 0x20, 0x6f, 0x66, 0x20, 0x74, 0x68, 0x65, 0x20, 0x00, 0x20,
    0x6f, 0x66, 0x20, 0x00, 0x73, 0x20, 0x00, 0x2e, 0x00, 0x20, 0x61, 0x6e, 0x64, 0x20, 0x00, 0x20,
    0x69, 0x6e, 0x20, 0x00, 0x22, 0x00, 0x20, 0x74, 0x6f, 0x20, 0x00, 0x22, 0x3e, 0x00, 0x0a, 0x00,
    0x2e, 0x20, 0x00, 0x5d, 0x00, 0x20, 0x66, 0x6f, 0x72, 0x20, 0x00, 0x20, 0x61, 0x20, 0x00, 0x20,
    0x74, 0x68, 0x61, 0x74, 0x20, 0x00, 0x27, 0x00, 0x20, 0x77, 0x69, 0x74, 0x68, 0x20, 0x00, 0x20,
    0x66, 0x72, 0x6f, 0x6d, 0x20, 0x00, 0x20, 0x62, 0x79, 0x20, 0x00, 0x28, 0x00, 0x2e, 0x20, 0x54,
    0x68, 0x65, 0x20, 0x00, 0x20, 0x6f, 0x6e, 0x20, 0x00, 0x20, 0x61, 0x73, 0x20, 0x00, 0x20, 0x69,
    0x73, 0x20, 0x00, 0x69, 0x6e, 0x67, 0x20, 0x00, 0x0a, 0x09, 0x00, 0x3a, 0x00, 0x65, 0x64, 0x20,
    0x00, 0x3d, 0x22, 0x00, 0x20, 0x61, 0x74, 0x20, 0x00, 0x6c, 0x79, 0x20, 0x00, 0x2c, 0x00, 0x3d,
    0x27, 0x00, 0x2e, 0x63, 0x6f, 0x6d, 0x2f, 0x00, 0x2e, 0x20, 0x54, 0x68, 0x69, 0x73, 0x20, 0x00,
    0x20, 0x6e, 0x6f, 0x74, 0x20, 0x00, 0x65, 0x72, 0x20, 0x00, 0x61, 0x6c, 0x20, 0x00, 0x66, 0x75,
    0x6c, 0x20, 0x00, 0x69, 0x76, 0x65, 0x20, 0x00, 0x6c, 0x65, 0x73, 0x73, 0x20, 0x00, 0x65, 0x73,
    0x74, 0x20, 0x00, 0x69, 0x7a, 0x65, 0x20, 0x00, 0xc2, 0xa0, 0x00, 0x6f, 0x75, 0x73, 0x20, 0x00,
];

static TRANSFORMS: [(u8, u8, u8); NUM_TRANSFORMS] = [
    (0, 0, 0), (0, 0, 1), (1, 0, 1), (0, 12, 0), (0, 10, 1), (0, 0, 9),
    (1, 0, 0), (20, 0, 1), (0, 0, 15), (0, 10, 0), (0, 0, 25), (0, 13, 0),
    (0, 1, 0), (3, 0, 1), (0, 0, 3), (1, 10, 1), (0, 0, 31), (0, 0, 38),
    (12, 0, 1), (0, 0, 36), (0, 0, 23), (0, 0, 43), (0, 0, 46), (0, 3, 0),
    (0, 0, 51), (0, 0, 53), (0, 14, 0), (0, 2, 0), (0, 0, 59), (0, 0, 63),
    (1, 10, 0), (0, 0, 48), (23, 0, 0), (1, 0, 3), (0, 15, 0), (0, 0, 72),
    (0, 0, 70), (0, 0, 79), (0, 0, 86), (0, 16, 0), (0, 17, 0), (9, 0, 0),
    (0, 4, 0), (0, 0, 93), (0, 11, 0), (0, 0, 100), (0, 0, 105), (0, 0, 110),
    (0, 7, 0), (0, 1, 115), (0, 0, 120), (0, 0, 123), (1, 0, 48), (0, 0, 125),
    (0, 20, 0), (0, 18, 0), (0, 6, 0), (0, 0, 91), (0, 10, 3), (0, 8, 0),
    (0, 0, 132), (0, 0, 137), (9, 0, 15), (0, 5, 0), (0, 9, 0), (1, 10, 3),
    (0, 10, 36), (23, 0, 91), (0, 11, 1), (0, 10, 43), (0, 0, 129), (1, 0, 23),
    (146, 0, 0), (9, 0, 6), (0, 10, 70), (0, 0, 152), (0, 0, 141), (23, 0, 1),
    (0, 10, 91), (0, 10, 23), (0, 0, 160), (1, 0, 129), (0, 0, 166), (1, 11, 1),
    (0, 0, 170), (1, 11, 0), (0, 0, 143), (0, 11, 36), (0, 10, 48), (1, 0, 91),
    (0, 0, 174), (1, 10, 48), (0, 0, 179), (0, 0, 184), (0, 11, 70), (0, 0, 190),
    (1, 10, 23), (0, 11, 43), (1, 0, 143), (0, 10, 141), (0, 0, 195), (0, 11, 23),
    (200, 0, 0), (1, 0, 141), (0, 10, 129), (0, 11, 129), (0, 0, 203), (0, 11, 3),
    (0, 10, 143), (1, 10, 141), (1, 11, 129), (1, 11, 3), (0, 11, 141), (0, 11, 91),
    (0, 11, 48), (1, 11, 23), (0, 11, 143), (1, 11, 48), (1, 10, 129), (1, 11, 143),
    (1, 10, 143),
];

/// Decodes and transforms a static-dictionary word of length `word_len` (`4..=24`) into `dst`,
/// returning the number of emitted bytes.
#[cold]
#[inline(never)]
pub(crate) fn decode_word(
    dict: &mut StaticDict,
    word_len: usize,
    word_id: usize,
    dst: &mut [u8; MAX_TRANSFORMED_WORD_LEN],
) -> Result<usize, BrotliError> {
    let shift = usize::from(SIZE_BITS_BY_LEN[word_len]);
    let word_idx = word_id & ((1usize << shift) - 1);
    let transform_id = word_id >> shift;
    if transform_id >= NUM_TRANSFORMS {
        return Err(BrotliError::InvalidTransform);
    }
    let dictionary = dict.get()?;
    let start = OFFSETS_BY_LEN[word_len] + word_idx * word_len;
    let word = &dictionary[start..start + word_len];
    if transform_id == 0 {
        dst[..word_len].copy_from_slice(word);
        return Ok(word_len);
    }
    Ok(apply_transform(dst, word, TRANSFORMS[transform_id]))
}

fn copy_cstr(dst: &mut [u8; MAX_TRANSFORMED_WORD_LEN], mut idx: usize, offset: u8) -> usize {
    for &byte in &PREFIX_SUFFIX[usize::from(offset)..] {
        if byte == 0 {
            break;
        }
        dst[idx] = byte;
        idx += 1;
    }
    idx
}

fn ferment_char(slice: &mut [u8]) -> usize {
    let first = slice[0];
    if first < 0xC0 {
        if first.is_ascii_lowercase() {
            slice[0] = first ^ 32;
        }
        return 1;
    }
    if first < 0xE0 {
        if slice.len() >= 2 {
            slice[1] ^= 32;
        }
        return 2;
    }
    if slice.len() >= 3 {
        slice[2] ^= 5;
    }
    3
}

fn apply_transform(
    dst: &mut [u8; MAX_TRANSFORMED_WORD_LEN],
    word: &[u8],
    (prefix_off, kind, suffix_off): (u8, u8, u8),
) -> usize {
    let mut idx = copy_cstr(dst, 0, prefix_off);
    let skip = if kind >= KIND_OMIT_FIRST_1 {
        usize::from(kind - (KIND_OMIT_FIRST_1 - 1)).min(word.len())
    } else {
        0
    };
    let trim = if kind >= 1 && kind <= KIND_OMIT_LAST_MAX {
        usize::from(kind).min(word.len() - skip)
    } else {
        0
    };
    let core = &word[skip..word.len() - trim];
    let word_start = idx;
    dst[idx..idx + core.len()].copy_from_slice(core);
    idx += core.len();

    if kind == KIND_FERMENT_FIRST && !core.is_empty() {
        ferment_char(&mut dst[word_start..idx]);
    } else if kind == KIND_FERMENT_ALL {
        let mut pos = word_start;
        while pos < idx {
            pos += ferment_char(&mut dst[pos..idx]);
        }
    }

    copy_cstr(dst, idx, suffix_off)
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::{
        COMPRESSED_DICTIONARY, DICTIONARY_LEN, MAX_TRANSFORMED_WORD_LEN, StaticDict, decode_word,
    };
    use crate::decode::decompress_into_no_dict;
    use crate::error::BrotliError;

    #[test]
    fn compressed_dictionary_decompresses_to_exact_rfc7932_payload_and_caches() {
        let mut dict = StaticDict::allowed();
        let bytes = dict.get().unwrap();
        assert_eq!(bytes.len(), DICTIONARY_LEN);
        assert_eq!(&bytes[..16], b"timedownlifeleft");
        assert_eq!(
            &bytes[DICTIONARY_LEN - 16..],
            b"\x8d\xe0\xa4\xb0\xe0\xa4\xbf\xe0\xa4\xaf\xe0\xa4\xa4\xe0\xa4\xbe"
        );
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for &byte in bytes {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        assert_eq!(hash, 0xd8a8_43a9_cc93_2619);

        let first_ptr = bytes.as_ptr();
        let again = dict.get().unwrap();
        assert_eq!(again.as_ptr(), first_ptr);
        assert_eq!(again.len(), DICTIONARY_LEN);
    }

    #[test]
    fn disabled_dictionary_rejects_lookup_without_loading() {
        // Matches `DICT_TIME_UPPER` in `tests/rfc7932.rs` (`"Time "`).
        const DICT_TIME_UPPER: &[u8] = &[
            0x82, 0x00, 0x00, 0x00, 0x44, 0x50, 0x08, 0x12, 0x24, 0x01, 0x00,
        ];
        let mut disabled = StaticDict::disabled();
        assert_eq!(disabled.get(), Err(BrotliError::InvalidDistance));
        let mut buf = [0u8; MAX_TRANSFORMED_WORD_LEN];
        assert_eq!(
            decode_word(&mut disabled, 4, 0, &mut buf),
            Err(BrotliError::InvalidDistance)
        );

        let mut out = Vec::new();
        assert_eq!(
            decompress_into_no_dict(DICT_TIME_UPPER, &mut out, 16),
            Err(BrotliError::InvalidDistance)
        );

        out.clear();
        assert_eq!(
            decompress_into_no_dict(COMPRESSED_DICTIONARY, &mut out, DICTIONARY_LEN),
            Ok(COMPRESSED_DICTIONARY.len())
        );
        assert_eq!(out.len(), DICTIONARY_LEN);
    }
}
