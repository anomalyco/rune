//! RFC 8878 Zstandard and `xxHash64` conformance, interoperability, round-trip, and adversarial
//! rejection tests for `rune-zstd`.

use rune_zstd::{
    DecodeLimits, DecodeScratch, EncodeOptions, EncodeScratch, FrameHeader, XxHash64, ZstdError,
    compress, compress_with_options, compress_with_scratch, decompress, decompress_into,
    decompress_limit, decompress_single_frame, decompress_with_limits, is_zstd, parse_frame_header,
    xxhash64,
};

const CANONICAL_EMPTY: [u8; 9] = [0x28, 0xB5, 0x2F, 0xFD, 0x20, 0x00, 0x01, 0x00, 0x00];

// Reference frames verified against the upstream libzstd decoder.
const FSE_HUFF_FRAME: &[u8] = &[
    40, 181, 47, 253, 32, 16, 117, 0, 0, 2, 129, 2, 5, 176, 216, 3, 208, 24, 31, 116, 7, 13, 0,
];
const HUFF_4STREAM_TREELESS_FRAME: &[u8] = &[
    40, 181, 47, 253, 32, 24, 140, 0, 0, 6, 65, 3, 131, 33, 1, 1, 0, 1, 0, 1, 0, 31, 55, 99, 103,
    0, 53, 0, 0, 131, 128, 0, 143, 41, 0,
];
const CUSTOM_FSE_REPEAT_FRAME: &[u8] = &[
    40, 181, 47, 253, 0, 0, 92, 2, 0, 32, 65, 66, 67, 68, 2, 168, 81, 16, 99, 140, 49, 198, 24, 99,
    12, 33, 196, 24, 99, 102, 102, 134, 70, 146, 4, 0, 32, 132, 16, 66, 102, 70, 68, 68, 68, 68,
    36, 73, 2, 0, 33, 20, 196, 24, 99, 140, 33, 132, 16, 66, 8, 33, 132, 16, 66, 8, 33, 68, 68, 68,
    68, 68, 68, 68, 68, 36, 9, 0, 0, 184, 0, 224, 46, 17, 53, 0, 0, 0, 1, 252, 4, 14, 8,
];
const REPEAT_OFFSETS_FRAME: &[u8] = &[
    40, 181, 47, 253, 0, 0, 213, 0, 0, 80, 65, 66, 67, 68, 69, 70, 71, 72, 120, 121, 6, 0, 47, 0,
    46, 0, 0, 0, 23, 56, 0, 176, 192, 141, 3,
];
const ZERO_REPEAT_OFFSET_FRAME: &[u8] = &[
    40, 181, 47, 253, 0, 0, 32, 0, 0, 65, 65, 65, 65, 61, 0, 0, 0, 1, 84, 0, 1, 0, 3,
];
const HUFF_4STREAM_REGEN5_FRAME: &[u8] = &[
    40, 181, 47, 253, 0, 0, 133, 0, 0, 86, 0, 3, 128, 16, 1, 0, 1, 0, 1, 0, 1, 1, 1, 1, 0,
];

// Frames produced directly by libzstd (covering predefined/custom FSE, RLE, and 4-stream Huffman
// with FSE-compressed weights).
const LIBZSTD_FOX_20: &[u8] = &[
    40, 181, 47, 253, 96, 132, 2, 181, 1, 0, 212, 2, 84, 104, 101, 32, 113, 117, 105, 99, 107, 32,
    98, 114, 111, 119, 110, 32, 102, 111, 120, 32, 106, 117, 109, 112, 115, 32, 111, 118, 101, 114,
    32, 116, 104, 101, 32, 108, 97, 122, 121, 32, 100, 111, 103, 46, 32, 1, 0, 165, 10, 43, 85, 6,
];
const LIBZSTD_SKEWED_6: &[u8] = &[
    40, 181, 47, 253, 96, 74, 0, 125, 1, 0, 232, 97, 97, 97, 97, 97, 98, 98, 98, 99, 99, 100, 95,
    101, 102, 102, 102, 103, 103, 104, 95, 105, 106, 106, 106, 107, 107, 108, 95, 95, 6, 32, 208,
    98, 62, 16, 90, 101, 88, 80, 8, 96, 148, 25, 92, 208, 191,
];
const LIBZSTD_PROSE: &[u8] = &[
    40, 181, 47, 253, 32, 162, 221, 2, 0, 100, 3, 97, 108, 112, 104, 97, 32, 98, 101, 116, 97, 32,
    103, 97, 109, 109, 97, 32, 100, 101, 108, 116, 97, 32, 101, 112, 115, 105, 108, 111, 110, 32,
    122, 101, 116, 104, 105, 111, 107, 97, 112, 112, 97, 32, 108, 97, 109, 98, 100, 98, 103, 97,
    109, 109, 97, 13, 0, 107, 216, 162, 41, 226, 86, 39, 226, 112, 65, 84, 14, 78, 24, 192, 82,
    130, 141, 98, 136, 21, 14, 166, 6, 72, 53, 128, 157, 18, 213, 120, 54, 1,
];
const LIBZSTD_HUFF_500: &[u8] = &[
    40, 181, 47, 253, 96, 244, 0, 237, 7, 0, 182, 220, 54, 13, 208, 21, 14, 233, 136, 100, 106, 6,
    73, 13, 0, 224, 34, 49, 0, 50, 0, 49, 0, 21, 110, 21, 25, 89, 142, 169, 62, 118, 83, 143, 34,
    252, 28, 203, 89, 90, 6, 173, 28, 63, 246, 8, 255, 236, 192, 157, 131, 186, 97, 251, 228, 173,
    33, 190, 44, 249, 233, 57, 179, 7, 216, 68, 159, 17, 42, 35, 24, 44, 163, 112, 33, 22, 50, 181,
    93, 36, 155, 229, 9, 46, 51, 10, 235, 241, 174, 64, 222, 74, 193, 231, 50, 23, 187, 139, 146,
    123, 206, 104, 140, 155, 38, 130, 172, 12, 160, 142, 204, 4, 27, 148, 145, 46, 253, 4, 36, 193,
    83, 94, 223, 37, 194, 73, 215, 38, 139, 121, 57, 138, 253, 67, 100, 141, 119, 220, 147, 110,
    195, 65, 186, 78, 224, 203, 106, 157, 159, 201, 39, 216, 135, 21, 176, 207, 111, 156, 131, 34,
    95, 12, 253, 83, 164, 226, 18, 142, 107, 173, 1, 19, 39, 99, 10, 148, 38, 162, 240, 57, 83, 32,
    68, 115, 132, 225, 185, 235, 112, 77, 218, 52, 221, 128, 137, 9, 238, 248, 210, 89, 176, 2,
    227, 127, 204, 69, 112, 194, 97, 16, 10, 119, 116, 243, 127, 68, 19, 69, 55, 38, 202, 7, 10, 0,
    114, 200, 40, 198, 13, 104, 137, 80, 49, 27, 165, 158, 133, 211, 91, 160, 194, 17, 197, 126,
    34, 226, 200, 44, 64, 191, 130, 112, 6,
];

