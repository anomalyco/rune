//! Parity and boundary tests for fused OpenEXR reorder+predictor encode and 2-chain SWAR decode.

use alloc::vec;
use alloc::vec::Vec;

use rune_deflate::DeflateScratch;

use crate::types::Compression;

use super::{
    ChunkLayout, DecodeScratch, compress_chunk, decompress_chunk, interleave, predictor,
    reconstruct, reconstruct_interleave, reorder_into, reorder_predict, sum_even_end, swar_add_u8,
    swar_prefix_sum_u8,
};

const SENTINEL: u8 = 0xA5;
const BOUNDARIES: [u8; 7] = [0x00, 0x01, 0x7E, 0x7F, 0x80, 0xFE, 0xFF];
const LARGE_LENS: [usize; 9] = [127, 128, 129, 255, 256, 257, 1023, 1024, 1025];

fn next_u64(state: &mut u64) -> u64 {
    *state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
    *state
}

fn prng_bytes(state: &mut u64, len: usize) -> Vec<u8> {
    (0..len).map(|_| (next_u64(state) >> 56) as u8).collect()
}

fn ref_reorder_predict(raw: &[u8]) -> Vec<u8> {
    let n = raw.len();
    let half = n.div_ceil(2);
    let mut out = vec![0u8; n];
    for j in 0..half {
        out[j] = raw[j * 2];
    }
    for j in 0..(n - half) {
        out[half + j] = raw[j * 2 + 1];
    }
    if n > 1 {
        let mut prev = out[0];
        for b in &mut out[1..] {
            let cur = *b;
            *b = cur.wrapping_sub(prev).wrapping_add(128);
            prev = cur;
        }
    }
    out
}

fn ref_reconstruct_interleave(src: &[u8]) -> Vec<u8> {
    let n = src.len();
    let mut unpred = src.to_vec();
    if n > 1 {
        let mut prev = unpred[0];
        for b in &mut unpred[1..] {
            let cur = prev.wrapping_add(*b).wrapping_sub(128);
            *b = cur;
            prev = cur;
        }
    }
    let half = n.div_ceil(2);
    let mut out = vec![0u8; n];
    for j in 0..half {
        out[j * 2] = unpred[j];
    }
    for j in 0..(n - half) {
        out[j * 2 + 1] = unpred[half + j];
    }
    out
}

fn assert_fused_parity(raw: &[u8], arbitrary_encoded: &[u8]) {
    let expected_enc = ref_reorder_predict(raw);
    let mut helper_enc = vec![SENTINEL; raw.len() + 7];
    reorder_into(raw, &mut helper_enc).expect("reorder_into");
    predictor(&mut helper_enc);
    assert_eq!(helper_enc, expected_enc);

    let mut fused_enc = vec![SENTINEL; raw.len()];
    reorder_predict(raw, &mut fused_enc);
    assert_eq!(fused_enc, expected_enc, "encode mismatch at len {}", raw.len());

    let mut roundtrip = vec![SENTINEL; raw.len()];
    reconstruct_interleave(&fused_enc, &mut roundtrip);
    assert_eq!(roundtrip, raw, "round-trip mismatch at len {}", raw.len());

    let expected_dec = ref_reconstruct_interleave(arbitrary_encoded);
    let mut helper_tmp = arbitrary_encoded.to_vec();
    reconstruct(&mut helper_tmp);
    let mut helper_dec = vec![SENTINEL; arbitrary_encoded.len()];
    interleave(&helper_tmp, &mut helper_dec);
    assert_eq!(helper_dec, expected_dec);

    let mut fused_dec = vec![SENTINEL; arbitrary_encoded.len()];
    reconstruct_interleave(arbitrary_encoded, &mut fused_dec);
    assert_eq!(fused_dec, expected_dec, "decode mismatch at len {}", arbitrary_encoded.len());
}

#[test]
fn swar_add_u8_has_zero_cross_lane_carry() {
    for lane in 0usize..8 {
        for a_byte in BOUNDARIES {
            for b_byte in BOUNDARIES {
                // Fill every neighbor lane with 0xFF so any stray carry is exposed immediately.
                let mut a_lanes = [0xFFu8; 8];
                let mut b_lanes = [0xFFu8; 8];
                a_lanes[lane] = a_byte;
                b_lanes[lane] = b_byte;
                let got = swar_add_u8(u64::from_le_bytes(a_lanes), u64::from_le_bytes(b_lanes))
                    .to_le_bytes();
                let mut expected = [0xFEu8; 8];
                expected[lane] = a_byte.wrapping_add(b_byte);
                assert_eq!(got, expected, "lane {lane}, a={a_byte:#04x}, b={b_byte:#04x}");
            }
        }
    }

    let mut seed = 0x1357_9BDF_2468_ACE0u64;
    for _ in 0..512 {
        let a = next_u64(&mut seed);
        let b = next_u64(&mut seed);
        let got = swar_add_u8(a, b).to_le_bytes();
        let ab = a.to_le_bytes();
        let bb = b.to_le_bytes();
        for i in 0..8 {
            assert_eq!(got[i], ab[i].wrapping_add(bb[i]));
        }
    }
}

