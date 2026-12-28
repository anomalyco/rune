use alloc::vec;
use alloc::vec::Vec;

use super::{EncodeOptions, compress, compress_with_options, is_all_same_byte, match_len};
use crate::decode::decompress;
use crate::error::ZstdError;
use crate::fse::{RevBitReader, RevBitWriter};
use crate::huffman::{HuffTable, MAX_HUFF_BITS};

fn scalar_match_len(src: &[u8], a: usize, b: usize, limit: usize) -> usize {
    let mut n = 0usize;
    while n < limit && src[a + n] == src[b + n] {
        n += 1;
    }
    n
}

fn encode_huff_stream(codes: &[(u16, u8); 256], syms: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut bw = RevBitWriter::new(&mut out);
    for &s in syms.iter().rev() {
        let (code, nb) = codes[usize::from(s)];
        bw.write_bits(u32::from(code), nb);
    }
    bw.finish();
    out
}

fn pack_four_streams(parts: [&[u8]; 4]) -> Vec<u8> {
    let mut out = Vec::with_capacity(6 + parts.iter().map(|p| p.len()).sum::<usize>());
    for part in &parts[..3] {
        out.extend_from_slice(&(part.len() as u16).to_le_bytes());
    }
    for part in parts {
        out.extend_from_slice(part);
    }
    out
}

fn encode_huff_four(codes: &[(u16, u8); 256], msg: &[u8]) -> Vec<u8> {
    let chunk = msg.len().div_ceil(4);
    let b0 = encode_huff_stream(codes, &msg[..chunk]);
    let b1 = encode_huff_stream(codes, &msg[chunk..chunk * 2]);
    let b2 = encode_huff_stream(codes, &msg[chunk * 2..chunk * 3]);
    let b3 = encode_huff_stream(codes, &msg[chunk * 3..]);
    pack_four_streams([&b0, &b1, &b2, &b3])
}

#[test]
fn match_len_swar_alignments_mismatches_and_overlap() {
    assert_eq!(match_len(&[], 0, 0, 0), 0);
    let empty_check = [1u8, 2, 3, 4];
    for pos in 0..=empty_check.len() {
        assert_eq!(match_len(&empty_check, pos, pos, 0), 0);
    }

    let mut buf = vec![0x3Cu8; 360];
    for align in 0..=32usize {
        let a = align;
        let b = 33 + (align * 3) % 33;
        buf.fill(0x3C);
        assert_eq!(match_len(&buf, a, a, 266), 266);
        assert_eq!(match_len(&buf, a, b, 266), 266);
        for diff in 0..=265usize {
            buf[b + diff] ^= 0x81;
            assert_eq!(match_len(&buf, a, b, 266), diff);
            assert_eq!(match_len(&buf, a, b, diff), diff);
            buf[b + diff] = 0x3C;
        }
    }

    for a in 0..=32usize {
        for period in [1usize, 3, 7, 8] {
            for (idx, slot) in buf.iter_mut().enumerate() {
                *slot = b'a' + (idx % period) as u8;
            }
            for diff in 0..=40usize {
                let target = a + period + diff;
                let saved = buf[target];
                buf[target] = saved.wrapping_add(1);
                let expected = scalar_match_len(&buf, a, a + period, 48);
                assert_eq!(match_len(&buf, a, a + period, 48), expected);
                buf[target] = saved;
            }
        }
    }
}

#[test]
fn is_all_same_byte_alignments_lengths_and_flips() {
    assert!(is_all_same_byte(&[]));
    let mut buf = vec![0u8; 300];
    for fill in [0x00u8, 0x5A, 0xFF] {
        buf.fill(fill);
        for start in 0..=32usize {
            for len in 0..=40usize {
                assert!(is_all_same_byte(&buf[start..start + len]));
                for pos in 0..len {
                    buf[start + pos] ^= 0x80;
                    assert_eq!(is_all_same_byte(&buf[start..start + len]), len == 1);
                    buf[start + pos] = fill;
                }
            }
        }
        for len in [63usize, 64, 65, 127, 128, 129, 255, 256, 257] {
            assert!(is_all_same_byte(&buf[3..3 + len]));
            for pos in [0, 1, 7, 8, len / 2, len - 8, len - 2, len - 1] {
                buf[3 + pos] ^= 0x01;
                assert!(!is_all_same_byte(&buf[3..3 + len]));
                buf[3 + pos] = fill;
            }
        }
    }
}