fn make_prng_bytes(len: usize, mut seed: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        out.push(seed as u8);
    }
    out
}

fn make_skewed_500() -> Vec<u8> {
    const ALPHA: &[u8] = b"eeeeeeeeetttttttaaaaaaoooooonnnnnniiiiiiirrrrrssssshhhhdlcu";
    let mut seed: u32 = 0xCAFE_BABE;
    let mut out = Vec::with_capacity(500);
    for _ in 0..500 {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        out.push(ALPHA[(seed as usize) % ALPHA.len()]);
    }
    out
}

fn make_skippable(magic: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&magic.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

fn push_block_header(out: &mut Vec<u8>, last: bool, kind: u32, size: usize) {
    let bh = u32::from(last) | (kind << 1) | ((size as u32) << 3);
    out.extend_from_slice(&[bh as u8, (bh >> 8) as u8, (bh >> 16) as u8]);
}

#[test]
fn xxhash64_known_vectors_and_streaming() {
    const PRIME_SEED: u64 = 0x9E37_79B1;
    assert_eq!(xxhash64(b"", 0), 0xEF46_DB37_51D8_E999);
    assert_eq!(xxhash64(b"", PRIME_SEED), 0xAC75_FDA2_929B_17EF);
    assert_eq!(xxhash64(b"abc", 0), 0x44BC_2CF5_AD77_0999);
    assert_eq!(xxhash64(b"hello", 0), 0x26C7_827D_889F_6DA3);

    let mut sanity = [0u8; 222];
    let mut bg = 0x9E37_79B1u32;
    for slot in &mut sanity {
        *slot = (bg >> 24) as u8;
        bg = bg.wrapping_mul(bg);
    }
    assert_eq!(xxhash64(&sanity[..1], 0), 0x4FCE_394C_C889_52D8);
    assert_eq!(xxhash64(&sanity[..14], 0), 0xCFFA_8DB8_81BC_3A3D);
    assert_eq!(xxhash64(&sanity, 0), 0x9DD5_0788_0DEB_B03D);
    assert_eq!(xxhash64(&sanity, PRIME_SEED), 0xDC51_5172_B8EE_0600);

    let seq: Vec<u8> = (0..100usize).map(|i| (i * 37 + 13) as u8).collect();
    assert_eq!(xxhash64(&seq[..31], 0), 0xE75E_F4C7_A201_67B1);
    assert_eq!(xxhash64(&seq[..32], 0), 0xF1F2_74CE_AEEE_9C72);
    assert_eq!(xxhash64(&seq[..33], 0), 0xA13F_6F36_2E2E_0ABA);
    assert_eq!(xxhash64(&seq, 0), 0x7D53_6BF1_9F02_ADAC);

    for step in [1usize, 3, 7, 15, 31, 32, 33, 64] {
        let mut h = XxHash64::new(PRIME_SEED);
        for chunk in sanity.chunks(step) {
            h.update(chunk);
        }
        assert_eq!(h.finish(), 0xDC51_5172_B8EE_0600);
        assert_eq!(h.checksum(), 0xB8EE_0600);
        h.reset();
        assert_eq!(h.finish(), 0xAC75_FDA2_929B_17EF);
    }
}

#[test]
fn empty_frame_and_header_parsing() {
    assert!(is_zstd(&CANONICAL_EMPTY));
    assert!(!is_zstd(b"not zstd"));
    assert_eq!(compress(b"", 3), CANONICAL_EMPTY);
    assert_eq!(decompress(&CANONICAL_EMPTY).unwrap(), b"");

    let (hdr, len) = parse_frame_header(&CANONICAL_EMPTY).unwrap();
    assert_eq!(len, 6);
    assert_eq!(
        hdr,
        FrameHeader {
            window_size: 0,
            content_size: Some(0),
            single_segment: true,
            has_checksum: false,
            dictionary_id: 0,
        }
    );

    let with_cs = compress_with_options(b"", EncodeOptions::new(3).with_checksum(true));
    assert_eq!(with_cs.len(), 13);
    assert_eq!(&with_cs[9..], &0x51D8_E999u32.to_le_bytes());
    assert_eq!(decompress(&with_cs).unwrap(), b"");

    // Unused bit 4 is ignored; reserved bit 3 must be rejected.
    let mut unused_bit = CANONICAL_EMPTY;
    unused_bit[4] = 0x30;
    assert_eq!(decompress(&unused_bit).unwrap(), b"");
    let mut reserved_bit = CANONICAL_EMPTY;
    reserved_bit[4] = 0x28;
    assert_eq!(decompress(&reserved_bit), Err(ZstdError::ReservedHeaderBit));

    // Zero dictionary ID means no dictionary; non-zero dictionary ID is rejected.
    let zero_dict = [0x28, 0xB5, 0x2F, 0xFD, 0x21, 0x00, 0x00, 0x01, 0x00, 0x00];
    assert_eq!(decompress(&zero_dict).unwrap(), b"");
    let nonzero_dict = [0x28, 0xB5, 0x2F, 0xFD, 0x21, 0x07, 0x00, 0x01, 0x00, 0x00];
    assert_eq!(decompress(&nonzero_dict), Err(ZstdError::UnsupportedDictionary));

    // Zero-length RLE block still consumes its 1 literal byte.
    let rle_zero = [0x28, 0xB5, 0x2F, 0xFD, 0x20, 0x00, 0x03, 0x00, 0x00, 0x41];
    assert_eq!(decompress(&rle_zero).unwrap(), b"");
}

#[test]
fn raw_rle_compressed_and_libzstd_vectors() {
    let uniform = vec![0x5Au8; 4096];
    let rle_frame = compress(&uniform, 0);
    assert!(rle_frame.len() < 16, "uniform block should emit compact RLE frame");
    assert_eq!(decompress(&rle_frame).unwrap(), uniform);

    let fox = "The quick brown fox jumps over the lazy dog. ".repeat(20);
    assert_eq!(decompress(LIBZSTD_FOX_20).unwrap(), fox.as_bytes());
    let our_fox = compress(fox.as_bytes(), 3);
    assert!(our_fox.len() < fox.len() / 4);
    assert_eq!(decompress(&our_fox).unwrap(), fox.as_bytes());

    let skewed = "aaaaabbbccd_eeeeefffggh_iiiiijjjkkl_aaaabbbcc_eeeeffgg_".repeat(6);
    assert_eq!(decompress(LIBZSTD_SKEWED_6).unwrap(), skewed.as_bytes());

    let prose = "alpha beta gamma delta alpha beta epsilon zeta alpha beta gamma alpha delta theta iota alpha beta alpha gamma alpha beta delta kappa lambda alpha beta alpha gamma";
    assert_eq!(decompress(LIBZSTD_PROSE).unwrap(), prose.as_bytes());

    assert_eq!(decompress(LIBZSTD_HUFF_500).unwrap(), make_skewed_500());
    assert_eq!(
        decompress(CUSTOM_FSE_REPEAT_FRAME).unwrap(),
        b"ABCDABCDABCDABCDDDDDDDDD"
    );
}

#[test]
fn repeat_offsets_rfc8878_rules() {
    assert_eq!(
        decompress(REPEAT_OFFSETS_FRAME).unwrap(),
        b"ABCDEFGHABCxEFGyyyyxEFyxEyxE"
    );
    assert_eq!(
        decompress(ZERO_REPEAT_OFFSET_FRAME),
        Err(ZstdError::InvalidOffset)
    );
}

#[test]
fn huffman_one_stream_four_stream_fse_weights_and_treeless() {
    assert_eq!(
        decompress(FSE_HUFF_FRAME).unwrap(),
        &[4, 0, 1, 3, 4, 4, 0, 4, 4, 0, 1, 3, 4, 4, 4, 4]
    );
    assert_eq!(
        decompress(HUFF_4STREAM_TREELESS_FRAME).unwrap(),
        &[4, 4, 4, 4, 4, 0, 4, 4, 4, 1, 4, 4, 4, 3, 4, 4, 0, 3, 4, 1, 4, 4, 4, 4]
    );
    assert_eq!(
        decompress(HUFF_4STREAM_REGEN5_FRAME),
        Err(ZstdError::InvalidLiterals)
    );

    // Treeless literals without a preceding Huffman table.
    let treeless_first = [0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x00, 0x2D, 0x00, 0x00, 0x43, 0x40, 0x00, 0x01, 0x00];
    assert_eq!(decompress(&treeless_first), Err(ZstdError::MissingHuffmanTable));

    // RFC 8878 section 4.2.1.3: tables with zero weight-1 symbols (e.g. [2], [2, 2, 2]) are invalid.
    let huff_w2 = [
        0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x00, 0x3D, 0x00, 0x00, 0x02, 0xC0, 0x00, 0x80, 0x20, 0x01,
        0x00,
    ];
    assert_eq!(decompress(&huff_w2), Err(ZstdError::InvalidHuffmanTable));
    let huff_w222 = [
        0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x00, 0x45, 0x00, 0x00, 0x02, 0x00, 0x01, 0x82, 0x22, 0x20,
        0x01, 0x00,
    ];
    assert_eq!(decompress(&huff_w222), Err(ZstdError::InvalidHuffmanTable));

    // Repeat sequence table without a preceding sequence table.
    let repeat_first = [0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x00, 0x25, 0x00, 0x00, 0x00, 0x01, 0xFC, 0x01];
    assert_eq!(decompress(&repeat_first), Err(ZstdError::MissingSequenceTable));
}

#[test]
fn skippable_frames_and_concatenated_multi_frame() {
    let skip_lo = make_skippable(0x184D_2A50, b"meta-header");
    let skip_hi = make_skippable(0x184D_2A5F, b"");
    let f1 = compress_with_options(b"first-frame-", EncodeOptions::new(3).with_checksum(true));
    let f2 = compress(b"second-frame", 0);
    assert_eq!(decompress(&skip_lo).unwrap(), b"");

    let mut concat = Vec::new();
    concat.extend_from_slice(&skip_lo);
    concat.extend_from_slice(&f1);
    concat.extend_from_slice(&skip_hi);
    concat.extend_from_slice(&f2);
    concat.extend_from_slice(&make_skippable(0x184D_2A55, b"tail"));
    assert_eq!(decompress(&concat).unwrap(), b"first-frame-second-frame");

    let mut out = Vec::new();
    let mut scratch = DecodeScratch::new();
    let consumed =
        decompress_single_frame(&concat, &mut out, DecodeLimits::default(), &mut scratch).unwrap();
    assert_eq!(out, b"first-frame-");
    assert_eq!(consumed, skip_lo.len() + f1.len());

    // Cross-frame match from frame 2 into frame 1 must be rejected.
    let mut cross = Vec::new();
    cross.extend_from_slice(&compress(b"ABCDEFGH", 0));
    cross.extend_from_slice(&[0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x00]);
    let blk = [0x08, b'Z', 0x01, 0x54, 0x01, 0x03, 0x00, 0x08];
    push_block_header(&mut cross, true, 2, blk.len());
    cross.extend_from_slice(&blk);
    assert_eq!(decompress(&cross), Err(ZstdError::InvalidOffset));
}

#[test]
fn round_trip_across_sizes_levels_and_windows() {
    let mut enc_scratch = EncodeScratch::new();
    let mut dec_scratch = DecodeScratch::new();
    let mut comp = Vec::new();
    let mut out = Vec::new();

    for &size in &[
        0usize, 1, 2, 3, 7, 15, 16, 31, 32, 63, 255, 256, 1023, 1024, 1025, 4096, 16_384, 65_791,
        65_792, 131_071, 131_072, 131_073, 200_000,
    ] {
        // Mixed repetitive + varied data exercising LZ77, repeat offsets, RLE, and raw fallback.
        let mut data = Vec::with_capacity(size);
        let phrase = b"rune-zstd/rfc8878/round-trip-payload-0123456789 ";
        while data.len() < size {
            if (data.len() / 256) % 5 == 4 {
                let take = 64.min(size - data.len());
                data.extend(core::iter::repeat_n(0xCCu8, take));
            } else {
                let take = phrase.len().min(size - data.len());
                data.extend_from_slice(&phrase[..take]);
            }
        }
        let opts = EncodeOptions::new(3).with_checksum(size % 2 == 1);
        comp.clear();
        compress_with_scratch(&data, opts, &mut comp, &mut enc_scratch);
        out.clear();
        let used =
            decompress_into(&comp, &mut out, DecodeLimits::new(size), &mut dec_scratch).unwrap();
        assert_eq!(used, comp.len());
        assert_eq!(out, data, "mismatch at size {size}");
    }

    let sample = "alpha-beta-gamma-delta-".repeat(400);
    for level in [-1, 0, 1, 3, 6, 12, 19, 22, 99] {
        let c = compress(sample.as_bytes(), level);
        assert_eq!(decompress(&c).unwrap(), sample.as_bytes());
    }

    // Incompressible PRNG data cleanly falls back to Raw blocks across multi-block size.
    let noise = make_prng_bytes(140_000, 0x1234_5678_9ABC_DEF0);
    let c_noise = compress(&noise, 6);
    assert_eq!(decompress(&c_noise).unwrap(), noise);

    // Small window_log = 10 (1 KiB) forces non-single-segment multi-block framing.
    let small_win_opts = EncodeOptions::new(6).with_window_log(10).with_checksum(true);
    let c_small = compress_with_options(sample.as_bytes(), small_win_opts);
    let (hdr, _) = parse_frame_header(&c_small).unwrap();
    assert!(!hdr.single_segment);
    assert_eq!(hdr.window_size, 1024);
    assert_eq!(decompress(&c_small).unwrap(), sample.as_bytes());
}

#[test]
fn truncation_bad_checksum_and_bomb_rejection() {
    assert_eq!(decompress(b""), Err(ZstdError::UnexpectedEof));
    assert_eq!(
        decompress(b"\x01\x02\x03\x04"),
        Err(ZstdError::InvalidMagic(0x0403_0201))
    );

    let payload = "repeat-me-for-truncation-and-checksum-".repeat(20);
    let frame = compress_with_options(payload.as_bytes(), EncodeOptions::new(3).with_checksum(true));
    for cut in 0..frame.len() {
        assert_eq!(
            decompress(&frame[..cut]),
            Err(ZstdError::UnexpectedEof),
            "cut={cut}"
        );
    }
    for byte_idx in frame.len() - 4..frame.len() {
        let mut bad = frame.clone();
        bad[byte_idx] ^= 0x01;
        assert!(matches!(decompress(&bad), Err(ZstdError::ChecksumMismatch { .. })));
    }

    // Reserved block type 3.
    let bad_bt = [0x28, 0xB5, 0x2F, 0xFD, 0x20, 0x00, 0x07, 0x00, 0x00];
    assert_eq!(decompress(&bad_bt), Err(ZstdError::InvalidBlockType));

    // Trailing byte after num_seq = 0 (window_size = 1024 so block size 4 passes header check).
    let bad_ns0 = [
        0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x00, 0x25, 0x00, 0x00, 0x08, b'A', 0x00, 0x00,
    ];
    assert_eq!(decompress(&bad_ns0), Err(ZstdError::InvalidSequences));

    // Tiny 13-byte header claiming 512 MiB FCS must never pre-allocate 512 MiB.
    let mut tiny_fcs = vec![0x28, 0xB5, 0x2F, 0xFD, 0xE0];
    tiny_fcs.extend_from_slice(&(512u64 * 1024 * 1024).to_le_bytes());
    assert!(matches!(
        decompress_limit(&tiny_fcs, 1024),
        Err(ZstdError::OutputLimitExceeded { .. })
    ));
    assert!(matches!(
        decompress(&tiny_fcs),
        Err(ZstdError::WindowSizeTooLarge { .. })
    ));
    let wide = DecodeLimits::new(usize::MAX).with_window_log_max(30).unwrap();
    assert_eq!(
        decompress_with_limits(&tiny_fcs, wide),
        Err(ZstdError::UnexpectedEof)
    );

    // Window-log 24 (16 MiB) rejected when capped at window_log 23 (8 MiB).
    let win24 = [0x28, 0xB5, 0x2F, 0xFD, 0x00, (24 - 10) << 3, 0x01, 0x00, 0x00];
    let lim23 = DecodeLimits::default().with_window_log_max(23).unwrap();
    assert!(matches!(
        decompress_with_limits(&win24, lim23),
        Err(ZstdError::WindowSizeTooLarge { .. })
    ));

    // RLE bomb exceeding max_output_bytes.
    let mut rle_bomb = vec![0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x50];
    push_block_header(&mut rle_bomb, true, 1, 128 * 1024);
    rle_bomb.push(0);
    assert!(matches!(
        decompress_limit(&rle_bomb, 1024),
        Err(ZstdError::OutputLimitExceeded { .. })
    ));

    // Single compressed block expanding past 128 KiB and past window_size (1024).
    let make_expand = |wd: u8, ml_code: u8, bits: &[u8]| -> Vec<u8> {
        let mut s = vec![0x28, 0xB5, 0x2F, 0xFD, 0x00, wd];
        let mut blk = vec![0x08, b'A', 0x01, 0x54, 0x01, 0x02, ml_code];
        blk.extend_from_slice(bits);
        push_block_header(&mut s, true, 2, blk.len());
        s.extend_from_slice(&blk);
        s
    };
    let ok_128k = make_expand(0x50, 52, &[65532u16 as u8, (65532u16 >> 8) as u8, 0x04]);
    assert_eq!(decompress_limit(&ok_128k, 256 * 1024).unwrap().len(), 128 * 1024);
    let over_128k = make_expand(0x50, 52, &[65533u16 as u8, (65533u16 >> 8) as u8, 0x04]);
    assert!(matches!(
        decompress_limit(&over_128k, 256 * 1024),
        Err(ZstdError::BlockSizeTooLarge { .. })
    ));
    let over_1k = make_expand(0x00, 45, &[509u16 as u8, ((509u16 >> 8) as u8 & 1) | 0x08]);
    assert!(matches!(
        decompress_limit(&over_1k, 4096),
        Err(ZstdError::BlockSizeTooLarge { .. })
    ));

    // Consecutive empty-frame bomb (65 empty frames exceeds default 64).
    let mut empties = Vec::new();
    for _ in 0..65 {
        empties.extend_from_slice(&CANONICAL_EMPTY);
    }
    assert_eq!(decompress(&empties), Err(ZstdError::TooManyFrames));

    // Frame_Content_Size mismatch (non-single-segment window_size = 1024 so 5-byte raw block
    // passes BlockSizeTooLarge and reaches ContentSizeMismatch for both too-short and too-long).
    let short_fcs = [
        0x28, 0xB5, 0x2F, 0xFD, 0x80, 0x00, 4, 0, 0, 0, 0x29, 0x00, 0x00, b'h', b'e', b'l', b'l',
        b'o',
    ];
    assert_eq!(
        decompress(&short_fcs),
        Err(ZstdError::ContentSizeMismatch {
            expected: 4,
            actual: 5,
        })
    );
    let long_fcs = [
        0x28, 0xB5, 0x2F, 0xFD, 0x80, 0x00, 6, 0, 0, 0, 0x29, 0x00, 0x00, b'h', b'e', b'l', b'l',
        b'o',
    ];
    assert_eq!(
        decompress(&long_fcs),
        Err(ZstdError::ContentSizeMismatch {
            expected: 6,
            actual: 5,
        })
    );
}

#[cfg(feature = "std")]
#[test]
fn streaming_encoder_and_decoder() {
    use rune_zstd::{Decoder, Encoder};
    use std::io::{Cursor, ErrorKind, Read, Write};

    // Empty streaming frame.
    let empty_enc = Encoder::new(Vec::new(), 3).finish().unwrap();
    assert_eq!(empty_enc, CANONICAL_EMPTY);

    // Multi-block streaming encode crossing the 2 * 64 KiB history slide threshold.
    let payload: Vec<u8> = b"streaming-zstd-block-data-0123456789ABCDEF "
        .iter()
        .copied()
        .cycle()
        .take(300_000)
        .collect();
    let mut enc = Encoder::new(Vec::new(), 3);
    enc.window_log(17).unwrap();
    enc.include_checksum(true).unwrap();
    for (i, chunk) in payload.chunks(4_097).enumerate() {
        enc.write_all(chunk).unwrap();
        if i % 11 == 5 {
            enc.flush().unwrap();
        }
    }
    assert!(matches!(enc.window_log(17), Err(ZstdError::InvalidParameter)));
    let compressed = enc.finish().unwrap();
    assert!(compressed.len() < payload.len() / 2);

    // Decode in tiny 19-byte reads.
    let mut dec = Decoder::new(Cursor::new(&compressed));
    dec.window_log_max(23).unwrap();
    let mut got = Vec::new();
    let mut buf = [0u8; 19];
    loop {
        let n = dec.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        got.extend_from_slice(&buf[..n]);
    }
    assert_eq!(got, payload);

    // single_frame stops exactly at frame end, leaving trailing bytes unread.
    let mut with_tail = make_skippable(0x184D_2A51, b"lead");
    with_tail.extend_from_slice(&compress(b"inner-payload", 3));
    with_tail.extend_from_slice(b"TRAILER");
    let mut sf = Decoder::new(Cursor::new(&with_tail)).single_frame();
    let mut inner_out = Vec::new();
    sf.read_to_end(&mut inner_out).unwrap();
    assert_eq!(inner_out, b"inner-payload");
    let mut rest = Vec::new();
    sf.finish().read_to_end(&mut rest).unwrap();
    assert_eq!(rest, b"TRAILER");

    // Window compaction with window_log = 10 (1 KiB window, 256 KiB slack -> threshold 263,168).
    let small_payload: Vec<u8> = (0..300_000usize)
        .map(|i| {
            if i % 64 < 32 {
                b"compact-window-test-0123456789AB"[i % 32]
            } else {
                ((i * 17 + (i / 1024) * 31) & 0xFF) as u8
            }
        })
        .collect();
    let small_comp = compress_with_options(
        &small_payload,
        EncodeOptions::new(3).with_window_log(10).with_checksum(true),
    );
    let mut sdec = Decoder::new(Cursor::new(&small_comp));
    let mut sgot = Vec::new();
    sdec.read_to_end(&mut sgot).unwrap();
    assert_eq!(sgot, small_payload);

    // Output limit rejection and window_log_max rejection on streaming Decoder.
    let mut lim_dec = Decoder::with_limit(Cursor::new(&compressed), 1024);
    let mut sink = Vec::new();
    let err = lim_dec.read_to_end(&mut sink).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidData);

    let win24 = [0x28, 0xB5, 0x2F, 0xFD, 0x00, (24 - 10) << 3, 0x01, 0x00, 0x00];
    let mut wdec = Decoder::new(Cursor::new(&win24));
    wdec.window_log_max(23).unwrap();
    sink.clear();
    assert_eq!(
        wdec.read_to_end(&mut sink).unwrap_err().kind(),
        ErrorKind::InvalidData
    );
}

