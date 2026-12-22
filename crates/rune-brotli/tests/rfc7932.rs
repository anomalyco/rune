//! RFC 7932 Brotli conformance and adversarial decompression tests.

use rune_brotli::{BrotliError, decompress, decompress_into, decompress_limit};

const HELLO_WORLD: &[u8] = &[
    0x0b, 0x06, 0x80, 0x48, 0x65, 0x6c, 0x6c, 0x6f, 0x2c, 0x20, 0x77, 0x6f, 0x72, 0x6c, 0x64, 0x21,
    0x03,
];

const REPETITIVE_LZ77: &[u8] = &[
    0x1b, 0x07, 0x02, 0xf8, 0x8d, 0x94, 0xae, 0xc6, 0x52, 0x19, 0x06, 0x22, 0xd7, 0x21, 0x62, 0x63,
    0x64, 0x82, 0xc0, 0x68, 0xe0, 0x5a, 0x2e, 0x73, 0x04,
];

const STATIC_DICT_TEXT: &[u8] = &[
    0x1b, 0x60, 0x00, 0x80, 0x8d, 0x94, 0x6e, 0xde, 0x42, 0x4d, 0x55, 0x86, 0x96, 0x26, 0x41, 0x5a,
    0x5c, 0x1c, 0xe3, 0x80, 0x7d, 0xbc, 0x6b, 0xd4, 0xb7, 0x45, 0xf7, 0x18, 0x7b, 0x87, 0x30, 0x94,
    0xe9, 0x49, 0x33, 0x42, 0x14, 0x50, 0x9d, 0xa0, 0x55, 0xde, 0xef, 0x01, 0x02, 0x4e, 0x11, 0x98,
    0x76, 0x0e,
];

const UTF8_CONTEXT_TEXT: &[u8] = &[
    0x1b, 0x98, 0x00, 0x80, 0x8d, 0xd4, 0x46, 0x35, 0x59, 0x6e, 0xcb, 0x54, 0xaa, 0x57, 0x28, 0xb7,
    0xa5, 0x7a, 0xf4, 0xb1, 0xd8, 0x87, 0x6c, 0x68, 0x50, 0x41, 0xd1, 0x10, 0xca, 0xbb, 0xc1, 0x01,
    0x7b, 0x98, 0x84, 0x11, 0xae, 0x3d, 0xd0, 0xa0, 0x9b, 0xee, 0x36, 0xf6, 0x3d, 0x57, 0x11, 0x1a,
    0x41, 0x9e, 0xea, 0xd6, 0x93, 0x31, 0x42, 0x34, 0xa0, 0xf6, 0x04, 0xad, 0x24, 0x6c, 0x46, 0x01,
    0x21, 0x27, 0x8e, 0x9e, 0x79, 0x68, 0x51, 0x62, 0x1c, 0xb9, 0x6f, 0xa2, 0xae, 0xd0, 0x3f, 0x6d,
    0x29, 0x8f, 0x39, 0x70, 0xf6, 0xae, 0x28, 0x0c, 0xe6, 0xe8,
];

/// Compressed 960-byte payload (three 320-byte pseudo-random segments over distinct 4-symbol
/// alphabets) encoded with genuine literal block switching (`NBLTYPESL = 3`, 2 block switches).
const MULTI_BLOCK_LIT_TYPES: &[u8] = &[
    0x1b, 0xbf, 0x03, 0x23, 0x92, 0xab, 0xc1, 0x63, 0x00, 0x75, 0x2c, 0xd8, 0x38, 0xa8, 0x3e, 0x77,
    0xfe, 0x13, 0x75, 0x98, 0xd8, 0x18, 0x99, 0x86, 0x89, 0x91, 0x99, 0xd1, 0x57, 0x58, 0x59, 0x5a,
    0xac, 0xff, 0x4b, 0xf5, 0xd6, 0x3e, 0xde, 0x3b, 0xea, 0x29, 0x96, 0x00, 0xe8, 0x6c, 0xea, 0x2c,
    0x5d, 0x2b, 0x94, 0xd2, 0xc1, 0x31, 0x18, 0x70, 0x8c, 0x8d, 0xc3, 0xb6, 0xa1, 0xb4, 0x8f, 0xc5,
    0x94, 0xf3, 0x2b, 0xe5, 0xdf, 0xe4, 0xe0, 0x6e, 0xf5, 0xb7, 0x81, 0xf5, 0x29, 0xe0, 0xe7, 0x25,
    0x5c, 0xad, 0x7f, 0x8d, 0x56, 0x51, 0x68, 0x27, 0xbc, 0x88, 0xb2, 0x8d, 0xdd, 0xa6, 0xcf, 0xaa,
    0x11, 0x52, 0xa9, 0xff, 0xbe, 0x28, 0x2f, 0xc6, 0x05, 0xea, 0xff, 0xfe, 0x15, 0xd5, 0xb7, 0x2e,
    0x28, 0x5f, 0xf8, 0xc0, 0x97, 0x5b, 0x74, 0x93, 0xcb, 0x19, 0xad, 0x83, 0x9e, 0x0c, 0xe6, 0xa5,
    0x03, 0xdb, 0x07, 0x9e, 0x9a, 0xb5, 0x1a, 0xb7, 0x64, 0xbd, 0x6c, 0x30, 0x77, 0xf2, 0x0b, 0xb5,
    0xcf, 0x36, 0xc0, 0x91, 0xe7, 0xed, 0x1a, 0xa9, 0xc2, 0x8b, 0x9e, 0xbe, 0x1e, 0xce, 0xde, 0xab,
    0x21, 0xc3, 0xc2, 0xf4, 0xfc, 0x42, 0x62, 0x61, 0xab, 0x42, 0x34, 0xe3, 0xd9, 0x1f, 0x2d, 0x8c,
    0x5d, 0x52, 0x4f, 0xfd, 0x9d, 0x47, 0xdd, 0x53, 0xdc, 0x04, 0x23, 0x78, 0x08, 0x48, 0xe8, 0x03,
    0xc4, 0x92, 0xa4, 0x70, 0x38, 0x66, 0xbb, 0x26, 0xae, 0x60, 0x69, 0xc2, 0x2e, 0x4f, 0x0c, 0x8a,
    0xb9, 0xbc, 0x36, 0x01, 0x3e, 0x44, 0x65, 0xd7, 0xa3, 0x9f, 0x4b, 0xbd, 0xa6, 0x73, 0x26, 0xd2,
    0xd0, 0x09, 0xab, 0x5f, 0x3e, 0xfa, 0xc7, 0xa2, 0x6c, 0x0c, 0x37, 0x2b, 0x39, 0xb1, 0xc8, 0x6a,
    0xc1, 0xd1, 0x13, 0x6b, 0x7e, 0x6e, 0xc0, 0x68, 0x39, 0x0b, 0xe9, 0xd6, 0x66, 0xb6, 0xc7, 0x89,
    0xc4, 0x02, 0xc3, 0x98, 0x8d, 0x1b, 0xa1, 0x78, 0x54, 0x4f, 0x3c, 0x26, 0x4d, 0x3e, 0x9c, 0xf6,
    0xe7, 0xb0, 0xf7, 0x4e, 0x5c, 0xfa, 0xcf, 0x04, 0xb7, 0x58, 0xa2, 0xb1, 0x2f, 0x6c, 0x06, 0xfb,
    0x47, 0x05, 0x88, 0xc6, 0xa6, 0x47, 0x41, 0xc2, 0xcc, 0xb0, 0x2e, 0x29, 0x2b, 0x7c, 0xa8, 0x20,
    0xac, 0x86, 0x64, 0x6d, 0x6e, 0x12, 0x34, 0x62, 0x41, 0x45, 0xc6, 0x04, 0x2a, 0x97, 0x36, 0x65,
    0x32, 0xa1, 0x55, 0x74, 0x5a, 0xfd, 0x47, 0xc9, 0xcb, 0x29, 0x83, 0x4b, 0x01,
];