#[test]
fn refill_56_matches_scalar_reader_across_widths_and_sentinels() {
    assert!(usize::from(MAX_HUFF_BITS) * 4 <= 57);
    for len in 9..=32usize {
        for shift in 0..8u8 {
            let mut data = vec![0u8; len];
            for (i, slot) in data[..len - 1].iter_mut().enumerate() {
                *slot = (i as u8).wrapping_mul(73).wrapping_add(shift.wrapping_mul(19));
            }
            let sentinel = 1u8 << shift;
            data[len - 1] = sentinel | ((len as u8).wrapping_mul(41) & (sentinel - 1));
            for mode in 0..3u8 {
                let mut fast = RevBitReader::new(&data).unwrap();
                let mut scalar = RevBitReader::new(&data).unwrap();
                let mut step = 0u8;
                while fast.can_fast_refill() {
                    fast.refill_56();
                    for _ in 0..4 {
                        let w = match mode {
                            0 => 1,
                            1 => MAX_HUFF_BITS,
                            _ => (step % MAX_HUFF_BITS) + 1,
                        };
                        step = step.wrapping_add(1);
                        let got = fast.peek_buffered(w);
                        fast.consume_buffered(w);
                        assert_eq!(scalar.read_bits(w), Ok(got));
                        assert_eq!(fast.remaining(), scalar.remaining());
                    }
                }
                while !scalar.is_empty() {
                    assert_eq!(fast.read_bits(1), scalar.read_bits(1));
                }
                assert!(fast.is_empty());
            }
        }
    }
}

#[test]
fn huffman_unrolled_single_and_four_streams_boundaries() {
    let mut t1 = HuffTable::new();
    t1.build_from_weights(&[1]).unwrap();
    let c1 = t1.build_codes();

    let mut t11 = HuffTable::new();
    t11.build_from_weights(&[1, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10]).unwrap();
    let c11 = t11.build_codes();

    let mut out = Vec::new();
    for len in (0..=200usize).chain([255, 256, 257, 258, 259, 512, 513, 514, 515]) {
        let msg1: Vec<u8> = (0..len).map(|i| (i & 1) as u8).collect();
        out.clear();
        t1.decode_stream(&encode_huff_stream(&c1, &msg1), &mut out, len).unwrap();
        assert_eq!(out, msg1);

        let msg11_max: Vec<u8> = (0..len).map(|i| (i & 1) as u8).collect();
        out.clear();
        t11.decode_stream(&encode_huff_stream(&c11, &msg11_max), &mut out, len).unwrap();
        assert_eq!(out, msg11_max);

        let msg11_mix: Vec<u8> = (0..len).map(|i| ((i * 5 + 1) % 12) as u8).collect();
        out.clear();
        out.extend_from_slice(&[0xEE, 0xDD]);
        t11.decode_stream(&encode_huff_stream(&c11, &msg11_mix), &mut out, len).unwrap();
        assert_eq!(&out[..2], &[0xEE, 0xDD]);
        assert_eq!(&out[2..], msg11_mix.as_slice());
    }

    for regen in (6..=200usize).chain([255, 256, 257, 258, 259, 271, 272, 273, 512, 513, 514, 515]) {
        let msg1: Vec<u8> = (0..regen).map(|i| ((i * 3 + 1) & 1) as u8).collect();
        out.clear();
        t1.decode_four_streams(&encode_huff_four(&c1, &msg1), &mut out, regen).unwrap();
        assert_eq!(out, msg1);

        let msg11_max: Vec<u8> = (0..regen).map(|i| (i & 1) as u8).collect();
        out.clear();
        t11.decode_four_streams(&encode_huff_four(&c11, &msg11_max), &mut out, regen).unwrap();
        assert_eq!(out, msg11_max);

        let chunk = regen.div_ceil(4);
        let msg11_asym: Vec<u8> = (0..regen)
            .map(|i| if i < chunk { 11 } else { (i % 12) as u8 })
            .collect();
        out.clear();
        t11.decode_four_streams(&encode_huff_four(&c11, &msg11_asym), &mut out, regen).unwrap();
        assert_eq!(out, msg11_asym);
    }

    // All 8 sentinel bit positions (`0..8`) across single-stream and 4-stream unrolled paths.
    for shift in 0..8usize {
        let single: Vec<u8> = (0..96 + shift).map(|i| (i & 1) as u8).collect();
        let enc = encode_huff_stream(&c1, &single);
        assert_eq!(7 - enc[enc.len() - 1].leading_zeros() as usize, shift);
        out.clear();
        t1.decode_stream(&enc, &mut out, single.len()).unwrap();
        assert_eq!(out, single);

        let quad: Vec<u8> = (0..4 * (96 + shift)).map(|i| (i & 1) as u8).collect();
        out.clear();
        t1.decode_four_streams(&encode_huff_four(&c1, &quad), &mut out, quad.len()).unwrap();
        assert_eq!(out, quad);
    }
}

