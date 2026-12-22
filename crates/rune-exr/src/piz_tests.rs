//! Unit tests for `PIZ` reverse-LUT bitmap scanning, `HufBitReader`, and `huf_decode` boundaries.

use alloc::vec;
use alloc::vec::Vec;

use crate::error::ExrError;
use crate::piz::{
    HUF_DECBITS, HUF_DECSIZE, HufBitReader, LongCode, huf_build_dec_table,
    huf_canonical_code_table, huf_decode, reverse_lut_from_bitmap,
    reverse_lut_from_bitmap_window, wav2_decode,
};

fn lcg(state: &mut u64) -> u64 {
    *state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
    *state
}

fn ref_reverse_lut(bitmap: &[u8]) -> Vec<u16> {
    let mut out = Vec::new();
    for i in 0..(1usize << 16) {
        if i == 0 || (bitmap[i >> 3] & (1u8 << (i & 7))) != 0 {
            out.push(i as u16);
        }
    }
    out
}

fn assert_lut_matches(bitmap: &[u8]) {
    let mut lut = vec![0xBEEFu16; 1 << 16];
    let max_val = reverse_lut_from_bitmap(bitmap, &mut lut);
    let expected = ref_reverse_lut(bitmap);
    assert_eq!(usize::from(max_val) + 1, expected.len());
    assert_eq!(&lut[..expected.len()], expected.as_slice());
}

#[test]
fn reverse_lut_from_bitmap_edge_and_random_patterns() {
    assert_lut_matches(&[0u8; 8192]);

    let mut only_zero = [0u8; 8192];
    only_zero[0] = 1;
    assert_lut_matches(&only_zero);

    assert_lut_matches(&[0xFFu8; 8192]);

    let mut alt = [0u8; 8192];
    for (i, b) in alt.iter_mut().enumerate() {
        *b = if i % 2 == 0 { 0xAA } else { 0x55 };
    }
    assert_lut_matches(&alt);

    for bit in [0usize, 1, 7, 8, 63, 64, 127, 128, 32_767, 32_768, 65_534, 65_535] {
        let mut bm = [0u8; 8192];
        bm[bit >> 3] |= 1u8 << (bit & 7);
        assert_lut_matches(&bm);
    }

    let mut seed = 0x1234_5678_9ABC_DEF0u64;
    for mask in [0x01u8, 0x0F, 0x33, 0xFF] {
        let mut bm = [0u8; 8192];
        for b in &mut bm {
            *b = ((lcg(&mut seed) >> 56) as u8) & mask;
        }
        assert_lut_matches(&bm);
    }
}

fn assert_reader_invariant(reader: &HufBitReader<'_>) {
    let lc = reader.bit_count();
    assert!(lc <= 63, "lc exceeded 63: {lc}");
    let low_mask = if lc == 0 { u64::MAX } else { (1u64 << (64 - lc)) - 1 };
    assert_eq!(reader.bits_buf() & low_mask, 0, "dirty low bits at lc={lc}");
}

#[test]
fn huf_bit_reader_boundaries_and_padding_bits() {
    let mut empty = HufBitReader::new(&[], 0);
    empty.refill();
    assert_reader_invariant(&empty);
    assert_eq!(empty.bit_count(), 0);
    assert_eq!(empty.byte_offset(), 0);

    let mut seed = 0xDEAD_BEEF_CAFE_BABEu64;
    for n_bits in [1usize, 7, 8, 9, 14, 15, 55, 56, 57, 63, 64, 65, 127, 128, 129, 255] {
        let n_bytes = n_bits.div_ceil(8);
        let mut data = vec![0u8; n_bytes];
        for b in &mut data {
            *b = (lcg(&mut seed) >> 56) as u8;
        }
        // Pollute ignored low padding bits on the final partial byte.
        let rem = n_bits & 7;
        if rem != 0 {
            data[n_bytes - 1] |= (1u8 << (8 - rem)) - 1;
        }

        let mut reader = HufBitReader::new(&data, n_bits);
        let mut cursor = 0usize;
        while cursor < n_bits {
            reader.refill();
            assert_reader_invariant(&reader);
            let avail = reader.bit_count() as usize;
            let remaining = n_bits - cursor;
            assert!(avail >= remaining.min(56), "n_bits={n_bits} cursor={cursor} avail={avail}");
            let step = (1 + ((lcg(&mut seed) >> 48) as usize % 56)).min(avail);
            let got = reader.bits_buf() >> (64 - step);
            let mut want = 0u64;
            for k in 0..step {
                let idx = cursor + k;
                let bit = u64::from((data[idx >> 3] >> (7 - (idx & 7))) & 1);
                want = (want << 1) | bit;
            }
            assert_eq!(got, want, "mismatch at n_bits={n_bits} cursor={cursor} step={step}");
            reader.consume(step as u32);
            assert_reader_invariant(&reader);
            cursor += step;
        }
        assert_eq!(reader.bit_count(), 0);
        assert_eq!(reader.byte_offset(), data.len());
    }
}