/// Stream exercising explicit `NPOSTFIX = 2` and `NDIRECT = 16` distance parameterization.
const NPOSTFIX_NDIRECT_TEXT: &[u8] = &[
    0x1b, 0xf2, 0x07, 0x48, 0x8c, 0x94, 0xa8, 0xe3, 0x5b, 0x96, 0x1e, 0x92, 0x1e, 0x50, 0x33, 0xb6,
    0x56, 0x2a, 0x7c, 0x49, 0x97, 0x3c, 0xf5, 0xa1, 0xf1, 0x06, 0x0e, 0x39, 0x70, 0xf8, 0x96, 0x06,
    0x59, 0x26, 0x1e, 0x80, 0xe5, 0x31, 0x76, 0x26, 0xcb, 0x79, 0x06, 0x4f, 0x21, 0x9c, 0xbc, 0xd3,
    0xbe, 0x94, 0x18, 0x14, 0x21, 0xe8, 0x01, 0xb2, 0xce, 0x87, 0x98, 0x72, 0xa9, 0x0d, 0xa2, 0x77,
    0xff, 0x85, 0xa5, 0x74, 0xff, 0xaa, 0xe8, 0xd7, 0xfc, 0xf4, 0x8f, 0x3b, 0xf2, 0x31, 0x8f, 0x81,
    0x00,
];

const WBITS_10: &[u8] = &[
    0xa1, 0xb8, 0x12, 0x00, 0x20, 0x6e, 0x63, 0xeb, 0xea, 0x9e, 0x42, 0xbd, 0xa8, 0x20, 0x4f, 0x59,
    0x48, 0x08, 0x04, 0xa6, 0x95, 0xae, 0xb2, 0x11, 0x7e, 0xfc, 0x82, 0xb3, 0x97, 0xfe, 0x8c, 0xd5,
    0xd7, 0x28, 0x08, 0x01,
];

const WBITS_17: &[u8] = &[
    0x81, 0x78, 0x16, 0x00, 0x20, 0xa0, 0x1b, 0x4b, 0x75, 0xe6, 0x78, 0xd0, 0x26, 0x28, 0xf8, 0x62,
    0x43, 0x50, 0xc8, 0x22, 0x0d, 0x6a, 0x8b, 0x4b, 0x57, 0x66, 0x23, 0xfc, 0xf1, 0x0b, 0xed, 0xb8,
    0xce, 0x0c, 0xae, 0x33, 0xab, 0xef, 0x51, 0x06, 0x1c,
];

const WBITS_24: &[u8] = &[
    0x1f, 0xf7, 0x02, 0x00, 0x44, 0x6f, 0x78, 0xbd, 0xd3, 0xef, 0x3d, 0x14, 0x9f, 0x50, 0x56, 0x92,
    0x85, 0xe8, 0xd2, 0x60, 0x5b, 0x5a, 0xba, 0x92, 0x8d, 0xf0, 0xe3, 0x17, 0xf0, 0xa2, 0xf8, 0x2a,
    0x7b, 0x8c, 0xc0, 0x58, 0x62, 0xec, 0xb3, 0xcd, 0x05, 0x24,
];

const SIMPLE_4_SYMS: &[u8] = &[
    0x1b, 0x0b, 0x00, 0xf8, 0xa5, 0x83, 0x84, 0x86, 0x88, 0x86, 0x2e, 0xe1, 0x00, 0x99, 0x1c,
];

/// Hand-crafted stream referencing static dictionary word `"time"` (len 4, idx 0) with Appendix B
/// transform 4 (`FermentFirst` + trailing space) -> `"Time "`.
const DICT_TIME_UPPER: &[u8] = &[
    0x82, 0x00, 0x00, 0x00, 0x44, 0x50, 0x08, 0x12, 0x24, 0x01, 0x00,
];

/// Metadata meta-block carrying 3 skipped bytes followed by an empty last meta-block.
const METADATA_THEN_EMPTY: &[u8] = &[
    0x2c, 0x01, 0x78, 0x79, 0x7a, 0x03,
];

/// 14-byte Brotli stream expanding to 2 MiB of zero bytes.
const BROTLI_2MIB_BOMB: &[u8] = &[155, 255, 255, 31, 248, 39, 0, 226, 177, 64, 32, 247, 254, 3];

/// Static-dictionary reference with invalid transform index `121`.
const BAD_TRANSFORM: &[u8] = &[
    0x82, 0x00, 0x00, 0x00, 0x44, 0x50, 0x08, 0x12, 0x2d, 0x01, 0x19,
];

/// Simple 2-symbol prefix code with duplicate symbol `65`.
const BAD_DUPLICATE_SIMPLE_HUFFMAN: &[u8] = &[
    0x02, 0x00, 0x00, 0x00, 0x54, 0x50, 0x10,
];

/// Meta-block header with `MNIBBLES = 5` and a redundant zero high nibble.
const BAD_EXUBERANT_NIBBLE: &[u8] = &[
    0x2a, 0x00, 0x00, 0x00,
];

/// Encodes `data` (`<= 65_536` bytes) as a valid RFC 7932 uncompressed meta-block stream.
fn encode_uncompressed(data: &[u8]) -> Vec<u8> {
    assert!(data.len() <= 65_536);
    let mut out = Vec::with_capacity(data.len() + 8);
    let mut bit_buf = 0u64;
    let mut bit_cnt = 0u32;
    let push = |out: &mut Vec<u8>, buf: &mut u64, cnt: &mut u32, val: u64, n: u32| {
        *buf |= val << *cnt;
        *cnt += n;
        while *cnt >= 8 {
            out.push((*buf & 0xFF) as u8);
            *buf >>= 8;
            *cnt -= 8;
        }
    };
    push(&mut out, &mut bit_buf, &mut bit_cnt, 0, 1); // WBITS = 16
    if !data.is_empty() {
        push(&mut out, &mut bit_buf, &mut bit_cnt, 0, 1); // ISLAST = 0
        push(&mut out, &mut bit_buf, &mut bit_cnt, 0, 2); // MNIBBLES = 4
        push(
            &mut out,
            &mut bit_buf,
            &mut bit_cnt,
            (data.len() - 1) as u64,
            16,
        );
        push(&mut out, &mut bit_buf, &mut bit_cnt, 1, 1); // ISUNCOMPRESSED = 1
        if bit_cnt > 0 {
            out.push((bit_buf & 0xFF) as u8);
            bit_buf = 0;
            bit_cnt = 0;
        }
        out.extend_from_slice(data);
    }
    push(&mut out, &mut bit_buf, &mut bit_cnt, 1, 1); // ISLAST = 1
    push(&mut out, &mut bit_buf, &mut bit_cnt, 1, 1); // ISLASTEMPTY = 1
    if bit_cnt > 0 {
        out.push((bit_buf & 0xFF) as u8);
    }
    out
}