#[test]
fn huffman_unrolled_rejects_short_overlong_and_zero_sentinel() {
    let mut t11 = HuffTable::new();
    t11.build_from_weights(&[1, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10]).unwrap();
    let c11 = t11.build_codes();

    let syms64: Vec<u8> = (0..64).map(|i| (i & 1) as u8).collect();
    let s63 = encode_huff_stream(&c11, &syms64[..63]);
    let s64 = encode_huff_stream(&c11, &syms64);
    let mut syms65 = syms64.clone();
    syms65.push(0);
    let s65 = encode_huff_stream(&c11, &syms65);
    let mut s_zero = s64.clone();
    *s_zero.last_mut().unwrap() = 0;

    let mut out = Vec::new();
    assert_eq!(t11.decode_stream(&s64, &mut out, 63), Err(ZstdError::InvalidHuffmanTable));
    assert_eq!(t11.decode_stream(&s64, &mut out, 65), Err(ZstdError::InvalidHuffmanTable));
    assert_eq!(t11.decode_stream(&s_zero, &mut out, 64), Err(ZstdError::MalformedBitstream));

    for bad_lane in 0..4usize {
        for (bad, err) in [
            (s63.as_slice(), ZstdError::InvalidHuffmanTable),
            (s65.as_slice(), ZstdError::InvalidHuffmanTable),
            (s_zero.as_slice(), ZstdError::MalformedBitstream),
        ] {
            let mut parts = [s64.as_slice(); 4];
            parts[bad_lane] = bad;
            assert_eq!(t11.decode_four_streams(&pack_four_streams(parts), &mut out, 256), Err(err));
        }
    }
}

