use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use core::mem::size_of;

use crate::{CodecError, DecodeLimits};

use super::super::DisposalMethod;
use super::super::lzw::LzwState;
use super::{GifDecoder, decode_first_frame_rgba8};

fn prng_bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut s = seed;
    (0..len)
        .map(|_| {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (s >> 33) as u8
        })
        .collect()
}

struct LsbWriter {
    bytes: Vec<u8>,
    buf: u32,
    bits: u8,
}

impl LsbWriter {
    fn new() -> Self {
        Self { bytes: Vec::new(), buf: 0, bits: 0 }
    }

    fn write(&mut self, code: u16, width: u8) {
        self.buf |= u32::from(code) << self.bits;
        self.bits += width;
        while self.bits >= 8 {
            self.bytes.push((self.buf & 0xFF) as u8);
            self.buf >>= 8;
            self.bits -= 8;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.bytes.push((self.buf & 0xFF) as u8);
        }
        self.bytes
    }
}

fn lzw_encode_gif(
    indices: &[u8],
    min_code_size: u8,
    defer_clear: bool,
    delayed_clear_after: Option<usize>,
    emit_eoi: bool,
) -> Vec<u8> {
    let clear = 1u16 << min_code_size;
    let eoi = clear + 1;
    let mut code_size = min_code_size + 1;
    let mut next_code = eoi + 1;
    let mut dict: BTreeMap<(u16, u8), u16> = BTreeMap::new();
    let mut w = LsbWriter::new();
    w.write(clear, code_size);
    if indices.is_empty() {
        if emit_eoi {
            w.write(eoi, code_size);
        }
        return w.finish();
    }
    let mut prefix = u16::from(indices[0]);
    let mut full_codes = 0usize;
    let mut cleared_once = false;
    for &k in &indices[1..] {
        if let Some(&c) = dict.get(&(prefix, k)) {
            prefix = c;
        } else {
            w.write(prefix, code_size);
            if next_code < 4096 {
                dict.insert((prefix, k), next_code);
                if next_code == (1u16 << code_size) && code_size < 12 {
                    code_size += 1;
                }
                next_code += 1;
            } else if let Some(delay) = delayed_clear_after.filter(|_| !cleared_once) {
                full_codes += 1;
                if full_codes >= delay {
                    w.write(clear, code_size);
                    dict.clear();
                    code_size = min_code_size + 1;
                    next_code = eoi + 1;
                    cleared_once = true;
                }
            } else if !defer_clear {
                w.write(clear, code_size);
                dict.clear();
                code_size = min_code_size + 1;
                next_code = eoi + 1;
            }
            prefix = u16::from(k);
        }
    }
    w.write(prefix, code_size);
    if emit_eoi {
        w.write(eoi, code_size);
    }
    w.finish()
}

fn push_sub_blocks_pattern(out: &mut Vec<u8>, data: &[u8], pattern: &[usize]) {
    let mut i = 0usize;
    let mut pi = 0usize;
    while i < data.len() {
        let step = pattern[pi % pattern.len()].clamp(1, 255);
        pi += 1;
        let end = (i + step).min(data.len());
        out.push((end - i) as u8);
        out.extend_from_slice(&data[i..end]);
        i = end;
    }
    out.push(0);
}

fn interlace_indices(w: usize, h: usize, linear: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(linear.len());
    for (start, step) in [(0, 8), (4, 8), (2, 4), (1, 2)] {
        let mut y = start;
        while y < h {
            out.extend_from_slice(&linear[y * w..(y + 1) * w]);
            y += step;
        }
    }
    out
}

fn push_header(out: &mut Vec<u8>, w: u16, h: u16, gct: &[[u8; 3]]) {
    out.extend_from_slice(b"GIF89a");
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&h.to_le_bytes());
    let bits = (gct.len().trailing_zeros() as u8) - 1;
    out.push(0x80 | bits);
    out.push(0);
    out.push(0);
    for rgb in gct {
        out.extend_from_slice(rgb);
    }
}

fn push_gce(out: &mut Vec<u8>, dispose: u8, delay: u16, transparent: Option<u8>) {
    let packed = (dispose << 2) | u8::from(transparent.is_some());
    out.extend_from_slice(&[0x21, 0xF9, 0x04, packed]);
    out.extend_from_slice(&delay.to_le_bytes());
    out.push(transparent.unwrap_or(0));
    out.push(0x00);
}