#[cfg(feature = "std")]
#[test]
fn streaming_wouldblock_and_try_finish_retry() {
    use rune_zstd::{Decoder, Encoder};
    use std::io::{self, ErrorKind, Read, Write};

    struct FlakyWriter {
        out: Vec<u8>,
        step: usize,
        flushes: usize,
    }
    impl Write for FlakyWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.step += 1;
            if self.step % 3 == 1 {
                return Err(io::Error::new(ErrorKind::WouldBlock, "wait"));
            }
            if self.step % 5 == 0 {
                return Err(io::Error::new(ErrorKind::Interrupted, "intr"));
            }
            let take = buf.len().min(3);
            self.out.extend_from_slice(&buf[..take]);
            Ok(take)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.flushes += 1;
            if self.flushes % 2 == 1 {
                return Err(io::Error::new(ErrorKind::WouldBlock, "flush wait"));
            }
            Ok(())
        }
    }

    struct FlakyReader<'a> {
        data: &'a [u8],
        pos: usize,
        step: usize,
    }
    impl Read for FlakyReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.step += 1;
            if self.step % 3 == 1 {
                return Err(io::Error::new(ErrorKind::WouldBlock, "read wait"));
            }
            if self.step % 4 == 0 {
                return Err(io::Error::new(ErrorKind::Interrupted, "read intr"));
            }
            let take = buf.len().min(self.data.len() - self.pos).min(2);
            buf[..take].copy_from_slice(&self.data[self.pos..self.pos + take]);
            self.pos += take;
            Ok(take)
        }
    }

    let payload: Vec<u8> = b"retryable-streaming-zstd-frame-payload-"
        .iter()
        .copied()
        .cycle()
        .take(5_000)
        .collect();
    let mut enc = Encoder::new(
        FlakyWriter {
            out: Vec::new(),
            step: 0,
            flushes: 0,
        },
        3,
    );
    enc.window_log(10).unwrap();
    enc.include_checksum(true).unwrap();
    let mut written = 0usize;
    while written < payload.len() {
        match enc.write(&payload[written..]) {
            Ok(n) => written += n,
            Err(e) if e.kind() == ErrorKind::WouldBlock => {}
            Err(e) => panic!("unexpected write error: {e}"),
        }
    }
    let mut finish_retries = 0usize;
    while let Err(e) = enc.try_finish() {
        assert_eq!(e.kind(), ErrorKind::WouldBlock);
        finish_retries += 1;
        assert!(finish_retries < 10_000);
    }
    assert!(finish_retries > 0);
    // Idempotent once closed; finish() returns inner writer without duplicating bytes.
    enc.try_finish().unwrap();
    let frame = enc.finish().unwrap().out;
    assert_eq!(decompress(&frame).unwrap(), payload);

    // Multi-frame + skippable + checksum + trailing bytes with WouldBlock at every 1-2 bytes.
    let mut wire = make_skippable(0x184D_2A52, b"skip-me");
    wire.extend_from_slice(&frame);
    wire.extend_from_slice(b"TAIL!");
    let mut dec = Decoder::new(FlakyReader {
        data: &wire,
        pos: 0,
        step: 0,
    })
    .single_frame();
    let mut got = Vec::new();
    let mut tmp = [0u8; 7];
    let mut read_retries = 0usize;
    loop {
        match dec.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => got.extend_from_slice(&tmp[..n]),
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                read_retries += 1;
                assert!(read_retries < 50_000);
            }
            Err(e) => panic!("unexpected read error: {e}"),
        }
    }
    assert!(read_retries > 0);
    assert_eq!(got, payload);
    let inner = dec.finish();
    assert_eq!(&inner.data[inner.pos..], b"TAIL!");
}