fn pack_bits(bits: &[u8], pad_noise: u8) -> (Vec<u8>, usize) {
    let n_bits = bits.len();
    let n_bytes = n_bits.div_ceil(8);
    let mut out = vec![0u8; n_bytes];
    for (i, &b) in bits.iter().enumerate() {
        if b != 0 {
            out[i >> 3] |= 1u8 << (7 - (i & 7));
        }
    }
    let rem = n_bits & 7;
    if rem != 0 {
        out[n_bytes - 1] |= pad_noise & ((1u8 << (8 - rem)) - 1);
    }
    (out, n_bits)
}

fn push_code(bits: &mut Vec<u8>, code: u64, len: u32) {
    for k in (0..len).rev() {
        bits.push(((code >> k) & 1) as u8);
    }
}

fn build_max_len_58_table() -> (Vec<u64>, Vec<u64>, Vec<LongCode>) {
    // 59 symbols with lengths [1, 2, ..., 57, 58, 58] satisfy Kraft sum = 1; symbol 58 is RLC.
    let mut hcode = vec![0u64; 59];
    for (sym, slot) in hcode.iter_mut().enumerate().take(58) {
        *slot = (sym + 1) as u64;
    }
    hcode[58] = 58;
    huf_canonical_code_table(&mut hcode, 0, 58).expect("canonical 58-bit table");
    let mut hdec = vec![0u64; HUF_DECSIZE];
    let mut long_counts = vec![0u32; HUF_DECSIZE];
    let mut long_syms = Vec::new();
    huf_build_dec_table(&hcode, (0, 58), &mut hdec, &mut long_counts, &mut long_syms, 0, usize::MAX)
        .expect("build 58-bit decode table");
    (hcode, hdec, long_syms)
}