fn push_frame_pattern(
    out: &mut Vec<u8>,
    w: u16,
    h: u16,
    interlaced: bool,
    lct: Option<&[[u8; 3]]>,
    min_code_size: u8,
    encoded: &[u8],
    pattern: &[usize],
) {
    out.push(0x2C);
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&h.to_le_bytes());
    let mut packed = if interlaced { 0x40 } else { 0 };
    if let Some(pal) = lct {
        packed |= 0x80 | ((pal.len().trailing_zeros() as u8) - 1);
    }
    out.push(packed);
    if let Some(pal) = lct {
        for rgb in pal {
            out.extend_from_slice(rgb);
        }
    }
    out.push(min_code_size);
    push_sub_blocks_pattern(out, encoded, pattern);
}

fn palette_256() -> Vec<[u8; 3]> {
    (0..=255u8).map(|i| [i, i.wrapping_mul(37), 255 - i]).collect()
}

fn expand_rgba(indices: &[u8], pal: &[[u8; 3]], transparent: Option<u8>) -> Vec<u8> {
    let mut out = Vec::with_capacity(indices.len() * 4);
    for &idx in indices {
        if transparent == Some(idx) {
            out.extend_from_slice(&[0, 0, 0, 0]);
        } else if let Some(&[r, g, b]) = pal.get(usize::from(idx)) {
            out.extend_from_slice(&[r, g, b, 255]);
        } else {
            out.extend_from_slice(&[0, 0, 0, 255]);
        }
    }
    out
}

#[test]
fn lzw_state_size_and_decode_limits() {
    let lzw_size = size_of::<LzwState>();
    assert_eq!(lzw_size, 28 * 1024);
    // Must stay within `rune-image`'s 32 KiB LZW scratch floor.
    assert!(lzw_size <= 32 * 1024);

    let pal = [[10, 20, 30], [40, 50, 60]];
    let mut g = Vec::new();
    push_header(&mut g, 1, 1, &pal);
    let enc = lzw_encode_gif(&[1], 2, false, None, true);
    push_frame_pattern(&mut g, 1, 1, false, None, 2, &enc, &[255]);
    g.push(0x3B);

    assert_eq!(
        decode_first_frame_rgba8(&g, DecodeLimits::new(16, 16, 256, lzw_size - 1)),
        Err(CodecError::MemoryLimitExceeded { needed: Some(lzw_size), max: lzw_size - 1 })
    );
    let (_, fr) =
        decode_first_frame_rgba8(&g, DecodeLimits::new(16, 16, 256, lzw_size)).unwrap();
    assert_eq!(fr.pixels, [40, 50, 60, 255]);

    // Output byte budget still rejects frames exceeding `max_bytes` before allocation.
    let (w, h) = (100u16, 100u16);
    let rgba_len = usize::from(w) * usize::from(h) * 4;
    let pixels = vec![0u8; usize::from(w) * usize::from(h)];
    let mut big = Vec::new();
    push_header(&mut big, w, h, &pal);
    let big_enc = lzw_encode_gif(&pixels, 2, false, None, true);
    push_frame_pattern(&mut big, w, h, false, None, 2, &big_enc, &[255]);
    big.push(0x3B);
    assert_eq!(
        decode_first_frame_rgba8(&big, DecodeLimits::new(256, 256, 65_536, rgba_len - 1)),
        Err(CodecError::MemoryLimitExceeded { needed: Some(rgba_len), max: rgba_len - 1 })
    );
    assert!(
        decode_first_frame_rgba8(&big, DecodeLimits::new(256, 256, 65_536, rgba_len)).is_ok()
    );
}