#[test]
fn empty_streams() {
    assert_eq!(decompress(&[0x06]).unwrap(), b"");
    assert_eq!(decompress(&[0x3B]).unwrap(), b"");
    assert_eq!(decompress(METADATA_THEN_EMPTY).unwrap(), b"");
}

#[test]
fn hello_world_and_simple_huffman() {
    assert_eq!(decompress(HELLO_WORLD).unwrap(), b"Hello, world!");
    assert_eq!(decompress(SIMPLE_4_SYMS).unwrap(), b"ABACABADABAC");
}

#[test]
fn uncompressed_metablock() {
    let payload: Vec<u8> = (0..1_024).map(|i| (i * 31 + 17) as u8).collect();
    let encoded = encode_uncompressed(&payload);
    assert_eq!(decompress(&encoded).unwrap(), payload);
    assert_eq!(decompress(&encode_uncompressed(b"")).unwrap(), b"");
}

#[test]
fn repetitive_lz77_and_window_sizes() {
    assert_eq!(
        decompress(REPETITIVE_LZ77).unwrap(),
        b"abracadabra! ".repeat(40)
    );
    assert_eq!(
        decompress(WBITS_10).unwrap(),
        b"Window size ten test payload! ".repeat(20)
    );
    assert_eq!(
        decompress(WBITS_17).unwrap(),
        b"Window size seventeen test payload! ".repeat(20)
    );
    assert_eq!(
        decompress(WBITS_24).unwrap(),
        b"Window size twenty-four test payload! ".repeat(20)
    );
}

#[test]
fn static_dictionary_transforms_and_contexts() {
    assert_eq!(decompress(DICT_TIME_UPPER).unwrap(), b"Time ");
    assert_eq!(
        decompress(STATIC_DICT_TEXT).unwrap(),
        "The documentation of the system is available. This information is from the open-source reference.".as_bytes()
    );
    assert_eq!(
        decompress(UTF8_CONTEXT_TEXT).unwrap(),
        "The documentation of the system is available. This information is from the open reference: café, résumé, naïve, 日本語, and more of the same text.".as_bytes()
    );
    assert_eq!(
        decompress(NPOSTFIX_NDIRECT_TEXT).unwrap(),
        "Alpha Beta Gamma Alpha Beta Gamma Alpha Beta Gamma Alpha Beta Gamma Alpha Beta Gamma Alpha Beta Gamma Alpha Beta Gamma Alpha Beta Gamma Alpha Beta Gamma Alpha Beta Gamma Alpha Beta Gamma Alpha Beta Gamma Alpha Beta Gamma Alpha Beta Gamma Alpha Beta Gamma Alpha Beta Gamma Alpha Beta Gamma Alpha Beta Gamma Alpha Beta Gamma Alpha Beta Gamma Alpha Beta Gamma Alpha Beta Gamma Alpha Beta Gamma Alpha Beta Gamma Alpha Beta Gamma Alpha Beta Gamma Alpha Beta Gamma Alpha Beta Gamma Alpha Beta Gamma Alpha Beta Gamma 0123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789the quick brown fox jumps over the lazy dog. the quick brown fox jumps over the lazy dog. the quick brown fox jumps over the lazy dog. the quick brown fox jumps over the lazy dog. the quick brown fox jumps over the lazy dog. the quick brown fox jumps over the lazy dog. the quick brown fox jumps over the lazy dog. the quick brown fox jumps over the lazy dog. the quick brown fox jumps over the lazy dog. the quick brown fox jumps over the lazy dog. the quick brown fox jumps over the lazy dog. the quick brown fox jumps over the lazy dog. the quick brown fox jumps over the lazy dog. the quick brown fox jumps over the lazy dog. the quick brown fox jumps over the lazy dog. the quick brown fox jumps over the lazy dog. the quick brown fox jumps over the lazy dog. the quick brown fox jumps over the lazy dog. the quick brown fox jumps over the lazy dog. the quick brown fox jumps over the lazy dog. the quick brown fox jumps over the lazy dog. the quick brown fox jumps over the lazy dog. the quick brown fox jumps over the lazy dog. the quick brown fox jumps over the lazy dog. the quick brown fox jumps over the lazy dog. ".as_bytes()
    );
}

/// Parses `NBLTYPESL` from the first compressed meta-block header of a Brotli stream.
fn parse_first_nbltypes_l(stream: &[u8]) -> usize {
    let mut acc = 0u64;
    let mut len = 0u32;
    let mut pos = 0usize;
    let mut read_bits = |n: u32| -> u32 {
        while len < n {
            acc |= u64::from(stream[pos]) << len;
            pos += 1;
            len += 8;
        }
        let val = (acc & ((1u64 << n) - 1)) as u32;
        acc >>= n;
        len -= n;
        val
    };
    if read_bits(1) != 0 && read_bits(3) == 0 {
        let _lo = read_bits(3);
    }
    let is_last = read_bits(1) != 0;
    if is_last {
        assert_eq!(read_bits(1), 0, "expected non-empty last meta-block");
    }
    let mnibbles = read_bits(2) + 4;
    assert!(mnibbles <= 6);
    let _mlen = read_bits(mnibbles * 4);
    if !is_last {
        assert_eq!(read_bits(1), 0, "expected compressed meta-block");
    }
    if read_bits(1) == 0 {
        return 1;
    }
    let nbits = read_bits(3);
    if nbits == 0 {
        return 2;
    }
    1 + ((1u32 << nbits) + read_bits(nbits)) as usize
}

#[test]
fn multi_block_type_literal_switching() {
    assert_eq!(parse_first_nbltypes_l(MULTI_BLOCK_LIT_TYPES), 3);
    let mut expected = Vec::with_capacity(960);
    let mut state = 1u32;
    for alphabet in [b"abcd", b"0123", b"WXYZ"] {
        for _ in 0..320 {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let idx = ((state >> 16) & 0x7FFF) as usize % alphabet.len();
            expected.push(alphabet[idx]);
        }
    }
    assert_eq!(decompress(MULTI_BLOCK_LIT_TYPES).unwrap(), expected);
}

#[test]
fn decompress_into_preserves_prefix_and_reports_consumed() {
    let mut out = b"prefix:".to_vec();
    let consumed = decompress_into(HELLO_WORLD, &mut out, 64).unwrap();
    assert_eq!(consumed, HELLO_WORLD.len());
    assert_eq!(out, b"prefix:Hello, world!");
}

#[test]
fn rejects_truncation_and_empty_input() {
    assert_eq!(decompress(&[]), Err(BrotliError::UnexpectedEof));
    for stream in [HELLO_WORLD, STATIC_DICT_TEXT, DICT_TIME_UPPER, METADATA_THEN_EMPTY] {
        for cut in 0..stream.len() {
            assert_eq!(
                decompress(&stream[..cut]),
                Err(BrotliError::UnexpectedEof),
                "expected UnexpectedEof when truncating at byte {cut}"
            );
        }
    }
}