#[test]
fn huf_decode_max_len_58_across_alignments_and_errors() {
    let (hcode, hdec, long_syms) = build_max_len_58_table();
    let emit_sym = |bits: &mut Vec<u8>, sym: usize| {
        let entry = hcode[sym];
        push_code(bits, entry >> 6, (entry & 63) as u32);
    };

    for pad in 0..=64usize {
        let mut bits = Vec::new();
        for _ in 0..pad {
            emit_sym(&mut bits, 0);
        }
        emit_sym(&mut bits, 57); // 58-bit literal
        emit_sym(&mut bits, 58); // 58-bit RLC
        push_code(&mut bits, 0, 8); // zero-length repeat
        emit_sym(&mut bits, 56); // 57-bit literal
        emit_sym(&mut bits, 55); // 56-bit literal
        emit_sym(&mut bits, 58); // 58-bit RLC at EOF
        push_code(&mut bits, 2, 8);

        let (data, n_bits) = pack_bits(&bits, 0xFF);
        let mut out = vec![0u16; pad + 5];
        huf_decode(&data, n_bits, 58, &hdec, &long_syms, &mut out).expect("decode 58-bit stream");
        assert!(out[..pad].iter().all(|&v| v == 0));
        assert_eq!(&out[pad..], &[57, 56, 55, 55, 55]);

        if (n_bits & 7) != 0 {
            assert_eq!(
                huf_decode(&data, n_bits + 1, 58, &hdec, &long_syms, &mut out),
                Err(ExrError::TrailingData)
            );
        }
    }

    // Truncated 58-bit long code returns InvalidData (matching the reference decoder).
    let mut long_only = Vec::new();
    emit_sym(&mut long_only, 57);
    let (trunc_data, trunc_bits) = pack_bits(&long_only[..57], 0xFF);
    assert_eq!(
        huf_decode(&trunc_data, trunc_bits, 58, &hdec, &long_syms, &mut [0u16; 1]),
        Err(ExrError::InvalidData)
    );

    // RLC before any literal, and RLC missing its 8-bit count, both return InvalidData.
    let mut rlc_first = Vec::new();
    emit_sym(&mut rlc_first, 58);
    push_code(&mut rlc_first, 1, 8);
    let (rf_data, rf_bits) = pack_bits(&rlc_first, 0);
    assert_eq!(
        huf_decode(&rf_data, rf_bits, 58, &hdec, &long_syms, &mut [0u16; 1]),
        Err(ExrError::InvalidData)
    );
    let mut rlc_short = Vec::new();
    emit_sym(&mut rlc_short, 0);
    emit_sym(&mut rlc_short, 58);
    push_code(&mut rlc_short, 0, 7);
    let (rs_data, rs_bits) = pack_bits(&rlc_short, 0);
    assert_eq!(
        huf_decode(&rs_data, rs_bits, 58, &hdec, &long_syms, &mut [0u16; 2]),
        Err(ExrError::InvalidData)
    );

    // Truncated short code returns UnexpectedEof; empty decode table slot returns InvalidData.
    let mut inc_hdec = vec![0u64; HUF_DECSIZE];
    for slot in inc_hdec.iter_mut().take(1 << (HUF_DECBITS - 2)) {
        *slot = 2u64 << 32; // symbol 0, code 00, len 2
    }
    assert_eq!(huf_decode(&[0x00], 1, 3, &inc_hdec, &[], &mut [0u16; 1]), Err(ExrError::UnexpectedEof));
    assert_eq!(huf_decode(&[0xFF], 2, 3, &inc_hdec, &[], &mut [0u16; 1]), Err(ExrError::InvalidData));
    assert_eq!(huf_decode(&[], 0, 3, &inc_hdec, &[], &mut [0u16; 1]), Err(ExrError::UnexpectedEof));
    assert_eq!(huf_decode(&[], 0, 3, &inc_hdec, &[], &mut []), Ok(()));
    assert_eq!(huf_decode(&[0x00], 0, 3, &inc_hdec, &[], &mut []), Err(ExrError::TrailingData));
    assert_eq!(huf_decode(&[], 1, 3, &inc_hdec, &[], &mut []), Err(ExrError::UnexpectedEof));
}

fn build_table_from_lengths(lengths: &[u64]) -> (Vec<u64>, Vec<u64>, Vec<LongCode>) {
    let mut hcode = Vec::from(lengths);
    let i_m = lengths.len() - 1;
    huf_canonical_code_table(&mut hcode, 0, i_m).expect("canonical table");
    let mut hdec = vec![0u64; HUF_DECSIZE];
    let mut long_counts = vec![0u32; HUF_DECSIZE];
    let mut long_syms = Vec::new();
    huf_build_dec_table(&hcode, (0, i_m), &mut hdec, &mut long_counts, &mut long_syms, 0, usize::MAX)
        .expect("build decode table");
    (hcode, hdec, long_syms)
}

fn emit_canonical(bits: &mut Vec<u8>, hcode: &[u64], sym: usize) {
    let entry = hcode[sym];
    push_code(bits, entry >> 6, (entry & 63) as u32);
}