#[test]
fn bit_reader_sub_block_boundaries_and_all_min_code_sizes() {
    let pal = palette_256();
    let limits = DecodeLimits::default();
    let (w, h) = (37u16, 29u16);
    let raw = prng_bytes(0x517C_C1B7, usize::from(w) * usize::from(h));
    let patterns: &[&[usize]] = &[
        &[1],
        &[7],
        &[8],
        &[9],
        &[15],
        &[16],
        &[17],
        &[255],
        &[1, 8, 7, 9, 2, 16, 6, 10, 255],
    ];

    for mcs in 2u8..=8 {
        let mask = ((1u16 << mcs) - 1) as u8;
        let indices: Vec<u8> = raw.iter().map(|&b| b & mask).collect();
        let expected = expand_rgba(&indices, &pal, None);
        let enc = lzw_encode_gif(&indices, mcs, false, None, true);
        for &pattern in patterns {
            let mut g = Vec::new();
            push_header(&mut g, w, h, &pal);
            push_frame_pattern(&mut g, w, h, false, None, mcs, &enc, pattern);
            g.push(0x3B);
            let mut dec = GifDecoder::new(&g, limits).unwrap();
            let fr = dec.next_frame().unwrap().unwrap();
            assert_eq!(fr.pixels, expected, "mcs={mcs} pattern={pattern:?}");
            assert!(dec.next_frame().unwrap().is_none(), "mcs={mcs} pattern={pattern:?}");
        }
    }

    // Sweep every sub-block size across 1..=33 and the upper 250..=255 edge at mcs = 8.
    let expected8 = expand_rgba(&raw, &pal, None);
    let enc8 = lzw_encode_gif(&raw, 8, false, None, true);
    for chunk in (1..=33usize).chain(250..=255) {
        let mut g = Vec::new();
        push_header(&mut g, w, h, &pal);
        push_frame_pattern(&mut g, w, h, false, None, 8, &enc8, &[chunk]);
        g.push(0x3B);
        let (_, fr) = decode_first_frame_rgba8(&g, limits).unwrap();
        assert_eq!(fr.pixels, expected8, "chunk={chunk}");
    }
}