#[test]
fn rejects_bad_window_bits_padding_and_headers() {
    assert_eq!(decompress(&[0x11]), Err(BrotliError::InvalidWindowBits));
    assert_eq!(
        decompress(&[0x91, 0x00, 0x00]),
        Err(BrotliError::InvalidWindowBits)
    );
    // Non-zero padding bit after ISLASTEMPTY (0x06 | 0x08 = 0x0E).
    assert_eq!(decompress(&[0x0E]), Err(BrotliError::InvalidPadding));
    // Non-zero padding bit before metadata payload.
    let mut bad_meta = METADATA_THEN_EMPTY.to_vec();
    bad_meta[1] |= 0x80;
    assert_eq!(decompress(&bad_meta), Err(BrotliError::InvalidPadding));
    assert_eq!(decompress(BAD_EXUBERANT_NIBBLE), Err(BrotliError::InvalidHeader));
    assert_eq!(
        decompress(BAD_DUPLICATE_SIMPLE_HUFFMAN),
        Err(BrotliError::InvalidHuffmanTree)
    );
    assert_eq!(decompress(BAD_TRANSFORM), Err(BrotliError::InvalidTransform));
}

#[test]
fn rejects_bomb_exceeding_limit() {
    assert_eq!(
        decompress_limit(BROTLI_2MIB_BOMB, 64 * 1024),
        Err(BrotliError::OutputLimitExceeded {
            needed: Some(2 * 1024 * 1024)
        })
    );
    assert_eq!(decompress_limit(BROTLI_2MIB_BOMB, 2 * 1024 * 1024).unwrap().len(), 2 * 1024 * 1024);
}

#[cfg(feature = "std")]
#[test]
fn decompressor_read_adapter_handles_small_chunks_and_limits() {
    use std::io::{self, Read};

    let mut dec = rune_brotli::Decompressor::new(HELLO_WORLD, 4);
    let mut out = Vec::new();
    let mut buf = [0u8; 3];
    loop {
        let n = dec.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
    }
    assert_eq!(out, b"Hello, world!");

    let mut limited = rune_brotli::Decompressor::with_limit(BROTLI_2MIB_BOMB, 4_096, 1_024);
    let mut sink = [0u8; 16];
    let err = limited.read(&mut sink).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    // Retrying after a fatal decode error keeps returning an error rather than EOF.
    assert_eq!(limited.read(&mut sink).unwrap_err().kind(), io::ErrorKind::InvalidData);
}

#[cfg(feature = "std")]
#[test]
fn decompressor_handles_interrupted_would_block_and_input_limits() {
    use std::io::{self, Read};

    struct FlakyReader<'a> {
        data: &'a [u8],
        step: usize,
        offset: usize,
    }

    impl Read for FlakyReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let cur = self.step;
            self.step += 1;
            match cur {
                0 => Err(io::Error::new(io::ErrorKind::Interrupted, "retry 1")),
                1 => {
                    let n = 3.min(buf.len()).min(self.data.len() - self.offset);
                    buf[..n].copy_from_slice(&self.data[self.offset..self.offset + n]);
                    self.offset += n;
                    Ok(n)
                }
                2 => Err(io::Error::new(io::ErrorKind::WouldBlock, "wait 1")),
                3 => Err(io::Error::new(io::ErrorKind::Interrupted, "retry 2")),
                4 => {
                    let n = buf.len().min(self.data.len() - self.offset);
                    buf[..n].copy_from_slice(&self.data[self.offset..self.offset + n]);
                    self.offset += n;
                    Ok(n)
                }
                5 => Err(io::Error::new(io::ErrorKind::WouldBlock, "wait eof probe")),
                6 => Err(io::Error::new(io::ErrorKind::Interrupted, "retry eof probe")),
                _ => Ok(0),
            }
        }
    }

    // Exact compressed-length cap exercises WouldBlock/Interrupted both mid-stream and on EOF probe.
    let flaky = FlakyReader {
        data: HELLO_WORLD,
        step: 0,
        offset: 0,
    };
    let mut dec = rune_brotli::Decompressor::with_limits(flaky, 64, 64, HELLO_WORLD.len());
    let mut out = [0u8; 32];
    assert_eq!(dec.read(&mut out).unwrap_err().kind(), io::ErrorKind::WouldBlock);
    assert_eq!(dec.read(&mut out).unwrap_err().kind(), io::ErrorKind::WouldBlock);
    let n = dec.read(&mut out).unwrap();
    assert_eq!(&out[..n], b"Hello, world!");
    assert_eq!(dec.read(&mut out).unwrap(), 0);

    // Compressed input one byte over the limit fails cleanly and stays failed on retry.
    let mut too_big =
        rune_brotli::Decompressor::with_limits(HELLO_WORLD, 4, 64, HELLO_WORLD.len() - 1);
    assert_eq!(too_big.read(&mut out).unwrap_err().kind(), io::ErrorKind::InvalidData);
    assert_eq!(too_big.read(&mut out).unwrap_err().kind(), io::ErrorKind::InvalidData);

    // Unbounded input source stops at the compressed cap instead of looping forever.
    let mut endless = rune_brotli::Decompressor::with_limit(io::repeat(0), 4_096, 1_024);
    assert_eq!(endless.read(&mut out).unwrap_err().kind(), io::ErrorKind::InvalidData);
}

#[test]
fn rejects_trailing_bytes_while_decompress_into_reports_prefix_len() {
    for (stream, expected) in [
        (b"\x06".as_slice(), b"".as_slice()),
        (HELLO_WORLD, b"Hello, world!".as_slice()),
        (METADATA_THEN_EMPTY, b"".as_slice()),
    ] {
        for suffix in [b"\x00".as_slice(), b"\xDE\xAD".as_slice()] {
            let mut input = Vec::with_capacity(stream.len() + suffix.len());
            input.extend_from_slice(stream);
            input.extend_from_slice(suffix);
            assert_eq!(decompress(&input), Err(BrotliError::InvalidPadding));
            assert_eq!(decompress_limit(&input, 64), Err(BrotliError::InvalidPadding));
            let mut out = b"pre:".to_vec();
            assert_eq!(decompress_into(&input, &mut out, 64), Ok(stream.len()));
            let mut want = b"pre:".to_vec();
            want.extend_from_slice(expected);
            assert_eq!(out, want);
        }
    }
}

#[test]
fn zero_length_static_dict_transform_advances_without_block_count_underflow() {
    // WBITS = 16, ISLAST = 1, MLEN = 1, NBLTYPES{L,I,D} = 1 (all single-block streams),
    // NPOSTFIX = 0, NDIRECT = 0, 1-symbol literal tree [b'Z'], 2-symbol command tree [130, 138]
    // (130: insert 0 / copy 4 with explicit distance; 138: insert 1 / copy 4), 1-symbol distance
    // tree [42] (14 extra bits, offset 32_764). Two zero-length static-dictionary commands
    // (cmd 130, extra 2_052 -> dist 34_817 -> word_id 34_816 = (34 << 10) | 0, Appendix B
    // transform 34 = OmitFirst4 on 4-byte word "time") followed by cmd 138 emitting b'Z'.
    const ZERO_LEN_DICT_SINGLE_BLOCK: &[u8] = &[
        0x02, 0x00, 0x00, 0x00, 0x84, 0x56, 0x09, 0xa2, 0x48, 0xa8, 0x08, 0x10, 0x04, 0x48,
    ];
    assert_eq!(parse_first_nbltypes_l(ZERO_LEN_DICT_SINGLE_BLOCK), 1);
    assert_eq!(decompress(ZERO_LEN_DICT_SINGLE_BLOCK).unwrap(), b"Z");
    let mut out = Vec::new();
    assert_eq!(
        decompress_into(ZERO_LEN_DICT_SINGLE_BLOCK, &mut out, 8),
        Ok(ZERO_LEN_DICT_SINGLE_BLOCK.len())
    );
    assert_eq!(out, b"Z");
}