#[test]
fn huf_decode_fast_loop_transitions_rlc_long_and_14bit() {
    // 4-symbol 2-bit table: symbols 0..=2 are literals, symbol 3 is RLC (SPECIAL_BIT set).
    let (hc4, hd4, ls4) = build_table_from_lengths(&[2, 2, 2, 2]);
    let q = 1usize << (HUF_DECBITS - 2);
    assert_eq!(hd4[0] & (1u64 << 62), 0);
    assert_ne!(hd4[3 * q] & (1u64 << 62), 0);
    for prefix_len in 1..=7usize {
        let mut bits = Vec::new();
        let mut want = Vec::new();
        for i in 0..prefix_len {
            let s = i % 3;
            emit_canonical(&mut bits, &hc4, s);
            want.push(s as u16);
        }
        emit_canonical(&mut bits, &hc4, 3);
        push_code(&mut bits, 5, 8);
        let prev = *want.last().expect("non-empty prefix");
        want.resize(want.len() + 5, prev);
        for i in 0..36usize {
            let s = (i + 1) % 3;
            emit_canonical(&mut bits, &hc4, s);
            want.push(s as u16);
        }
        let (data, n_bits) = pack_bits(&bits, 0xFF);
        let mut out = vec![0xBEEFu16; want.len()];
        huf_decode(&data, n_bits, 3, &hd4, &ls4, &mut out).expect("decode fast+rlc+fast");
        assert_eq!(out, want, "rlc transition at prefix_len={prefix_len}");
    }

    // Transition from the 4-symbol fast loop into >14-bit LONG_BIT codes at each quad lane.
    let (hc58, hd58, ls58) = build_max_len_58_table();
    for lane in 0..4usize {
        for long_sym in [14usize, 28, 57] {
            let mut bits = Vec::new();
            let mut want = Vec::new();
            for i in 0..(4 + lane) {
                let s = i % 3;
                emit_canonical(&mut bits, &hc58, s);
                want.push(s as u16);
            }
            emit_canonical(&mut bits, &hc58, long_sym);
            want.push(long_sym as u16);
            for i in 0..24usize {
                let s = (i + 1) % 4;
                emit_canonical(&mut bits, &hc58, s);
                want.push(s as u16);
            }
            let (data, n_bits) = pack_bits(&bits, 0xFF);
            let mut out = vec![0xBEEFu16; want.len()];
            huf_decode(&data, n_bits, 58, &hd58, &ls58, &mut out).expect("decode fast+long+fast");
            assert_eq!(out, want, "long_sym={long_sym} lane={lane}");
        }
    }

    // Kraft-sum-1 table with four 14-bit codes (three literals 12..=14 and RLC 15) plus 1..=7-bit tails.
    let lengths14 = [1u64, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 14, 14, 14, 14];
    let (hc14, hd14, ls14) = build_table_from_lengths(&lengths14);
    for tail_sym in 0..7usize {
        let mut bits = Vec::new();
        let mut want = Vec::new();
        for i in 0..16usize {
            let s = 12 + (i % 3);
            emit_canonical(&mut bits, &hc14, s);
            want.push(s as u16);
        }
        emit_canonical(&mut bits, &hc14, tail_sym);
        want.push(tail_sym as u16);
        let (data, n_bits) = pack_bits(&bits, 0xFF);
        assert_eq!(n_bits & 7, tail_sym + 1);
        let mut out = vec![0u16; want.len()];
        huf_decode(&data, n_bits, 15, &hd14, &ls14, &mut out).expect("decode 14-bit quads");
        assert_eq!(out, want, "tail_sym={tail_sym}");
        assert_eq!(
            huf_decode(&data, n_bits + 1, 15, &hd14, &ls14, &mut out),
            Err(ExrError::TrailingData)
        );
    }
}