#[test]
fn kwkwk_chains_and_deferred_clear_at_4096() {
    let pal = palette_256();
    let limits = DecodeLimits::default();

    // Consecutive KwKwK codes: clear(4), 0, 6=[0,0], 7=[0,0,0], 8=[0,0,0,0] (4-bit), eoi(5).
    let mut bw1 = LsbWriter::new();
    for (code, bits) in [(4, 3), (0, 3), (6, 3), (7, 3), (8, 4), (5, 4)] {
        bw1.write(code, bits);
    }
    let mut g1 = Vec::new();
    push_header(&mut g1, 10, 1, &pal);
    push_frame_pattern(&mut g1, 10, 1, false, None, 2, &bw1.finish(), &[1, 8]);
    g1.push(0x3B);
    let (_, fr1) = decode_first_frame_rgba8(&g1, limits).unwrap();
    assert_eq!(fr1.pixels, expand_rgba(&[0; 10], &pal, None));

    // Multi-symbol KwKwK verifying `first[prev] != suffix[prev]`:
    // clear(4), 1, 2 (6=[1,2]), 6 (7=[2,1], cs->4), 8 (KwKwK [1,2,1]), 9 (KwKwK [1,2,1,1]), eoi(5).
    let mut bw2 = LsbWriter::new();
    for (code, bits) in [(4, 3), (1, 3), (2, 3), (6, 3), (8, 4), (9, 4), (5, 4)] {
        bw2.write(code, bits);
    }
    let mut g2 = Vec::new();
    push_header(&mut g2, 11, 1, &pal);
    push_frame_pattern(&mut g2, 11, 1, false, None, 2, &bw2.finish(), &[7, 8, 9]);
    g2.push(0x3B);
    let (_, fr2) = decode_first_frame_rgba8(&g2, limits).unwrap();
    assert_eq!(fr2.pixels, expand_rgba(&[1, 2, 1, 2, 1, 2, 1, 1, 2, 1, 1], &pal, None));

    // Multi-symbol KwKwK landing directly on slot 4095, followed by reusing 4095 while full
    // (`next_code == 4096`) and a deferred 12-bit clear code reset.
    let clear = 256u16;
    let eoi = 257u16;
    let mut bw3 = LsbWriter::new();
    let mut cs = 9u8;
    let mut next_code = 258u16;
    let mut expected_idx = Vec::new();
    bw3.write(clear, cs);
    bw3.write(0, cs);
    expected_idx.push(0u8);
    // Insert 258 = [0, 3], then 259..=4093 with root symbols.
    for i in 0u32..(4094 - 258) {
        let sym = ((i * 17 + 3) & 0xFF) as u8;
        bw3.write(u16::from(sym), cs);
        expected_idx.push(sym);
        next_code += 1;
        if next_code == (1u16 << cs) && cs < 12 {
            cs += 1;
        }
    }
    // Emit 258 = [0, 3] to insert slot 4094 and advance `next_code` to 4095.
    bw3.write(258, cs);
    expected_idx.extend_from_slice(&[0, 3]);
    next_code += 1;
    assert_eq!((next_code, cs), (4095, 12));
    // KwKwK at 4095: prev = 258 = [0, 3] -> emits [0, 3, 0] (`first[258] == 0 != 3`).
    bw3.write(4095, cs);
    expected_idx.extend_from_slice(&[0, 3, 0]);
    // Reuse 4095 while dictionary is full (`next_code == 4096`).
    bw3.write(4095, cs);
    expected_idx.extend_from_slice(&[0, 3, 0]);
    // Deferred clear at 12 bits resets back to 9 bits.
    bw3.write(clear, cs);
    cs = 9;
    bw3.write(42, cs);
    expected_idx.push(42);
    bw3.write(eoi, cs);

    let len3 = expected_idx.len() as u16;
    let mut g3 = Vec::new();
    push_header(&mut g3, len3, 1, &pal);
    push_frame_pattern(&mut g3, len3, 1, false, None, 8, &bw3.finish(), &[7, 8, 9]);
    g3.push(0x3B);
    let (_, fr3) = decode_first_frame_rgba8(&g3, limits).unwrap();
    assert_eq!(fr3.pixels, expand_rgba(&expected_idx, &pal, None));

    // Saturate 4096 codes with delayed explicit clear after 500 full-table emissions.
    let (w, h) = (150u16, 120u16);
    let mut raw = prng_bytes(0xD1CE_F00D, usize::from(w) * usize::from(h));
    for b in &mut raw[800..1300] {
        *b = 5;
    }
    for mcs in [2u8, 3, 5, 8] {
        let mask = ((1u16 << mcs) - 1) as u8;
        let idx: Vec<u8> = raw.iter().map(|&b| b & mask).collect();
        let expected = expand_rgba(&idx, &pal, None);
        for (defer, delayed) in [(true, None), (true, Some(500))] {
            let enc = lzw_encode_gif(&idx, mcs, defer, delayed, true);
            for pattern in [&[7usize][..], &[8], &[9], &[255]] {
                let mut g = Vec::new();
                push_header(&mut g, w, h, &pal);
                push_frame_pattern(&mut g, w, h, false, None, mcs, &enc, pattern);
                g.push(0x3B);
                let (_, fr) = decode_first_frame_rgba8(&g, limits).unwrap();
                assert_eq!(fr.pixels, expected, "mcs={mcs} delayed={delayed:?} pat={pattern:?}");
            }
        }
    }
}