#[test]
fn encode_decode_roundtrip_and_eof_match_boundaries() {
    let chain_eof = b"ABCD1!ABCD123456!ABCD1234567890123456!ABCD1234567890123456".to_vec();
    let mut overlap_run = vec![b'x'];
    overlap_run.resize(601, b'a');
    overlap_run.push(b'y');
    let mut rle_flip_first = vec![b'Z'; 128];
    rle_flip_first[0] = b'A';
    let mut rle_flip_last = vec![b'Z'; 128];
    rle_flip_last[127] = b'A';
    let mut rle_literals = vec![b'R'; 48];
    rle_literals.extend_from_slice(b"0123456789abcdef0123456789abcdef");
    rle_literals.extend_from_slice(b"0123456789abcdef0123456789abcdef");
    let mut state = 0x1234_5678u32;
    let mut pseudo_rand = Vec::with_capacity(1024);
    for _ in 0..1024 {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        pseudo_rand.push((state >> 24) as u8);
    }

    let mut cases: Vec<Vec<u8>> = vec![
        Vec::new(),
        vec![0x42],
        vec![0x42, 0x42],
        vec![0x42, 0x43],
        vec![b'Z'; 15],
        vec![b'Z'; 16],
        vec![b'Z'; 128],
        vec![b'Z'; 4096],
        rle_flip_first,
        rle_flip_last,
        chain_eof,
        overlap_run,
        rle_literals,
        pseudo_rand,
    ];
    for phrase_len in [4usize, 7, 8, 9, 16, 20, 32, 64] {
        let mut s = Vec::new();
        let phrase: Vec<u8> = (0..phrase_len).map(|i| b'a' + (i % 23) as u8).collect();
        s.extend_from_slice(&phrase);
        s.extend_from_slice(b"###");
        s.extend_from_slice(&phrase);
        cases.push(s);
    }

    for input in &cases {
        for level in [-1, 0, 1, 3, 6, 12, 22] {
            let encoded = compress(input, level);
            assert_eq!(decompress(&encoded).unwrap(), *input);
        }
    }

    // Multi-block boundary with 1 KiB window and trailing checksum (`best_len == block_end - pos`).
    let mut multi = Vec::with_capacity(3072);
    for i in 0..3072usize {
        multi.push(if i % 64 < 32 { b'Q' } else { (i % 29) as u8 });
    }
    let opts = EncodeOptions::new(6).with_window_log(10).with_checksum(true);
    let encoded = compress_with_options(&multi, opts);
    assert_eq!(decompress(&encoded).unwrap(), multi);
}
#[test]
fn huffman_and_custom_fse_roundtrip_across_distributions() {
    let mut state = 0x1234_5678_9ABC_DEF0u64;
    let mut next_u64 = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };

    // 1. ASCII-only skewed literals (direct 4-bit or FSE weights): 1-stream (<1024) and 4-stream.
    for len in [128usize, 700, 1024, 4096, 20_000] {
        let mut buf = Vec::with_capacity(len);
        let alphabet = b"eeeeaaaaiiiioooonnnrrrtttlssscdupmhbgfywk";
        for _ in 0..len {
            buf.push(alphabet[(next_u64() as usize) % alphabet.len()]);
        }
        for level in [3, 6, 19] {
            let enc = compress_with_options(&buf, EncodeOptions::new(level).with_checksum(true));
            assert_eq!(decompress(&enc).unwrap(), buf, "ascii len={len} level={level}");
            if len >= 700 {
                assert!(enc.len() < buf.len(), "expected Huffman shrinkage for len={len}");
            }
        }
    }

    // 2. Full-byte skewed binary exercising FSE-compressed Huffman weights for both even and odd
    // `max_sym` above the 128-weight direct-table limit (including 129, 130, 254, 255).
    for max_sym in [129u8, 130, 199, 200, 254, 255] {
        let mut buf = Vec::with_capacity(6000);
        for s in 0..=max_sym {
            buf.push(s);
        }
        while buf.len() < 6000 {
            let r = next_u64();
            let b = if (r & 3) != 0 {
                (r >> 8) as u8 & 0x07
            } else {
                ((r >> 8) as usize % (usize::from(max_sym) + 1)) as u8
            };
            buf.push(b);
        }
        buf.push(max_sym);
        for level in [3, 6, 19] {
            let enc = compress_with_options(&buf, EncodeOptions::new(level).with_checksum(true));
            assert_eq!(decompress(&enc).unwrap(), buf, "max_sym={max_sym} level={level}");
            assert!(enc.len() < buf.len(), "expected binary shrinkage for max_sym={max_sym}");
        }
    }

    // 3. Fibonacci-like skewed frequencies that force >11-bit unconstrained Huffman depth (Kraft
    // overflow redistribution) with symbols shuffled to keep literals non-trivial.
    let mut fib = Vec::new();
    let (mut a, mut b) = (1usize, 1usize);
    for sym in 0u8..20 {
        fib.extend(core::iter::repeat_n(sym, a));
        let next = a + b;
        a = b;
        b = next;
    }
    for i in (1..fib.len()).rev() {
        let j = (next_u64() as usize) % (i + 1);
        fib.swap(i, j);
    }
    let enc_fib = compress_with_options(&fib, EncodeOptions::new(19).with_checksum(true));
    assert_eq!(decompress(&enc_fib).unwrap(), fib);
    assert!(enc_fib.len() < fib.len());

    // 4. Zero-sequence Huffman-only block (16-symbol pseudo-random stream, no 4-byte repeats).
    let mut no_seq = Vec::with_capacity(2048);
    for _ in 0..2048 {
        no_seq.push((next_u64() as u8) & 0x0F);
    }
    let enc_ns = compress_with_options(&no_seq, EncodeOptions::new(6).with_checksum(true));
    assert_eq!(decompress(&enc_ns).unwrap(), no_seq);
    assert!(enc_ns.len() < no_seq.len() * 3 / 4);

    // 5. Reuse a single `EncodeScratch` across changing levels and window logs.
    let mut scratch = super::EncodeScratch::new();
    let mut out = Vec::new();
    for (level, wlog) in [(1, 10), (19, 20), (3, 12), (6, 18), (0, 16), (22, 23)] {
        out.clear();
        super::compress_with_scratch(
            &fib,
            EncodeOptions::new(level).with_window_log(wlog).with_checksum(true),
            &mut out,
            &mut scratch,
        );
        assert_eq!(decompress(&out).unwrap(), fib, "scratch reuse level={level} wlog={wlog}");
    }
}