#[test]
fn intra_block_overruns_report_format_errors_not_unexpected_eof() {
    let frame_with_compressed = |blk: &[u8]| -> Vec<u8> {
        // Non-single-segment frame with window_size = 1024 and no FCS or checksum.
        let mut s = vec![0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x00];
        push_block_header(&mut s, true, 2, blk.len());
        s.extend_from_slice(blk);
        s
    };

    // Outer payload truncation (fewer bytes than the block header declares) remains UnexpectedEof.
    let mut outer_trunc = vec![0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x00];
    push_block_header(&mut outer_trunc, true, 2, 4);
    outer_trunc.extend_from_slice(&[0x00, 0x00]);
    assert_eq!(decompress(&outer_trunc), Err(ZstdError::UnexpectedEof));

    // Compressed block overruns inside the literals section.
    for blk in [
        &[][..],                        // empty compressed block (missing literals header)
        &[0x04][..],                    // raw literals size_fmt=1 missing second header byte
        &[0x0C, 0x00][..],              // raw literals size_fmt=3 missing third header byte
        &[0x18, b'A'][..],              // raw literals regen=3 with only 1 byte
        &[0x09][..],                    // RLE literals regen=1 missing repeated byte
        &[0x02, 0x00][..],              // compressed literals 3-byte header truncated
        &[0x0A, 0x00, 0x00][..],        // compressed literals 4-byte header truncated
        &[0x0E, 0x00, 0x00, 0x00][..],  // compressed literals 5-byte header truncated
        &[0x02, 0x00, 0x01, 0x00][..],  // compressed literals comp=4 with only 1 byte
    ] {
        assert_eq!(
            decompress(&frame_with_compressed(blk)),
            Err(ZstdError::InvalidLiterals),
            "blk={blk:02x?}"
        );
    }

    // Huffman tree header overruns and FSE-weight RevBitReader underflows (using the valid 3-byte
    // FSE weight-table prefix [176, 216, 3], accuracy_log=5, from FSE_HUFF_FRAME).
    for blk in [
        &[0x02, 0x00, 0x00][..],                              // comp=0 (missing Huffman header)
        &[0x02, 0x80, 0x00, 0x82, 0x10][..],                  // direct 3 weights need 2 bytes
        &[0x02, 0x80, 0x00, 0x05, 0x00][..],                  // FSE comp_len=5 exceeds payload=1
        &[0x02, 0x00, 0x01, 0x03, 176, 216, 3][..],           // empty FSE-weight bitstream
        &[0x02, 0x40, 0x01, 0x04, 176, 216, 3, 0x01][..],     // FSE-weight s1 read_bits underflow
        &[0x02, 0x40, 0x01, 0x04, 176, 216, 3, 0x20][..],     // FSE-weight s2 read_bits underflow
    ] {
        assert_eq!(
            decompress(&frame_with_compressed(blk)),
            Err(ZstdError::InvalidHuffmanTable),
            "blk={blk:02x?}"
        );
    }

    // FSE normalized-count table overruns (Huffman FSE weights and custom sequence FSE tables).
    for blk in [
        &[0x02, 0x80, 0x00, 0x01, 0x00][..], // truncated FSE table inside Huffman weights
        &[0x00, 0x01, 0x80][..],             // empty custom LL FSE table
        &[0x00, 0x01, 0x80, 0x00][..],       // truncated custom LL FSE count
        &[0x00, 0x01, 0x80, 0x10, 0x7E][..], // truncated custom LL FSE zero-run repeat
    ] {
        assert_eq!(
            decompress(&frame_with_compressed(blk)),
            Err(ZstdError::InvalidFseTable),
            "blk={blk:02x?}"
        );
    }

    // 4-stream Huffman jump table rejects s1 == 0, s2 == 0, or s3 == 0 as InvalidLiterals.
    // Block header 0x85 = (16 << 3) | (2 << 1) | 1 matches the exact 16-byte payload
    // (3-byte literals header regen=6/comp=12, 2-byte Huffman table, 6-byte jump table, 4 stream
    // bytes, 1-byte num_seq=0).
    let base_zero_jump: [u8; 25] = [
        0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x00, 0x85, 0x00, 0x00, 0x66, 0x00, 0x03, 0x80, 0x10, 0x01,
        0x00, 0x01, 0x00, 0x01, 0x00, 0x01, 0x01, 0x01, 0x01, 0x00,
    ];
    for zero_offset in [14usize, 16, 18] {
        let mut zero_jump = base_zero_jump;
        zero_jump[zero_offset] = 0x00;
        assert_eq!(
            decompress(&zero_jump),
            Err(ZstdError::InvalidLiterals),
            "zero_offset={zero_offset}"
        );
    }

    // Sequences section header and RLE-symbol overruns.
    for blk in [
        &[0x00][..],             // missing num_seq byte
        &[0x00, 0x80][..],       // 2-byte num_seq truncated
        &[0x00, 0xFF, 0x00][..], // 3-byte num_seq truncated
        &[0x00, 0x01][..],       // missing modes byte
        &[0x00, 0x01, 0x40][..], // RLE LL mode missing symbol byte
    ] {
        assert_eq!(
            decompress(&frame_with_compressed(blk)),
            Err(ZstdError::InvalidSequences),
            "blk={blk:02x?}"
        );
    }

    // Empty or underflowing reverse bitstreams map to MalformedBitstream.
    for blk in [
        &[0x02, 0x80, 0x00, 0x80, 0x10][..],       // single-stream Huffman empty bitstream
        &[0x00, 0x01, 0x00][..],                   // empty sequence bitstream
        &[0x00, 0x01, 0x00, 0x01][..],             // sequence initial-state bit underflow
        &[0x00, 0x01, 0x54, 16, 1, 0, 0x01][..],   // sequence extra-bits underflow
    ] {
        assert_eq!(
            decompress(&frame_with_compressed(blk)),
            Err(ZstdError::MalformedBitstream),
            "blk={blk:02x?}"
        );
    }
}