#[test]
fn omitted_eoi_truncation_trailing_data_and_boundary_errors() {
    let pal = palette_256();
    let limits = DecodeLimits::default();

    // Omitted EOI on full non-interlaced and interlaced frames across 8-byte refill edges.
    let idx = prng_bytes(0xA11C_E001, 64);
    let expected = expand_rgba(&idx, &pal, None);
    for interlaced in [false, true] {
        let src = if interlaced { interlace_indices(8, 8, &idx) } else { idx.clone() };
        let enc_no_eoi = lzw_encode_gif(&src, 8, false, None, false);
        for pattern in [&[7usize][..], &[8], &[9], &[16], &[255]] {
            let mut g = Vec::new();
            push_header(&mut g, 8, 8, &pal);
            push_frame_pattern(&mut g, 8, 8, interlaced, None, 8, &enc_no_eoi, pattern);
            g.push(0x3B);
            let (_, fr) = decode_first_frame_rgba8(&g, limits).unwrap();
            assert_eq!(fr.pixels, expected, "no-eoi interlaced={interlaced} pat={pattern:?}");
        }
    }

    // Missing 0x00 terminator after full frame with EOI returns UnexpectedEof.
    let enc_ok = lzw_encode_gif(&idx, 8, false, None, true);
    let mut no_term = Vec::new();
    push_header(&mut no_term, 8, 8, &pal);
    push_frame_pattern(&mut no_term, 8, 8, false, None, 8, &enc_ok, &[16]);
    no_term.pop(); // drop 0x00 sub-block terminator
    assert_eq!(decode_first_frame_rgba8(&no_term, limits).unwrap_err(), CodecError::UnexpectedEof);

    // 1 pixel short (with and without EOI) on linear and interlaced frames returns UnexpectedEof.
    for interlaced in [false, true] {
        for emit_eoi in [true, false] {
            let short = lzw_encode_gif(&idx[..63], 8, false, None, emit_eoi);
            let mut g = Vec::new();
            push_header(&mut g, 8, 8, &pal);
            push_frame_pattern(&mut g, 8, 8, interlaced, None, 8, &short, &[8]);
            g.push(0x3B);
            assert_eq!(
                decode_first_frame_rgba8(&g, limits).unwrap_err(),
                CodecError::UnexpectedEof
            );
        }
    }

    // TrailingData: extra root pixel, multi-pixel dictionary overflow, and KwKwK overflow.
    for interlaced in [false, true] {
        let mut over = idx.clone();
        over.push(9);
        let enc_over = lzw_encode_gif(&over, 8, false, None, true);
        let mut g = Vec::new();
        push_header(&mut g, 8, 8, &pal);
        push_frame_pattern(&mut g, 8, 8, interlaced, None, 8, &enc_over, &[8]);
        g.push(0x3B);
        assert_eq!(decode_first_frame_rgba8(&g, limits).unwrap_err(), CodecError::TrailingData);
    }

    // Multi-pixel dictionary code overflowing 2 remaining pixels:
    // clear(4), 1, 2 (6=[1,2]), 6 (7=[2,1], cs->4), 3 (8=[1,2,3]), 8 -> 1+1+2+1+3 = 8 > 7.
    let mut bw_over = LsbWriter::new();
    for (code, bits) in [(4, 3), (1, 3), (2, 3), (6, 3), (3, 4), (8, 4), (5, 4)] {
        bw_over.write(code, bits);
    }
    let mut g_multi = Vec::new();
    push_header(&mut g_multi, 7, 1, &pal);
    push_frame_pattern(&mut g_multi, 7, 1, false, None, 2, &bw_over.finish(), &[16]);
    g_multi.push(0x3B);
    assert_eq!(decode_first_frame_rgba8(&g_multi, limits).unwrap_err(), CodecError::TrailingData);

    // KwKwK overflowing 1 remaining pixel (`[0, 0, 0]` into a 2x1 frame).
    let mut g_kw = Vec::new();
    push_header(&mut g_kw, 2, 1, &pal);
    push_frame_pattern(&mut g_kw, 2, 1, false, None, 2, &lzw_encode_gif(&[0, 0, 0], 2, false, None, true), &[8]);
    g_kw.push(0x3B);
    assert_eq!(decode_first_frame_rgba8(&g_kw, limits).unwrap_err(), CodecError::TrailingData);

    // InvalidLzwCode inside an 8+ byte sub-block followed by a truncated second sub-block must
    // report InvalidLzwCode without reading across the sub-block boundary.
    let mut bw_bad = LsbWriter::new();
    bw_bad.write(4, 3); // clear
    bw_bad.write(7, 3); // invalid (> next_code = 6)
    let mut bad_bytes = bw_bad.finish();
    bad_bytes.resize(12, 0);
    let mut g_bad = Vec::new();
    push_header(&mut g_bad, 4, 4, &pal);
    g_bad.extend_from_slice(&[0x2C, 0, 0, 0, 0, 4, 0, 4, 0, 0, 2]);
    g_bad.push(bad_bytes.len() as u8);
    g_bad.extend_from_slice(&bad_bytes);
    g_bad.extend_from_slice(&[20, 1, 2]); // truncated second sub-block
    assert_eq!(decode_first_frame_rgba8(&g_bad, limits).unwrap_err(), CodecError::InvalidLzwCode);

    // Mid-stream clear resets prev_code so immediate KwKwK (6) fails with InvalidLzwCode.
    let mut bw_mid = LsbWriter::new();
    for (code, bits) in [(4, 3), (1, 3), (4, 3), (6, 3)] {
        bw_mid.write(code, bits);
    }
    let mut g_mid = Vec::new();
    push_header(&mut g_mid, 2, 2, &pal);
    push_frame_pattern(&mut g_mid, 2, 2, false, None, 2, &bw_mid.finish(), &[8]);
    g_mid.push(0x3B);
    assert_eq!(decode_first_frame_rgba8(&g_mid, limits).unwrap_err(), CodecError::InvalidLzwCode);
}