#[test]
fn high_level_matches_past_64k_window_and_streams_cleanly() {
    let mut state = 0xCAFE_BABE_DEAD_BEEFu64;
    let mut next_byte = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 24) as u8
    };

    let anchor: Vec<u8> = (0..8 * 1024).map(|_| next_byte()).collect();
    let gap: Vec<u8> = (0..192 * 1024).map(|_| next_byte()).collect();
    let mut data = Vec::with_capacity(anchor.len() * 2 + gap.len());
    data.extend_from_slice(&anchor);
    data.extend_from_slice(&gap);
    data.extend_from_slice(&anchor);

    let l1 = compress_with_options(&data, EncodeOptions::new(1).with_window_log(20));
    let l6 = compress_with_options(
        &data,
        EncodeOptions::new(6).with_window_log(20).with_checksum(true),
    );
    let l19 = compress_with_options(
        &data,
        EncodeOptions::new(19).with_window_log(23).with_checksum(true),
    );
    assert_eq!(decompress(&l1).unwrap(), data);
    assert_eq!(decompress(&l6).unwrap(), data);
    assert_eq!(decompress(&l19).unwrap(), data);
    assert!(
        l6.len() + 7000 < l1.len(),
        "expected level 6 ({}) to match 8 KiB anchor past 192 KiB gap vs level 1 ({})",
        l6.len(),
        l1.len()
    );
    assert!(
        l19.len() + 7000 < l1.len(),
        "expected level 19 ({}) to match 8 KiB anchor past 192 KiB gap vs level 1 ({})",
        l19.len(),
        l1.len()
    );

    #[cfg(feature = "std")]
    {
        use std::io::Write as _;
        // Exercise streaming window compaction (`enc_win = 256 KiB` at level 6, `> 2 * enc_win`).
        let mut stream_in = Vec::with_capacity(600 * 1024);
        for i in 0..3 {
            stream_in.extend_from_slice(&data);
            stream_in.push(i as u8);
        }
        let mut enc = crate::Encoder::new(Vec::new(), 6);
        enc.window_log(20).unwrap();
        enc.include_checksum(true).unwrap();
        for chunk in stream_in.chunks(37 * 1024) {
            enc.write_all(chunk).unwrap();
        }
        let compressed = enc.finish().unwrap();
        assert_eq!(decompress(&compressed).unwrap(), stream_in);
    }
}
