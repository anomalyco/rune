//! RFC 7932 Appendix A static dictionary (122,784 bytes) and Appendix B transforms (121 entries).
//!
//! The embedded `dict_nodict.br` payload (53,239 bytes, pure RFC 7932 Brotli with zero
//! static-dictionary references) and transform table follow RFC 7932 Appendices A and B,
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
const COMPRESSED_DICTIONARY_LEN: usize = 53_239;

/// Exact RFC 7932 Appendix A static dictionary (122,784 bytes), stored as a standard RFC 7932
/// Brotli stream (`WBITS = 17`, single meta-block, uniform literal contexts) containing zero
/// static-dictionary back-references so inflation cannot recurse into [`decode_word`].
///
/// Inflated SHA-256: `20e42eb1b511c21806d4d227d07e5dd06877d8ce7b3a817f378f313653f35c70`.
static COMPRESSED_DICTIONARY: &[u8; COMPRESSED_DICTIONARY_LEN] = include_bytes!("dict_nodict.br");

#[cfg(feature = "std")]
static DICTIONARY: OnceLock<Box<[u8; DICTIONARY_LEN]>> = OnceLock::new();

/// Lazy cache for the inflated RFC 7932 static dictionary.
///
/// With `feature = "std"`, this is zero-sized and backed by a process-wide [`OnceLock`].
/// Under `no_std`, it holds an `Option` scoped to one [`crate::decompress_into`] call so streams
/// without static-dictionary references allocate nothing, while streams that use it inflate at
/// most once per call and release the buffer on return without locks or static `.bss` growth.
#[cfg(feature = "std")]
pub(crate) struct DictCache;

#[cfg(feature = "std")]
impl DictCache {
    #[inline]
    pub(crate) fn new() -> Self {
        Self
    }

    #[inline]
    fn get(&mut self) -> Result<&'static [u8; DICTIONARY_LEN], BrotliError> {
        dictionary()
    }
}

#[cfg(not(feature = "std"))]
pub(crate) struct DictCache {
    inflated: Option<Box<[u8; DICTIONARY_LEN]>>,
}

#[cfg(not(feature = "std"))]
impl DictCache {
    #[inline]
    pub(crate) fn new() -> Self {
        Self { inflated: None }
    }

    #[inline]
    fn get(&mut self) -> Result<&[u8; DICTIONARY_LEN], BrotliError> {
        if self.inflated.is_none() {
            self.inflated = Some(inflate_dictionary()?);
        }
        self.inflated.as_deref().ok_or(BrotliError::OutOfMemory)
    }
}

#[cfg(feature = "std")]
#[inline]
fn dictionary() -> Result<&'static [u8; DICTIONARY_LEN], BrotliError> {
    match DICTIONARY.get() {
        Some(dict) => Ok(dict),
        None => init_dictionary(),
    }
}

#[cfg(feature = "std")]
#[cold]
#[inline(never)]
fn init_dictionary() -> Result<&'static [u8; DICTIONARY_LEN], BrotliError> {
    let inflated = inflate_dictionary()?;
    if let Err(duplicate) = DICTIONARY.set(inflated) {
        drop(duplicate);
    }
    match DICTIONARY.get() {
        Some(dict) => Ok(dict),
        None => Err(BrotliError::OutOfMemory),
    }
}

/// Inflates [`COMPRESSED_DICTIONARY`] with static-dictionary lookups disabled so a malformed
/// payload returns [`BrotliError::InvalidDistance`] instead of recursing.
#[cold]
#[inline(never)]
fn inflate_dictionary() -> Result<Box<[u8; DICTIONARY_LEN]>, BrotliError> {
    let mut out = try_vec_with_capacity(DICTIONARY_LEN)?;
    let consumed = crate::decode::decompress_into_no_dict(
        COMPRESSED_DICTIONARY,
        &mut out,
        DICTIONARY_LEN,
    )?;
    debug_assert_eq!(consumed, COMPRESSED_DICTIONARY.len());
    debug_assert_eq!(out.len(), DICTIONARY_LEN);
    if consumed != COMPRESSED_DICTIONARY.len() {
        return Err(BrotliError::InvalidPadding);
    }
    let boxed: Result<Box<[u8; DICTIONARY_LEN]>, _> = out.into_boxed_slice().try_into();
    boxed.map_err(|_| BrotliError::InvalidBlockLength)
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
pub(crate) fn decode_word(
    word_len: usize,
    word_id: usize,
    dst: &mut [u8; MAX_TRANSFORMED_WORD_LEN],
    cache: &mut DictCache,
) -> Result<usize, BrotliError> {
    let shift = usize::from(SIZE_BITS_BY_LEN[word_len]);
    let word_idx = word_id & ((1usize << shift) - 1);
    let transform_id = word_id >> shift;
    if transform_id >= NUM_TRANSFORMS {
        return Err(BrotliError::InvalidTransform);
    }
    let start = OFFSETS_BY_LEN[word_len] + word_idx * word_len;
    let dict = cache.get()?;
    let word = &dict[start..start + word_len];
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
#[path = "dict_tests.rs"]
mod dict_tests;