#[test]
fn interlaced_four_pass_and_transparency() {
    let pal = palette_256();
    let limits = DecodeLimits::default();
    let transparent = Some(13u8);

    for w in [1u16, 2, 7, 13] {
        for h in [1u16, 2, 3, 4, 5, 6, 7, 8, 9, 10, 17] {
            let linear = prng_bytes(u64::from(w) * 31 + u64::from(h), usize::from(w) * usize::from(h));
            let inter = interlace_indices(usize::from(w), usize::from(h), &linear);
            let enc = lzw_encode_gif(&inter, 8, false, None, true);
            let mut g = Vec::new();
            push_header(&mut g, w, h, &pal);
            push_gce(&mut g, 2, 4, transparent);
            push_frame_pattern(&mut g, w, h, true, None, 8, &enc, &[7, 8, 9]);
            g.push(0x3B);

            // Seed output with non-zero bytes to verify interlaced decoding overwrites every pixel.
            let mut out = vec![0xAAu8; usize::from(w) * usize::from(h) * 4];
            let mut dec = GifDecoder::new(&g, limits).unwrap();
            let info = dec.next_frame_into(&mut out).unwrap().unwrap();
            assert!(info.interlaced);
            assert_eq!(info.transparent, transparent);
            assert_eq!(info.dispose, DisposalMethod::Background);
            assert_eq!(out, expand_rgba(&linear, &pal, transparent), "interlace {w}x{h}");
        }
    }

    // Small 2-entry palette with out-of-range index 2 opaque and index 3 transparent.
    let small_pal = [[11, 22, 33], [44, 55, 66]];
    let mut g = Vec::new();
    push_header(&mut g, 4, 1, &small_pal);
    push_gce(&mut g, 0, 0, Some(3));
    let enc = lzw_encode_gif(&[0, 1, 2, 3], 2, false, None, true);
    push_frame_pattern(&mut g, 4, 1, false, None, 2, &enc, &[16]);
    g.push(0x3B);
    let (_, fr) = decode_first_frame_rgba8(&g, limits).unwrap();
    assert_eq!(fr.pixels, [11, 22, 33, 255, 44, 55, 66, 255, 0, 0, 0, 255, 0, 0, 0, 0]);
}

