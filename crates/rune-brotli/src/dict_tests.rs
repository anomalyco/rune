//! Unit tests verifying lazy, recursion-free inflation of the compressed RFC 7932 static
//! dictionary and exact byte-for-byte SHA-256 parity with RFC 7932 Appendix A.

use alloc::vec::Vec;

use super::{
    COMPRESSED_DICTIONARY, DICTIONARY_LEN, DictCache, MAX_TRANSFORMED_WORD_LEN, decode_word,
    inflate_dictionary,
};
use crate::decode::decompress_into_no_dict;
use crate::error::BrotliError;

/// SHA-256 digest of the raw 122,784-byte RFC 7932 Appendix A static dictionary.
const EXPECTED_DICT_SHA256: [u8; 32] = [
    0x20, 0xe4, 0x2e, 0xb1, 0xb5, 0x11, 0xc2, 0x18, 0x06, 0xd4, 0xd2, 0x27, 0xd0, 0x7e, 0x5d, 0xd0,
    0x68, 0x77, 0xd8, 0xce, 0x7b, 0x3a, 0x81, 0x7f, 0x37, 0x8f, 0x31, 0x36, 0x53, 0xf3, 0x5c, 0x70,
];

const EMPTY_SHA256: [u8; 32] = [
    0xe3, 0xb0, 0xc4, 0x42, 0x98, 0xfc, 0x1c, 0x14, 0x9a, 0xfb, 0xf4, 0xc8, 0x99, 0x6f, 0xb9, 0x24,
    0x27, 0xae, 0x41, 0xe4, 0x64, 0x9b, 0x93, 0x4c, 0xa4, 0x95, 0x99, 0x1b, 0x78, 0x52, 0xb8, 0x55,
];

const ABC_SHA256: [u8; 32] = [
    0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae, 0x22, 0x23,
    0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61, 0xf2, 0x00, 0x15, 0xad,
];

/// Valid uncompressed stream (`"Hello, world!"`) containing zero static-dictionary references.
const HELLO_WORLD: &[u8] = &[
    0x0b, 0x06, 0x80, 0x48, 0x65, 0x6c, 0x6c, 0x6f, 0x2c, 0x20, 0x77, 0x6f, 0x72, 0x6c, 0x64, 0x21,
    0x03,
];

/// Valid stream referencing static-dictionary word `"time"` (len 4, idx 0) with Appendix B
/// transform 4 (`FermentFirst` + trailing space) -> `"Time "`.
const DICT_TIME_UPPER: &[u8] = &[
    0x82, 0x00, 0x00, 0x00, 0x44, 0x50, 0x08, 0x12, 0x24, 0x01, 0x00,
];

/// Final 24-byte entry of RFC 7932 Appendix A (`offset = 122_016 + 31 * 24 = 122_760`).
const LAST_DICT_WORD_24: &[u8] = &[
    0xe0, 0xa4, 0xb8, 0xe0, 0xa4, 0x95, 0xe0, 0xa5, 0x8d, 0xe0, 0xa4, 0xb0, 0xe0, 0xa4, 0xbf, 0xe0,
    0xa4, 0xaf, 0xe0, 0xa4, 0xa4, 0xe0, 0xa4, 0xbe,
];

#[test]
fn compressed_dictionary_inflates_to_exact_rfc7932_sha256() {
    assert_eq!(sha256(b""), EMPTY_SHA256);
    assert_eq!(sha256(b"abc"), ABC_SHA256);

    let inflated =
        inflate_dictionary().expect("embedded dict_nodict.br must inflate without dict references");
    assert_eq!(inflated.len(), DICTIONARY_LEN);
    assert_eq!(sha256(inflated.as_slice()), EXPECTED_DICT_SHA256);

    let public_inflated = crate::decompress_limit(COMPRESSED_DICTIONARY, DICTIONARY_LEN)
        .expect("public decompress_limit must decode dict_nodict.br directly");
    assert_eq!(public_inflated.as_slice(), inflated.as_slice());
}

#[test]
fn no_dict_decoder_rejects_static_dictionary_reference() {
    let mut plain = Vec::new();
    let consumed = decompress_into_no_dict(HELLO_WORLD, &mut plain, 64)
        .expect("literal-only stream must decode without dictionary");
    assert_eq!(consumed, HELLO_WORLD.len());
    assert_eq!(plain.as_slice(), b"Hello, world!");

    let mut dict_out = Vec::new();
    assert_eq!(
        decompress_into_no_dict(DICT_TIME_UPPER, &mut dict_out, 64),
        Err(BrotliError::InvalidDistance)
    );
    assert_eq!(
        crate::decompress(DICT_TIME_UPPER).expect("standard decode must resolve dictionary word"),
        b"Time "
    );
}

#[test]
fn decode_word_resolves_boundaries_and_rejects_invalid_transform() {
    let mut cache = DictCache::new();
    let mut buf = [0u8; MAX_TRANSFORMED_WORD_LEN];

    assert_eq!(decode_word(4, 0, &mut buf, &mut cache), Ok(4));
    assert_eq!(&buf[..4], b"time");

    assert_eq!(decode_word(4, 4 << 10, &mut buf, &mut cache), Ok(5));
    assert_eq!(&buf[..5], b"Time ");

    assert_eq!(decode_word(24, 31, &mut buf, &mut cache), Ok(24));
    assert_eq!(&buf[..24], LAST_DICT_WORD_24);

    assert_eq!(
        decode_word(4, 121 << 10, &mut buf, &mut cache),
        Err(BrotliError::InvalidTransform)
    );
}