#[test]
fn swar_prefix_sum_u8_matches_scalar_boundaries_and_prng() {
    let cases: [[u8; 8]; 7] = [
        [0x00; 8],
        [0xFF; 8],
        [0x80; 8],
        [0x7F; 8],
        [0x01; 8],
        [0x7F, 0x01, 0x80, 0xFF, 0x7F, 0x80, 0x01, 0xFF],
        [0xFF, 0x00, 0xFF, 0x00, 0xFF, 0x00, 0xFF, 0x00],
    ];
    for lanes in cases {
        let got = swar_prefix_sum_u8(u64::from_le_bytes(lanes)).to_le_bytes();
        let mut acc = 0u8;
        let mut expected = [0u8; 8];
        for i in 0..8 {
            acc = acc.wrapping_add(lanes[i]);
            expected[i] = acc;
        }
        assert_eq!(got, expected);
    }

    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    for _ in 0..1_024 {
        let w = next_u64(&mut seed);
        let got = swar_prefix_sum_u8(w).to_le_bytes();
        let mut acc = 0u8;
        for (i, b) in w.to_le_bytes().into_iter().enumerate() {
            acc = acc.wrapping_add(b);
            assert_eq!(got[i], acc);
        }
    }
}

#[test]
fn sum_even_end_matches_reconstruct_across_lengths() {
    let mut seed = 0xA076_1D64_78BD_642Fu64;
    for len in (1usize..=65).chain(LARGE_LENS) {
        let lo = prng_bytes(&mut seed, len);
        let mut unpred = lo.clone();
        reconstruct(&mut unpred);
        assert_eq!(sum_even_end(&lo), unpred[len - 1], "len {len}");
    }
    for fill in [0x00u8, 0x7F, 0x80, 0xFF] {
        for len in [1usize, 2, 7, 8, 9, 15, 16, 17, 31, 32, 33] {
            let lo = vec![fill; len];
            let mut unpred = lo.clone();
            reconstruct(&mut unpred);
            assert_eq!(sum_even_end(&lo), unpred[len - 1], "fill {fill:#04x} len {len}");
        }
    }
}

#[test]
fn fused_encode_and_decode_match_reference_all_small_and_large_lengths() {
    let mut seed = 0xD1B5_4A32_D192_ED03u64;
    for len in (0usize..=64).chain(LARGE_LENS) {
        let raw = prng_bytes(&mut seed, len);
        let enc = prng_bytes(&mut seed, len);
        assert_fused_parity(&raw, &enc);
    }
}

#[test]
fn fused_encode_and_decode_match_reference_on_adversarial_patterns() {
    let lens: [usize; 14] = [0, 1, 2, 3, 4, 15, 16, 17, 31, 32, 33, 255, 256, 257];
    for len in lens {
        for fill in [0x00u8, 0x7F, 0x80, 0xFF] {
            let buf = vec![fill; len];
            assert_fused_parity(&buf, &buf);
        }
        for (a, b) in [(0x00u8, 0xFFu8), (0xFF, 0x00), (0x7F, 0x80), (0x80, 0x7F)] {
            let alt: Vec<u8> = (0..len).map(|i| if i % 2 == 0 { a } else { b }).collect();
            assert_fused_parity(&alt, &alt);
        }
        let asc: Vec<u8> = (0..len).map(|i| i as u8).collect();
        let desc: Vec<u8> = (0..len).map(|i| !(i as u8)).collect();
        assert_fused_parity(&asc, &desc);
    }
}

#[test]
fn compress_and_decompress_chunk_round_trip_with_reused_scratch() {
    let lens: [usize; 7] = [256, 65, 513, 17, 1, 0, 257];
    for compression in [Compression::Rle, Compression::Zips, Compression::Zip] {
        let mut tmp = Vec::new();
        let mut compressed = Vec::new();
        let mut deflate = DeflateScratch::new();
        let mut scratch = DecodeScratch::new();

        for len in lens {
            // Constant-stride even/odd ramps wrap past 0x7F/0x80/0xFF while collapsing under RLE
            // and zlib so larger chunks exercise the compressed fused decode path.
            let raw: Vec<u8> = (0..len)
                .map(|i| if i % 2 == 0 { (i / 2) as u8 } else { ((i / 2) * 3) as u8 })
                .collect();
            let shrunk = compress_chunk(compression, 6, &raw, &mut tmp, &mut compressed, &mut deflate)
                .expect("compress_chunk");
            if len >= 256 {
                assert!(shrunk, "expected {compression:?} to shrink len {len}");
            }
            let packed: &[u8] = if shrunk { &compressed } else { &raw };
            let layout = ChunkLayout { expected_len: len, width: len, lines: 1 };
            let decoded =
                decompress_chunk(compression, packed, layout, &[], len, &mut scratch)
                    .expect("decompress_chunk");
            assert_eq!(decoded, raw.as_slice(), "{compression:?} len {len}");
        }
    }
}