#[test]
fn multiframe_output_buffer_reuse_and_mixed_interlacing() {
    let gct = palette_256();
    let lct = [[9, 8, 7], [6, 5, 4], [3, 2, 1], [100, 150, 200]];
    let limits = DecodeLimits::default();

    let f0_idx = prng_bytes(10, 16 * 16);
    let f1_idx: Vec<u8> = prng_bytes(20, 3 * 5).into_iter().map(|b| b & 3).collect();
    let f2_lin: Vec<u8> = prng_bytes(30, 9 * 11).into_iter().map(|b| b & 31).collect();
    let f2_idx = interlace_indices(9, 11, &f2_lin);
    let f3_idx: Vec<u8> = prng_bytes(40, 16 * 16).into_iter().map(|b| b & 15).collect();
    let f4_idx = prng_bytes(50, 20 * 16);

    let mut gif = Vec::new();
    push_header(&mut gif, 20, 16, &gct);

    let mut f0_enc = lzw_encode_gif(&f0_idx, 8, false, None, true);
    f0_enc.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]); // trailing bytes after EOI
    push_frame_pattern(&mut gif, 16, 16, false, None, 8, &f0_enc, &[9]);

    push_gce(&mut gif, 2, 5, Some(1));
    push_frame_pattern(
        &mut gif,
        3,
        5,
        false,
        Some(&lct),
        2,
        &lzw_encode_gif(&f1_idx, 2, false, None, true),
        &[8],
    );

    push_gce(&mut gif, 3, 7, Some(3));
    push_frame_pattern(
        &mut gif,
        9,
        11,
        true,
        None,
        5,
        &lzw_encode_gif(&f2_idx, 5, false, None, true),
        &[7, 9],
    );

    push_gce(&mut gif, 1, 9, Some(0));
    push_frame_pattern(
        &mut gif,
        16,
        16,
        false,
        None,
        4,
        &lzw_encode_gif(&f3_idx, 4, false, None, true),
        &[16],
    );

    push_frame_pattern(
        &mut gif,
        20,
        16,
        false,
        None,
        8,
        &lzw_encode_gif(&f4_idx, 8, false, None, true),
        &[255],
    );
    gif.push(0x3B);

    let mut dec = GifDecoder::new(&gif, limits).unwrap();
    let mut out = Vec::new();

    let fi0 = dec.next_frame_into(&mut out).unwrap().unwrap();
    assert_eq!((fi0.width, fi0.height, fi0.interlaced), (16, 16, false));
    assert_eq!(out, expand_rgba(&f0_idx, &gct, None));
    let cap0 = out.capacity();
    assert!(cap0 >= 16 * 16 * 4);

    // Smaller non-interlaced, interlaced, and equal-size frames reuse `cap0` with no reallocation.
    let fi1 = dec.next_frame_into(&mut out).unwrap().unwrap();
    assert_eq!(fi1.dispose, DisposalMethod::Background);
    assert_eq!(out.capacity(), cap0);
    assert_eq!(out, expand_rgba(&f1_idx, &lct, Some(1)));

    let fi2 = dec.next_frame_into(&mut out).unwrap().unwrap();
    assert_eq!((fi2.interlaced, fi2.dispose), (true, DisposalMethod::Previous));
    assert_eq!(out.capacity(), cap0);
    assert_eq!(out, expand_rgba(&f2_lin, &gct, Some(3)));

    let fi3 = dec.next_frame_into(&mut out).unwrap().unwrap();
    assert_eq!((fi3.interlaced, fi3.dispose), (false, DisposalMethod::Keep));
    assert_eq!(out.capacity(), cap0);
    assert_eq!(out, expand_rgba(&f3_idx, &gct, Some(0)));

    // Larger frame grows capacity cleanly and overwrites all pixels.
    let fi4 = dec.next_frame_into(&mut out).unwrap().unwrap();
    assert_eq!((fi4.width, fi4.height), (20, 16));
    assert!(out.capacity() >= 20 * 16 * 4);
    assert_eq!(out, expand_rgba(&f4_idx, &gct, None));

    let final_snap = out.clone();
    assert!(dec.next_frame_into(&mut out).unwrap().is_none());
    assert_eq!(out, final_snap);
}

#[test]
fn prefilled_buffer_and_error_latching_preserve_contract() {
    let pal = [[1, 2, 3], [4, 5, 6]];
    let limits = DecodeLimits::default();

    let mut g = Vec::new();
    push_header(&mut g, 2, 2, &pal);
    push_frame_pattern(
        &mut g,
        2,
        2,
        false,
        None,
        2,
        &lzw_encode_gif(&[0, 1, 1, 0], 2, false, None, true),
        &[8],
    );
    // Second frame is truncated (3 pixels with mcs=8, no EOI).
    push_frame_pattern(
        &mut g,
        2,
        2,
        false,
        None,
        8,
        &lzw_encode_gif(&[0, 1, 0], 8, false, None, false),
        &[8],
    );
    g.push(0x3B);

    let mut dec = GifDecoder::new(&g, limits).unwrap();
    let mut out = vec![0xFFu8; 64];
    let cap = out.capacity();
    let fi0 = dec.next_frame_into(&mut out).unwrap().unwrap();
    assert_eq!((fi0.width, fi0.height), (2, 2));
    assert_eq!(out.capacity(), cap);
    assert_eq!(out, [1, 2, 3, 255, 4, 5, 6, 255, 4, 5, 6, 255, 1, 2, 3, 255]);

    assert_eq!(dec.next_frame_into(&mut out).unwrap_err(), CodecError::UnexpectedEof);
    assert!(out.len() <= 16);
    assert_eq!(out.capacity(), cap);
    let after_err = out.clone();
    assert_eq!(dec.next_frame_into(&mut out).unwrap_err(), CodecError::UnexpectedEof);
    assert_eq!(out, after_err);
}