#[test]
fn huf_decode_synthetic_hdec_corrupt_mid_quad_and_table_collisions() {
    let q = 1usize << (HUF_DECBITS - 2);
    let mut syn = vec![0u64; HUF_DECSIZE];
    syn[..q].fill((2u64 << 32) | 10);
    syn[q..2 * q].fill((2u64 << 32) | 20);
    syn[2 * q..3 * q].fill((2u64 << 32) | 3); // RLC = 3 without SPECIAL_BIT

    for prefix_len in 0..8usize {
        if prefix_len > 0 {
            let mut bits = Vec::new();
            let mut want = Vec::new();
            for i in 0..prefix_len {
                push_code(&mut bits, (i & 1) as u64, 2);
                want.push(if (i & 1) == 0 { 10 } else { 20 });
            }
            push_code(&mut bits, 2, 2); // synthetic RLC
            push_code(&mut bits, 3, 8);
            let prev = *want.last().expect("prefix");
            want.resize(want.len() + 3, prev);
            for _ in 0..32usize {
                push_code(&mut bits, 0, 2);
                want.push(10);
            }
            let (data, n_bits) = pack_bits(&bits, 0xFF);
            let mut out = vec![0u16; want.len()];
            huf_decode(&data, n_bits, 3, &syn, &[], &mut out).expect("synthetic rlc without flag");
            assert_eq!(out, want);
        }

        // Corrupt 0 slot mid-quad preserves exact partial output before the failing lane.
        let mut bad_bits = Vec::new();
        let mut prefix = Vec::new();
        for i in 0..prefix_len {
            push_code(&mut bad_bits, (i & 1) as u64, 2);
            prefix.push(if (i & 1) == 0 { 10u16 } else { 20u16 });
        }
        push_code(&mut bad_bits, 3, 2);
        for _ in 0..40usize {
            push_code(&mut bad_bits, 0, 2);
        }
        let (bad_data, bad_n_bits) = pack_bits(&bad_bits, 0);
        let mut partial = vec![0xBEEFu16; 16];
        assert_eq!(
            huf_decode(&bad_data, bad_n_bits, 3, &syn, &[], &mut partial),
            Err(ExrError::InvalidData)
        );
        assert_eq!(&partial[..prefix_len], prefix.as_slice(), "corrupt prefix_len={prefix_len}");
        assert!(partial[prefix_len..].iter().all(|&v| v == 0xBEEF));
    }

    // Synthetic symbol exceeding u16::MAX without SPECIAL_BIT returns InvalidData mid-quad.
    syn[3 * q..].fill((2u64 << 32) | (u64::from(u16::MAX) + 1));
    let mut bits = Vec::new();
    for _ in 0..5usize {
        push_code(&mut bits, 0, 2);
    }
    push_code(&mut bits, 3, 2);
    for _ in 0..40usize {
        push_code(&mut bits, 0, 2);
    }
    let (data, n_bits) = pack_bits(&bits, 0);
    let mut out = vec![0xBEEFu16; 16];
    assert_eq!(huf_decode(&data, n_bits, 3, &syn, &[], &mut out), Err(ExrError::InvalidData));
    assert_eq!(&out[..5], &[10, 10, 10, 10, 10]);
    assert!(out[5..].iter().all(|&v| v == 0xBEEF));

    // Shorter code spanning an occupied slot at start + 1 (short or long) must fail.
    let mut hdec = vec![0u64; HUF_DECSIZE];
    let mut lc = vec![0u32; HUF_DECSIZE];
    let mut ls = Vec::new();
    let short_collide = [14u64 | (1u64 << 6), 13u64];
    assert_eq!(
        huf_build_dec_table(&short_collide, (0, 1), &mut hdec, &mut lc, &mut ls, 0, usize::MAX),
        Err(ExrError::InvalidData)
    );
    let long_collide = [15u64 | (3u64 << 6), 13u64];
    assert_eq!(
        huf_build_dec_table(&long_collide, (0, 1), &mut hdec, &mut lc, &mut ls, 0, usize::MAX),
        Err(ExrError::InvalidData)
    );
}