#[cfg(feature = "std")]
#[test]
fn decompressor_rejects_trailing_bytes_and_overreporting_reader() {
    use std::io::{self, Read};

    let mut trailing = HELLO_WORLD.to_vec();
    trailing.push(0x00);
    let mut dec = rune_brotli::Decompressor::new(trailing.as_slice(), 4);
    let mut out = [0u8; 32];
    assert_eq!(dec.read(&mut out).unwrap_err().kind(), io::ErrorKind::InvalidData);
    assert_eq!(dec.read(&mut out).unwrap_err().kind(), io::ErrorKind::InvalidData);

    struct OverreportingReader {
        report: usize,
        calls: usize,
    }

    impl Read for OverreportingReader {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            self.calls += 1;
            Ok(self.report)
        }
    }

    for (buf_size, max_compressed, report) in [(4, 16, 5), (8, 4, 100_000), (4, 0, 2)] {
        let reader = OverreportingReader { report, calls: 0 };
        let mut dec = rune_brotli::Decompressor::with_limits(reader, buf_size, 64, max_compressed);
        assert_eq!(dec.read(&mut out).unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(dec.get_ref().calls, 1);
        // InvalidData over-read errors latch without re-invoking the inner reader.
        assert_eq!(dec.read(&mut out).unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(dec.get_ref().calls, 1);
    }
}

/// Single-symbol 0-bit uniform literal streams expanding to 1, 17, and 100 `'Q'` bytes.
const SINGLE_SYM_Q_1: &[u8] = &[0x02, 0x00, 0x00, 0x00, 0x44, 0x54, 0x28, 0x12, 0x00];
const SINGLE_SYM_Q_17: &[u8] = &[0x02, 0x02, 0x00, 0x00, 0x44, 0x54, 0x28, 0x14, 0xc0];
const SINGLE_SYM_Q_100: &[u8] = &[0x62, 0x0c, 0x00, 0x00, 0x44, 0x54, 0xe8, 0x14, 0x80, 0x00];

/// Complex uniform literal tree containing code lengths 1..=14 plus two 15-bit subtable codes
/// (`'O'` and `'P'`), exercising 2-literal pairs with 15+15=30-bit drains, odd/even lengths, and
/// the `< 30`-bit near-EOF fallback.
const DEEP_HUFF_15BIT_1: &[u8] = &[
    0x02, 0x00, 0x00, 0x80, 0x50, 0x55, 0x44, 0x55, 0x55, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0xc4, 0xa2, 0xe6, 0x91, 0xd5, 0xb3,
    0xf7, 0x1f, 0x8a, 0x04, 0xf0, 0xff, 0x03,
];
const DEEP_HUFF_15BIT_2: &[u8] = &[
    0x22, 0x00, 0x00, 0x80, 0x50, 0x55, 0x44, 0x55, 0x55, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0xc4, 0xa2, 0xe6, 0x91, 0xd5, 0xb3,
    0xf7, 0x1f, 0x92, 0x04, 0xf0, 0xff, 0xfb, 0xff, 0x01,
];
const DEEP_HUFF_15BIT_16: &[u8] = &[
    0xe2, 0x01, 0x00, 0x80, 0x50, 0x55, 0x44, 0x55, 0x55, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0xc4, 0xa2, 0xe6, 0x91, 0xd5, 0xb3,
    0xf7, 0x1f, 0x0a, 0x05, 0xe0, 0xff, 0xef, 0xff, 0xf7, 0xff, 0xff, 0xff, 0xfb, 0xf7, 0xf7, 0xff,
    0xfb, 0xff, 0xfd, 0x7f, 0xff, 0x7f, 0xff, 0xfe, 0x1a,
];
const DEEP_HUFF_15BIT_17: &[u8] = &[
    0x02, 0x02, 0x00, 0x80, 0x50, 0x55, 0x44, 0x55, 0x55, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0xc4, 0xa2, 0xe6, 0x91, 0xd5, 0xb3,
    0xf7, 0x1f, 0x0a, 0x05, 0xf0, 0xff, 0xef, 0xff, 0xf7, 0xff, 0xff, 0xff, 0xfb, 0xf7, 0xf7, 0xff,
    0xfb, 0xff, 0xfd, 0x7f, 0xff, 0x7f, 0xff, 0xfe, 0xda, 0xff, 0x0f,
];

/// Short 2-symbol (13 B -> 17 B) and 4-symbol (27 B -> 65 B) uniform compressed streams with odd
/// literal counts spanning the 8-byte `BitReader::refill` tail boundary.
const UNIFORM_2SYM_17: &[u8] = &[
    0x02, 0x02, 0x00, 0x00, 0x14, 0x4c, 0x4c, 0x28, 0x14, 0xc0, 0xcd, 0x51, 0x01,
];
const UNIFORM_ODD_65: &[u8] = &[
    0x1f, 0x40, 0x00, 0x00, 0xa0, 0xc3, 0xc4, 0xc6, 0xc8, 0x0c, 0xc0, 0xc1, 0x58, 0x10, 0x89, 0x49,
    0x62, 0x80, 0x3b, 0x6d, 0xca, 0xb9, 0x9c, 0x27, 0xc9, 0x72, 0x30,
];

/// `NBLTYPESL = 3`, 4 literal trees: type 0 maps uniformly to non-zero tree 2 (`{0x01, 0x10}`),
/// type 1 uses non-uniform `SIGNED` context (`ctx 10 -> 'X'`, `ctx 8 -> 'Z'`, else `'Y'`), and
/// type 2 is uniformly mapped to single-symbol tree 0 (`'X'`). Switches mid-`insert_len` across
/// lengths `[1, 1, 7, 2, 6, 2, 1]` followed by a 5-byte copy at distance 6.
const UNIFORM_TO_SIGNED_SWITCH: &[u8] = &[
    0x02, 0x03, 0x60, 0x34, 0x34, 0x6a, 0x10, 0xc4, 0x00, 0x00, 0xde, 0xd4, 0xe4, 0xaa, 0xaa, 0xaa,
    0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0x54, 0x55, 0x17,
    0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x01, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x08, 0xac, 0xc8,
    0xaa, 0x00, 0x88, 0xd0, 0x8a, 0x89, 0x42, 0x92, 0x40, 0x25, 0x45, 0x9b, 0x54, 0x10,
];

/// Same 3-type context map as [`UNIFORM_TO_SIGNED_SWITCH`], switching type `0 -> 0 -> 1` with
/// exact 1-byte blocks (`0x10`, `0x01`, then `SIGNED` `'X'`), ending on an exact block boundary.
const SAME_TYPE_SWITCH_P1_P2: &[u8] = &[
    0x42, 0x00, 0x60, 0x34, 0x34, 0x6a, 0x10, 0xc4, 0x00, 0x00, 0xde, 0xd4, 0xe4, 0xaa, 0xaa, 0xaa,
    0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0x54, 0x55, 0x17,
    0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x01, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x08, 0xac, 0xc8,
    0xaa, 0x00, 0x88, 0xd0, 0x0a, 0x4d, 0x02, 0x28, 0x08, 0x00,
];

/// Two non-uniform literal block types switching `LSB6 (4) -> MSB6 (3) -> LSB6 (2)` mid-insert.
const NONUNIFORM_LSB6_MSB6_SWITCH: &[u8] = &[
    0x02, 0x01, 0x20, 0x9a, 0x5c, 0x80, 0x01, 0x28, 0x94, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x44, 0x50, 0x40, 0x85, 0x2e, 0x01, 0x44,
    0x02,
];

/// `NBLTYPESI = 2` stream switching command trees mid-meta-block with uniform literal runs directly
/// preceding both an implicit-distance copy and an overlapping distance-2 copy.
const CMD_BLOCK_SWITCH: &[u8] = &[
    0x62, 0x02, 0x40, 0x34, 0xb9, 0x00, 0x00, 0x80, 0xaa, 0x22, 0xaa, 0xaa, 0x02, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x11, 0x11, 0x11,
    0x11, 0x11, 0x11, 0x11, 0x91, 0x10, 0x21, 0x68, 0x09, 0x08, 0x90, 0x78, 0x88, 0x9a, 0x47, 0x06,
];

/// Two compressed meta-blocks: the first emits `[0x10, 0x01]` via a uniform literal tree, and the
/// second uses `SIGNED` context (`ctx 10 -> 'X'`, else `'Y'`) carrying `p1`/`p2` across the
/// meta-block boundary.
const MULTI_METABLOCK_P1_P2: &[u8] = &[
    0x10, 0x00, 0x00, 0x00, 0x54, 0x00, 0x44, 0x48, 0x12, 0x40, 0x11, 0x00, 0x00, 0xe0, 0x50, 0xfe,
    0xef, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x13, 0x58, 0x91, 0x15, 0x92, 0x04, 0x00,
];

#[test]
fn uniform_literals_single_symbol_deep_pairs_and_odd_tails() {
    assert_eq!(decompress(SINGLE_SYM_Q_1).unwrap(), b"Q");
    assert_eq!(decompress(SINGLE_SYM_Q_17).unwrap(), b"Q".repeat(17));
    assert_eq!(decompress(SINGLE_SYM_Q_100).unwrap(), b"Q".repeat(100));
    assert_eq!(
        decompress_limit(SINGLE_SYM_Q_100, 99),
        Err(BrotliError::OutputLimitExceeded { needed: Some(100) })
    );

    assert_eq!(decompress(DEEP_HUFF_15BIT_1).unwrap(), b"O");
    assert_eq!(decompress(DEEP_HUFF_15BIT_2).unwrap(), b"OO");
    assert_eq!(decompress(DEEP_HUFF_15BIT_16).unwrap(), b"OOPPAIHOONPAIHBC");
    assert_eq!(decompress(DEEP_HUFF_15BIT_17).unwrap(), b"OOPPAIHOONPAIHBCO");
    assert_eq!(decompress(UNIFORM_2SYM_17).unwrap(), b"10110011100010101");
    assert_eq!(
        decompress(UNIFORM_ODD_65).unwrap(),
        b"adcbdcbacbadbadcadcbdcbacbadbadcadcbdcbacbadbadcadcbdcbacbadbadca"
    );
}

#[test]
fn literal_and_command_block_switches_preserve_p1_p2_and_prefix_isolation() {
    let want_switch = b"\x01Z\x01\x01\x10\x01\x01\x10\x01XYXXXXXX\x10\x01XXXX\x10\x01";
    assert_eq!(parse_first_nbltypes_l(UNIFORM_TO_SIGNED_SWITCH), 3);
    assert_eq!(decompress(UNIFORM_TO_SIGNED_SWITCH).unwrap(), want_switch);

    // Non-zero pre-existing prefix must not leak into `p2` after a 1-byte uniform run.
    let mut prefixed = b"\xFF\xFE\x7F".to_vec();
    assert_eq!(
        decompress_into(UNIFORM_TO_SIGNED_SWITCH, &mut prefixed, 64),
        Ok(UNIFORM_TO_SIGNED_SWITCH.len())
    );
    let mut want_prefixed = b"\xFF\xFE\x7F".to_vec();
    want_prefixed.extend_from_slice(want_switch);
    assert_eq!(prefixed, want_prefixed);

    assert_eq!(decompress(SAME_TYPE_SWITCH_P1_P2).unwrap(), b"\x10\x01X");
    assert_eq!(decompress(NONUNIFORM_LSB6_MSB6_SWITCH).unwrap(), b"APAPPPPAP");
    assert_eq!(decompress(CMD_BLOCK_SWITCH).unwrap(), b"ABCDABCDEFGHIJIJIJIJ");
    assert_eq!(decompress(MULTI_METABLOCK_P1_P2).unwrap(), b"\x10\x01XY");

    // Prefix `0x01` would select context 1 (`'P'`) if leaked into the first `LSB6` literal.
    let mut nu_out = vec![0x01, 0x01];
    assert_eq!(
        decompress_into(NONUNIFORM_LSB6_MSB6_SWITCH, &mut nu_out, 32),
        Ok(NONUNIFORM_LSB6_MSB6_SWITCH.len())
    );
    assert_eq!(nu_out, b"\x01\x01APAPPPPAP");
}

#[test]
fn uniform_and_switch_streams_reject_every_byte_truncation() {
    for stream in [
        SINGLE_SYM_Q_1,
        SINGLE_SYM_Q_17,
        SINGLE_SYM_Q_100,
        DEEP_HUFF_15BIT_1,
        DEEP_HUFF_15BIT_2,
        DEEP_HUFF_15BIT_16,
        DEEP_HUFF_15BIT_17,
        UNIFORM_2SYM_17,
        UNIFORM_ODD_65,
        UNIFORM_TO_SIGNED_SWITCH,
        SAME_TYPE_SWITCH_P1_P2,
        NONUNIFORM_LSB6_MSB6_SWITCH,
        CMD_BLOCK_SWITCH,
        MULTI_METABLOCK_P1_P2,
    ] {
        for cut in 0..stream.len() {
            assert_eq!(
                decompress(&stream[..cut]),
                Err(BrotliError::UnexpectedEof),
                "expected UnexpectedEof truncating stream of len {} at byte {cut}",
                stream.len()
            );
        }
    }
}

struct TestBitWriter {
    out: Vec<u8>,
    acc: u64,
    cnt: u32,
}

impl TestBitWriter {
    fn new() -> Self {
        Self {
            out: Vec::new(),
            acc: 0,
            cnt: 0,
        }
    }

    fn put(&mut self, val: u64, n: u32) {
        assert!(n <= 24);
        self.acc |= val << self.cnt;
        self.cnt += n;
        while self.cnt >= 8 {
            self.out.push((self.acc & 0xFF) as u8);
            self.acc >>= 8;
            self.cnt -= 8;
        }
    }

    fn put_simple_tree(&mut self, alphabet_bits: u32, syms: &[u16]) {
        self.put(1, 2); // HSKIP = 1 (simple prefix code)
        self.put((syms.len() - 1) as u64, 2);
        for &sym in syms {
            self.put(u64::from(sym), alphabet_bits);
        }
        if syms.len() == 4 {
            self.put(0, 1); // balanced 2-bit tree-select shape
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.cnt > 0 {
            self.out.push((self.acc & 0xFF) as u8);
        }
        self.out
    }
}

fn cmd_for_insert_only(len: usize) -> (u16, u32, u32) {
    const BANDS: &[(usize, u32, u16)] = &[
        (1, 0, 1),
        (2, 0, 2),
        (3, 0, 3),
        (4, 0, 4),
        (5, 0, 5),
        (6, 1, 6),
        (8, 1, 7),
        (10, 2, 8),
        (14, 2, 9),
        (18, 3, 10),
        (26, 3, 11),
        (34, 4, 12),
    ];
    for &(base, extra, idx) in BANDS {
        if len >= base && len < base + (1usize << extra) {
            let cmd = if idx < 8 {
                idx << 3
            } else {
                (4 << 6) | ((idx - 8) << 3)
            };
            return (cmd, extra, (len - base) as u32);
        }
    }
    panic!("unsupported literal-only insert length {len}");
}

/// Encodes a single-meta-block compressed RFC 7932 stream using two balanced 4-symbol literal
/// trees selected by `mask` under literal context `mode` (`0..=3`) for `len` in `1..=37`.
fn encode_two_tree_context(
    mode: u8,
    mask: u64,
    trees: [[u8; 4]; 2],
    raw_codes: u128,
    len: usize,
) -> Vec<u8> {
    let mut bw = TestBitWriter::new();
    bw.put(0, 1); // WBITS = 16
    bw.put(1, 1); // ISLAST = 1
    bw.put(0, 1); // ISLASTEMPTY = 0
    bw.put(0, 2); // MNIBBLES = 4
    bw.put((len - 1) as u64, 16);
    bw.put(0, 3); // NBLTYPESL = NBLTYPESI = NBLTYPESD = 1
    bw.put(0, 6); // NPOSTFIX = NDIRECT = 0
    bw.put(u64::from(mode), 2);
    bw.put(1, 1); // NTREESL = 2 (VarLenUint8 = 1)
    bw.put(0, 3);
    bw.put(0, 1); // RLEMAX = 0
    bw.put_simple_tree(1, &[0, 1]);
    for ctx in 0..64u32 {
        bw.put((mask >> ctx) & 1, 1);
    }
    bw.put(0, 1); // IMTF = 0
    bw.put(0, 1); // NTREESD = 1
    for tree in trees {
        bw.put_simple_tree(8, &tree.map(u16::from));
    }
    let (cmd, extra_bits, extra_val) = cmd_for_insert_only(len);
    bw.put_simple_tree(10, &[cmd]);
    bw.put_simple_tree(6, &[0]);
    if extra_bits > 0 {
        bw.put(u64::from(extra_val), extra_bits);
    }
    for i in 0..len {
        bw.put(((raw_codes >> (2 * i)) & 3) as u64, 2);
    }
    bw.finish()
}

/// Two-tree `SIGNED` context-mapped streams whose trees carry code lengths 1..=14 plus two 15-bit
/// codes, exercising consecutive 15+15+15 = 45-bit triples, an 8/9/14-bit subtable triple, and
/// lengths 15..=18 across multiple 64-bit `BitReader::refill` boundaries.
const DEEP_CONTEXT_15BIT_15: &[u8] = &[
    0xc2, 0x01, 0x00, 0xc0, 0xa1, 0x04, 0x18, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0xaa, 0x22,
    0xaa, 0xaa, 0x42, 0x62, 0x51, 0xf3, 0xc8, 0xea, 0xd9, 0xfb, 0xa7, 0xaa, 0x88, 0xaa, 0xaa, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x90, 0x58, 0xd4, 0x3c, 0xb2, 0x7a, 0xf6, 0xfe, 0x03,
    0xa1, 0x00, 0xfa, 0xff, 0xfd, 0xff, 0xff, 0x7f, 0xff, 0xff, 0xff, 0xdf, 0xff, 0xff, 0xff, 0xf7,
    0xff, 0xff, 0xff, 0xfd, 0xfd, 0xfb, 0xff, 0xfe, 0x7f, 0xff, 0xff, 0xff, 0x1f,
];
const DEEP_CONTEXT_15BIT_16: &[u8] = &[
    0xe2, 0x01, 0x00, 0xc0, 0xa1, 0x04, 0x18, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0xaa, 0x22,
    0xaa, 0xaa, 0x42, 0x62, 0x51, 0xf3, 0xc8, 0xea, 0xd9, 0xfb, 0xa7, 0xaa, 0x88, 0xaa, 0xaa, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x90, 0x58, 0xd4, 0x3c, 0xb2, 0x7a, 0xf6, 0xfe, 0x03,
    0xa1, 0x00, 0xfc, 0xff, 0xfd, 0xff, 0xff, 0x7f, 0xff, 0xff, 0xff, 0xdf, 0xff, 0xff, 0xff, 0xf7,
    0xff, 0xff, 0xff, 0xfd, 0xfd, 0xfb, 0xff, 0xfe, 0x7f, 0xff, 0xff, 0xff, 0xdf, 0xff, 0x1f,
];
const DEEP_CONTEXT_15BIT_17: &[u8] = &[
    0x02, 0x02, 0x00, 0xc0, 0xa1, 0x04, 0x18, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0xaa, 0x22,
    0xaa, 0xaa, 0x42, 0x62, 0x51, 0xf3, 0xc8, 0xea, 0xd9, 0xfb, 0xa7, 0xaa, 0x88, 0xaa, 0xaa, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x90, 0x58, 0xd4, 0x3c, 0xb2, 0x7a, 0xf6, 0xfe, 0x03,
    0xa1, 0x00, 0xfe, 0xff, 0xfd, 0xff, 0xff, 0x7f, 0xff, 0xff, 0xff, 0xdf, 0xff, 0xff, 0xff, 0xf7,
    0xff, 0xff, 0xff, 0xfd, 0xfd, 0xfb, 0xff, 0xfe, 0x7f, 0xff, 0xff, 0xff, 0xdf, 0xff, 0xff, 0xff,
    0x07,
];
const DEEP_CONTEXT_15BIT_18: &[u8] = &[
    0x22, 0x02, 0x00, 0xc0, 0xa1, 0x04, 0x18, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0xaa, 0x22,
    0xaa, 0xaa, 0x42, 0x62, 0x51, 0xf3, 0xc8, 0xea, 0xd9, 0xfb, 0xa7, 0xaa, 0x88, 0xaa, 0xaa, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x90, 0x58, 0xd4, 0x3c, 0xb2, 0x7a, 0xf6, 0xfe, 0x03,
    0xa2, 0x00, 0xf0, 0xff, 0xfb, 0xff, 0xff, 0xff, 0xfe, 0xff, 0xff, 0xbf, 0xff, 0xff, 0xff, 0xef,
    0xff, 0xff, 0xff, 0xfb, 0xfb, 0xf7, 0xff, 0xfd, 0xff, 0xfe, 0xff, 0xff, 0xbf, 0xff, 0xff, 0xff,
    0xef, 0xff, 0x0f,
];
const DEEP_CONTEXT_15BIT_EXPECTED: [u8; 18] = [
    14, 31, 30, 15, 14, 31, 30, 15, 14, 23, 24, 13, 14, 31, 30, 15, 14, 31,
];

/// Two-tree `LSB6` stream mixing a 1-symbol 0-bit tree (`'A'`) with a 2-symbol tree (`{'B', 'C'}`).
const ZERO_BIT_MIXED_CTX: &[u8] = &[
    0x62, 0x02, 0x00, 0x00, 0xa1, 0x54, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x25, 0x82, 0x4a,
    0x68, 0x28, 0x20, 0x0a, 0x40, 0xda, 0x36,
];

/// 4-byte truncated compressed meta-block header declaring the maximum `MLEN = 16 MiB`.
const HUGE_MLEN_TRUNCATED: &[u8] = &[0xf2, 0xff, 0xff, 0x1f];

#[test]
fn context_mapped_literal_runs_all_modes_lengths_1_to_37_and_prefix_isolation() {
    const TREES: [[u8; 4]; 2] = [[1, 32, 48, 97], [33, 65, 129, 240]];
    const MASK: u64 = 0x9669_A55A_3CC3_5AA5;
    const RAW_CODES: u128 = 0x015a_b8b2_1697_87c6_b202;
    const CASES: [(u8, [u8; 37]); 4] = [
        (0, [
            65, 1, 1, 1, 32, 1, 97, 65, 32, 48, 33, 240, 240, 129, 1, 32, 97, 129, 48, 65, 32, 48,
            129, 1, 32, 1, 97, 65, 1, 32, 97, 65, 32, 32, 48, 129, 48,
        ]),
        (1, [
            65, 33, 1, 33, 32, 1, 240, 65, 65, 129, 1, 240, 240, 129, 1, 65, 240, 129, 48, 65, 65,
            129, 48, 33, 32, 1, 240, 65, 33, 32, 97, 32, 32, 32, 48, 129, 48,
        ]),
        (2, [
            65, 33, 33, 1, 32, 1, 240, 65, 32, 48, 1, 240, 240, 129, 1, 65, 240, 129, 48, 32, 32,
            48, 48, 1, 65, 33, 240, 32, 1, 65, 240, 65, 32, 32, 48, 48, 48,
        ]),
        (3, [
            65, 1, 33, 33, 32, 1, 97, 32, 32, 48, 1, 97, 97, 129, 33, 32, 97, 129, 129, 65, 65,
            129, 129, 33, 32, 1, 97, 32, 1, 32, 240, 32, 65, 65, 129, 129, 129,
        ]),
    ];
    for (mode, expected) in CASES {
        for len in 1..=37 {
            let stream = encode_two_tree_context(mode, MASK, TREES, RAW_CODES, len);
            assert_eq!(
                decompress(&stream).unwrap(),
                &expected[..len],
                "mode {mode} len {len}"
            );
            // Prefix `0x20, 0x20` flips byte-0 tree selection in all four modes if leaked.
            let mut out = vec![0x20, 0x20];
            assert_eq!(decompress_into(&stream, &mut out, 64), Ok(stream.len()));
            assert_eq!(&out[..2], &[0x20, 0x20]);
            assert_eq!(&out[2..], &expected[..len], "prefixed mode {mode} len {len}");
        }
    }

    assert_eq!(decompress(ZERO_BIT_MIXED_CTX).unwrap(), b"ABACBACCBACCBACCBACC");
    let mut mixed = vec![0x01];
    assert_eq!(
        decompress_into(ZERO_BIT_MIXED_CTX, &mut mixed, 64),
        Ok(ZERO_BIT_MIXED_CTX.len())
    );
    assert_eq!(mixed, b"\x01ABACBACCBACCBACCBACC");
    for cut in 0..ZERO_BIT_MIXED_CTX.len() {
        assert_eq!(decompress(&ZERO_BIT_MIXED_CTX[..cut]), Err(BrotliError::UnexpectedEof));
    }
}

#[test]
fn deep_15bit_context_literals_refill_and_mid_triple_eof() {
    for (stream, len) in [
        (DEEP_CONTEXT_15BIT_15, 15usize),
        (DEEP_CONTEXT_15BIT_16, 16),
        (DEEP_CONTEXT_15BIT_17, 17),
        (DEEP_CONTEXT_15BIT_18, 18),
    ] {
        assert_eq!(decompress(stream).unwrap(), &DEEP_CONTEXT_15BIT_EXPECTED[..len]);
        // `0x01, 0x01` maps to SIGNED context 9 (tree 1) instead of context 0 (tree 0) if leaked.
        let mut prefixed = vec![0x01, 0x01];
        assert_eq!(decompress_into(stream, &mut prefixed, 64), Ok(stream.len()));
        assert_eq!(&prefixed[..2], &[0x01, 0x01]);
        assert_eq!(&prefixed[2..], &DEEP_CONTEXT_15BIT_EXPECTED[..len]);
    }

    const PARTIAL_AT_CUT_53: [usize; 30] = [
        1, 1, 2, 2, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 10, 11, 11, 12, 12, 13, 14, 14, 15, 15, 16,
        16, 17, 17,
    ];
    for cut in 0..DEEP_CONTEXT_15BIT_18.len() {
        let mut out = vec![0x01, 0x01];
        assert_eq!(
            decompress_into(&DEEP_CONTEXT_15BIT_18[..cut], &mut out, 64),
            Err(BrotliError::UnexpectedEof),
            "cut {cut}"
        );
        let want_emitted = if cut < 53 { 0 } else { PARTIAL_AT_CUT_53[cut - 53] };
        assert_eq!(&out[..2], &[0x01, 0x01]);
        assert_eq!(
            &out[2..],
            &DEEP_CONTEXT_15BIT_EXPECTED[..want_emitted],
            "partial output mismatch at cut {cut}"
        );
    }
}

#[test]
fn huge_mlen_tiny_input_rejects_limit_and_bounds_prereservation() {
    assert_eq!(
        decompress_limit(HUGE_MLEN_TRUNCATED, 64 * 1024),
        Err(BrotliError::OutputLimitExceeded {
            needed: Some(16 * 1024 * 1024),
        })
    );

    let mut out = Vec::new();
    assert_eq!(
        decompress_into(HUGE_MLEN_TRUNCATED, &mut out, usize::MAX),
        Err(BrotliError::UnexpectedEof)
    );
    assert!(out.is_empty());
    assert!(out.capacity() <= 8_192, "unexpected capacity {}", out.capacity());

    let mut prefixed = vec![0xAAu8; 65_536];
    prefixed.shrink_to_fit();
    let cap_before = prefixed.capacity();
    assert_eq!(
        decompress_into(HUGE_MLEN_TRUNCATED, &mut prefixed, usize::MAX),
        Err(BrotliError::UnexpectedEof)
    );
    assert_eq!(prefixed.len(), 65_536);
    assert!(
        prefixed.capacity() <= cap_before + 8_192,
        "unexpected prefixed capacity {} (before {cap_before})",
        prefixed.capacity()
    );
}