#[cfg(feature = "std")]
#[test]
fn streaming_decoder_latches_fatal_errors_and_guards_overreading_readers() {
    use rune_zstd::Decoder;
    use std::cell::Cell;
    use std::io::{self, Cursor, ErrorKind, Read};
    use std::rc::Rc;

    fn zerr_of(err: &io::Error) -> Option<ZstdError> {
        err.get_ref()
            .and_then(|inner| inner.downcast_ref::<ZstdError>())
            .copied()
    }

    struct CountingReader<'a> {
        inner: Cursor<&'a [u8]>,
        calls: Rc<Cell<usize>>,
    }
    impl Read for CountingReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.calls.set(self.calls.get() + 1);
            self.inner.read(buf)
        }
    }

    // Fatal ZstdErrors (bad magic, empty-stream EOF, intra-block overrun, checksum mismatch with
    // buffered window bytes) latch without polling the inner reader again or returning Ok(0).
    let mut bad_cs =
        compress_with_options(b"verify-checksum-latch", EncodeOptions::new(0).with_checksum(true));
    *bad_cs.last_mut().unwrap() ^= 0x01;
    let cases: [(&[u8], ErrorKind, fn(ZstdError) -> bool); 4] = [
        (
            &[0x01, 0x02, 0x03, 0x04],
            ErrorKind::InvalidData,
            |e| e == ZstdError::InvalidMagic(0x0403_0201),
        ),
        (
            &[],
            ErrorKind::UnexpectedEof,
            |e| e == ZstdError::UnexpectedEof,
        ),
        (
            &[0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x00, 0x05, 0x00, 0x00],
            ErrorKind::InvalidData,
            |e| e == ZstdError::InvalidLiterals,
        ),
        (
            &bad_cs,
            ErrorKind::InvalidData,
            |e| matches!(e, ZstdError::ChecksumMismatch { .. }),
        ),
    ];
    let mut buf = [0u8; 64];
    for (wire, expected_kind, matches_expected) in cases {
        let calls = Rc::new(Cell::new(0));
        let mut dec = Decoder::new(CountingReader {
            inner: Cursor::new(wire),
            calls: Rc::clone(&calls),
        });
        let first = dec.read(&mut buf).unwrap_err();
        let calls_after_first = calls.get();
        assert_eq!(first.kind(), expected_kind);
        let first_zerr = zerr_of(&first).expect("expected wrapped ZstdError");
        assert!(matches_expected(first_zerr), "unexpected error: {first_zerr:?}");
        let second = dec.read(&mut buf).unwrap_err();
        assert_eq!(second.kind(), expected_kind);
        assert_eq!(zerr_of(&second), Some(first_zerr));
        assert_eq!(calls.get(), calls_after_first);
    }

    // WouldBlock and Interrupted stay resumable, while a non-transient I/O error latches its kind.
    struct TransientThenFail {
        calls: Rc<Cell<usize>>,
    }
    impl Read for TransientThenFail {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            let n = self.calls.get() + 1;
            self.calls.set(n);
            match n {
                1 => Err(io::Error::new(ErrorKind::WouldBlock, "wait")),
                2 => Err(io::Error::new(ErrorKind::Interrupted, "intr")),
                3 => Err(io::Error::new(ErrorKind::BrokenPipe, "pipe broke")),
                _ => Ok(0),
            }
        }
    }
    let io_calls = Rc::new(Cell::new(0));
    let mut io_dec = Decoder::new(TransientThenFail {
        calls: Rc::clone(&io_calls),
    });
    assert_eq!(io_dec.read(&mut buf).unwrap_err().kind(), ErrorKind::WouldBlock);
    assert_eq!(io_calls.get(), 1);
    let broken = io_dec.read(&mut buf).unwrap_err();
    assert_eq!(broken.kind(), ErrorKind::BrokenPipe);
    assert_eq!(zerr_of(&broken), None);
    assert_eq!(io_calls.get(), 3);
    let latched = io_dec.read(&mut buf).unwrap_err();
    assert_eq!(latched.kind(), ErrorKind::BrokenPipe);
    assert_eq!(zerr_of(&latched), None);
    assert_eq!(io_calls.get(), 3);

    // Over-reading Read implementations fail with ErrorKind::InvalidData and latch in fill_magic,
    // fill_exact, and skip_some without overflowing or panicking.
    struct OverreadReader<'a> {
        prefix: &'a [u8],
        pos: usize,
        calls: Rc<Cell<usize>>,
    }
    impl Read for OverreadReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.calls.set(self.calls.get() + 1);
            if self.pos < self.prefix.len() {
                let take = buf.len().min(self.prefix.len() - self.pos);
                buf[..take].copy_from_slice(&self.prefix[self.pos..self.pos + take]);
                self.pos += take;
                Ok(take)
            } else {
                Ok(buf.len() + 1)
            }
        }
    }
    for prefix in [
        &[0x28u8][..],                                                // fill_magic
        &[0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x00, 0x01][..],             // fill_exact
        &[0x50, 0x2A, 0x4D, 0x18, 0x05, 0x00, 0x00, 0x00, 0xAA][..], // skip_some
    ] {
        let calls = Rc::new(Cell::new(0));
        let mut dec = Decoder::new(OverreadReader {
            prefix,
            pos: 0,
            calls: Rc::clone(&calls),
        });
        let first = dec.read(&mut buf).unwrap_err();
        let calls_after_first = calls.get();
        assert_eq!(first.kind(), ErrorKind::InvalidData);
        assert_eq!(zerr_of(&first), None);
        let second = dec.read(&mut buf).unwrap_err();
        assert_eq!(second.kind(), ErrorKind::InvalidData);
        assert_eq!(zerr_of(&second), None);
        assert_eq!(calls.get(), calls_after_first);
    }
}