#[test]
fn huf_decode_short_buffers_and_small_outputs() {
    let (hc, hd, ls) = build_table_from_lengths(&[1, 2, 2]);
    // full_bytes < 8 and >= 8 with 1..=7-bit remainders and short output lengths 1..=3.
    for count in 1..=48usize {
        let mut bits = Vec::new();
        let mut want = Vec::new();
        for i in 0..count {
            let s = usize::from((i % 3) != 0);
            emit_canonical(&mut bits, &hc, s);
            want.push(s as u16);
        }
        let (data, n_bits) = pack_bits(&bits, 0xFF);
        let mut out = vec![0u16; count];
        huf_decode(&data, n_bits, 2, &hd, &ls, &mut out).expect("short decode");
        assert_eq!(out, want);
    }
    let long_data = [0xFFu8; 10];
    for out_len in 1..=3usize {
        let mut out = vec![0u16; out_len];
        assert_eq!(
            huf_decode(&long_data, 80, 2, &hd, &ls, &mut out),
            Err(ExrError::TrailingData)
        );
    }
}

#[test]
fn reverse_lut_from_bitmap_window_matches_full_scan() {
    let check = |min_nz: usize, slice: &[u8]| {
        let mut full = [0u8; 8192];
        full[min_nz..min_nz + slice.len()].copy_from_slice(slice);
        let expected = ref_reverse_lut(&full);
        let mut lut = vec![0xBEEFu16; 1 << 16];
        let max_val = reverse_lut_from_bitmap_window(min_nz, slice, &mut lut);
        assert_eq!(usize::from(max_val) + 1, expected.len(), "min_nz={min_nz} len={}", slice.len());
        assert_eq!(&lut[..expected.len()], expected.as_slice());
        if expected.len() < lut.len() {
            assert_eq!(lut[expected.len()], 0xBEEF);
        }
    };
    check(0, &[]);
    check(0, &[0x00]);
    check(0, &[0x01]);
    check(0, &[0x03]);
    check(0, &[0x00, 0x80]);
    check(0, &[0xFF; 7]);
    check(0, &[0xFF; 8]);
    check(0, &[0xFE; 9]);
    check(5, &[]);
    check(1, &[0x01]);
    check(7, &[0x81, 0x42, 0x24]);
    check(8183, &[0xFF; 9]);
    check(8184, &[0xFF; 8]);
    check(8191, &[0x80]);
    check(4095, &[0x00; 17]);

    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    for _ in 0..64usize {
        let a = (lcg(&mut seed) >> 51) as usize; // 0..8192
        let b = (lcg(&mut seed) >> 51) as usize;
        let (min_nz, max_nz) = if a <= b { (a, b) } else { (b, a) };
        let len = (max_nz - min_nz + 1).min(33);
        let mut slice = vec![0u8; len];
        for byte in &mut slice {
            *byte = (lcg(&mut seed) >> 56) as u8;
        }
        check(min_nz, &slice);
    }
}

#[test]
fn wav2_decode_ox1_matches_ox2_even_and_odd() {
    let mut seed = 0xCAFE_F00D_1234_5678u64;
    let dims = [1usize, 2, 3, 4, 5, 7, 8, 9, 16, 17, 33];
    for &nx in &dims {
        for &ny in &dims {
            let src: Vec<u16> = (0..nx * ny).map(|_| (lcg(&mut seed) >> 48) as u16).collect();
            for max_val in [16_383u16, 16_384] {
                let mut plain = src.clone();
                wav2_decode(&mut plain, 0, nx, 1, ny, nx, max_val);

                let mut inter = vec![0xA55Au16; nx * ny * 2];
                for (i, &v) in src.iter().enumerate() {
                    inter[i * 2] = v;
                }
                wav2_decode(&mut inter, 0, nx, 2, ny, nx * 2, max_val);
                for i in 0..nx * ny {
                    assert_eq!(plain[i], inter[i * 2], "nx={nx} ny={ny} max={max_val} i={i}");
                    assert_eq!(inter[i * 2 + 1], 0xA55A);
                }

                let mut padded = vec![0x5AA5u16; nx * ny + 10];
                padded[5..5 + nx * ny].copy_from_slice(&src);
                wav2_decode(&mut padded, 5, nx, 1, ny, nx, max_val);
                assert_eq!(&padded[5..5 + nx * ny], plain.as_slice());
                assert!(padded[..5].iter().chain(&padded[5 + nx * ny..]).all(|&v| v == 0x5AA5));
            }
        }
    }
}