#[cfg(feature = "std")]
#[test]
fn std_dictionary_once_lock_reuses_allocation() {
    let first = super::dictionary()
        .expect("first lookup must inflate dictionary")
        .as_ptr();
    let second = super::dictionary()
        .expect("second lookup must reuse cached dictionary")
        .as_ptr();
    assert_eq!(first, second);
}

#[cfg(not(feature = "std"))]
#[test]
fn no_std_cache_stays_empty_until_valid_lookup() {
    let mut cache = DictCache::new();
    let mut buf = [0u8; MAX_TRANSFORMED_WORD_LEN];
    assert!(cache.inflated.is_none());

    assert_eq!(
        decode_word(4, 121 << 10, &mut buf, &mut cache),
        Err(BrotliError::InvalidTransform)
    );
    assert!(cache.inflated.is_none());

    assert_eq!(decode_word(4, 0, &mut buf, &mut cache), Ok(4));
    assert!(cache.inflated.is_some());
}

/// Minimal standalone FIPS 180-4 SHA-256 helper so `rune-brotli` remains zero-dependency.
fn sha256(input: &[u8]) -> [u8; 32] {
    const H0: [u32; 8] = [
        0x6a09_e667, 0xbb67_ae85, 0x3c6e_f372, 0xa54f_f53a,
        0x510e_527f, 0x9b05_688c, 0x1f83_d9ab, 0x5be0_cd19,
    ];
    const K: [u32; 64] = [
        0x428a_2f98, 0x7137_4491, 0xb5c0_fbcf, 0xe9b5_dba5,
        0x3956_c25b, 0x59f1_11f1, 0x923f_82a4, 0xab1c_5ed5,
        0xd807_aa98, 0x1283_5b01, 0x2431_85be, 0x550c_7dc3,
        0x72be_5d74, 0x80de_b1fe, 0x9bdc_06a7, 0xc19b_f174,
        0xe49b_69c1, 0xefbe_4786, 0x0fc1_9dc6, 0x240c_a1cc,
        0x2de9_2c6f, 0x4a74_84aa, 0x5cb0_a9dc, 0x76f9_88da,
        0x983e_5152, 0xa831_c66d, 0xb003_27c8, 0xbf59_7fc7,
        0xc6e0_0bf3, 0xd5a7_9147, 0x06ca_6351, 0x1429_2967,
        0x27b7_0a85, 0x2e1b_2138, 0x4d2c_6dfc, 0x5338_0d13,
        0x650a_7354, 0x766a_0abb, 0x81c2_c92e, 0x9272_2c85,
        0xa2bf_e8a1, 0xa81a_664b, 0xc24b_8b70, 0xc76c_51a3,
        0xd192_e819, 0xd699_0624, 0xf40e_3585, 0x106a_a070,
        0x19a4_c116, 0x1e37_6c08, 0x2748_774c, 0x34b0_bcb5,
        0x391c_0cb3, 0x4ed8_aa4a, 0x5b9c_ca4f, 0x682e_6ff3,
        0x748f_82ee, 0x78a5_636f, 0x84c8_7814, 0x8cc7_0208,
        0x90be_fffa, 0xa450_6ceb, 0xbef9_a3f7, 0xc671_78f2,
    ];

    let bit_len = (input.len() as u64) * 8;
    let pad_len = (input.len() + 9).div_ceil(64) * 64;
    let mut msg = Vec::with_capacity(pad_len);
    msg.extend_from_slice(input);
    msg.push(0x80);
    msg.resize(pad_len - 8, 0);
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut state = H0;
    let mut schedule = [0u32; 64];
    for chunk in msg.chunks_exact(64) {
        for (idx, word) in chunk.chunks_exact(4).enumerate() {
            schedule[idx] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for idx in 16..64 {
            let s0 = schedule[idx - 15].rotate_right(7)
                ^ schedule[idx - 15].rotate_right(18)
                ^ (schedule[idx - 15] >> 3);
            let s1 = schedule[idx - 2].rotate_right(17)
                ^ schedule[idx - 2].rotate_right(19)
                ^ (schedule[idx - 2] >> 10);
            schedule[idx] = schedule[idx - 16]
                .wrapping_add(s0)
                .wrapping_add(schedule[idx - 7])
                .wrapping_add(s1);
        }

        let [mut ra, mut rb, mut rc, mut rd, mut re, mut rf, mut rg, mut rh] = state;
        for idx in 0..64 {
            let s1 = re.rotate_right(6) ^ re.rotate_right(11) ^ re.rotate_right(25);
            let ch = (re & rf) ^ ((!re) & rg);
            let temp1 = rh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[idx])
                .wrapping_add(schedule[idx]);
            let s0 = ra.rotate_right(2) ^ ra.rotate_right(13) ^ ra.rotate_right(22);
            let maj = (ra & rb) ^ (ra & rc) ^ (rb & rc);
            let temp2 = s0.wrapping_add(maj);

            rh = rg;
            rg = rf;
            rf = re;
            re = rd.wrapping_add(temp1);
            rd = rc;
            rc = rb;
            rb = ra;
            ra = temp1.wrapping_add(temp2);
        }
        for (slot, delta) in state.iter_mut().zip([ra, rb, rc, rd, re, rf, rg, rh]) {
            *slot = slot.wrapping_add(delta);
        }
    }

    let mut digest = [0u8; 32];
    for (dst, word) in digest.chunks_exact_mut(4).zip(state) {
        dst.copy_from_slice(&word.to_be_bytes());
    }
    digest
}
