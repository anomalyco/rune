//! Unit tests for the 16-byte Adler-32 chunk update and guarded Huffman inflate fast path.

use alloc::vec;
use alloc::vec::Vec;
use core::iter::repeat_n;

use crate::adler32::{Adler32, adler32};
use crate::deflate::compress_raw;
use crate::error::DeflateError;
use crate::huffman::{
    FIXED_DIST_VIEW, FIXED_ENC_DIST, FIXED_ENC_LITLEN, FIXED_LITLEN_VIEW, FLAG_SUBTABLE,
    HuffmanTable, HuffmanView, TableKind, build_enc_codes,
};
use crate::stream::InflateScratch;
use crate::tables::{
    DIST_BASE, DIST_EXTRA, END_OF_BLOCK, FIXED_LITLEN_LENGTHS, MAX_BITS, MAX_DIST_SYMS,
    MAX_LITLEN_SYMS, dist_to_code, length_to_code,
};
use crate::zlib::{
    compress_zlib, decompress_zlib, decompress_zlib_with_retired, decompress_zlib_with_scratch,
};

use super::{
    BitReader, DIST_ROOT_BITS, FAST_IN_MARGIN, FAST_OUT_MARGIN, InflateLimits, LITLEN_ROOT_BITS,
    decompress_raw,
    inflate_huffman, inflate_huffman_fast, inflate_raw_stream, inflate_raw_stream_with_limits,
};

struct BitPacker {
    out: Vec<u8>,
    buf: u64,
    len: u32,
}

impl BitPacker {
    fn new() -> Self {
        Self {
            out: Vec::new(),
            buf: 0,
            len: 0,
        }
    }

    fn push(&mut self, val: u32, n: u32) {
        self.buf |= u64::from(val) << self.len;
        self.len += n;
        while self.len >= 8 {
            self.out.push((self.buf & 0xff) as u8);
            self.buf >>= 8;
            self.len -= 8;
        }
    }

    fn push_msb(&mut self, val: u32, n: u32) {
        self.push(val.reverse_bits() >> (32 - n), n);
    }

    fn push_fixed_lit(&mut self, byte: u8) {
        let sym = usize::from(byte);
        self.push(
            u32::from(FIXED_ENC_LITLEN[sym]),
            u32::from(FIXED_LITLEN_LENGTHS[sym]),
        );
    }

    fn push_fixed_match(&mut self, len: usize, dist: usize) {
        let (lsym, lextra, lval) = length_to_code(len);
        self.push(
            u32::from(FIXED_ENC_LITLEN[lsym]),
            u32::from(FIXED_LITLEN_LENGTHS[lsym]),
        );
        if lextra > 0 {
            self.push(u32::from(lval), u32::from(lextra));
        }
        let (dsym, dextra, dval) = dist_to_code(dist);
        self.push(u32::from(FIXED_ENC_DIST[dsym]), 5);
        if dextra > 0 {
            self.push(u32::from(dval), u32::from(dextra));
        }
    }

    fn push_fixed_eob(&mut self) {
        self.push_msb(0, 7);
    }

    fn align_byte(&mut self) {
        if self.len > 0 {
            self.out.push((self.buf & 0xff) as u8);
            self.buf = 0;
            self.len = 0;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        self.align_byte();
        self.out
    }
}

fn scalar_adler32(bytes: &[u8]) -> u32 {
    let mut a = 1u32;
    let mut b = 0u32;
    for &byte in bytes {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    (b << 16) | a
}

fn prng_bytes(len: usize, mut seed: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = seed;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        out.push(((z ^ (z >> 31)) & 0xff) as u8);
    }
    out
}

fn padded(raw: &[u8], tail_len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + tail_len);
    out.extend_from_slice(raw);
    out.extend(repeat_n(0xa5u8, tail_len));
    out
}

fn push_ref_match(out: &mut Vec<u8>, dist: usize, len: usize) {
    for _ in 0..len {
        let byte = out[out.len() - dist];
        out.push(byte);
    }
}

fn single_symbol_eob_header(include_sym_257: bool) -> BitPacker {
    let order: [usize; 18] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1];
    let mut p = BitPacker::new();
    p.push(1, 1); // BFINAL = 1
    p.push(2, 2); // BTYPE = 10 (dynamic)
    p.push(u32::from(include_sym_257), 5); // HLIT = 257 or 258
    p.push(0, 5); // HDIST = 1
    p.push(14, 4); // HCLEN = 18
    for sym in order {
        let len = match sym {
            18 => 1,
            0 | 1 => 2,
            _ => 0,
        };
        p.push(len, 3);
    }
    p.push_msb(0, 1);
    p.push(127, 7); // 138 zeros
    p.push_msb(0, 1);
    p.push(107, 7); // 118 zeros (total 256)
    p.push_msb(0b11, 2); // EOB (256) -> len 1
    if include_sym_257 {
        p.push_msb(0b11, 2); // 257 (len 3) -> len 1
    }
    p.push_msb(0b10, 2); // dist[0] -> len 0 (empty distance table)
    p
}

#[test]
fn adler32_nmax_boundaries_and_overflow_stress() {
    assert_eq!(adler32(b""), 0x0000_0001);
    assert_eq!(adler32(b"Wikipedia"), 0x11e6_0398);

    for len in 0..=64 {
        let data = prng_bytes(len, 0x1234 + len as u64);
        assert_eq!(adler32(&data), scalar_adler32(&data), "len={len}");
    }
    for len in [
        255, 256, 257, 271, 272, 273, 511, 512, 513, 4_095, 4_096, 4_097, 5_551, 5_552, 5_553,
        8_191, 8_192, 8_193, 11_103, 11_104, 11_105,
    ] {
        let data = prng_bytes(len, 0x5678 + len as u64);
        assert_eq!(adler32(&data), scalar_adler32(&data), "len={len}");
    }

    let ff_nmax = vec![0xffu8; 5_552];
    let ff_triple = vec![0xffu8; 5_552 * 3];
    assert_eq!(adler32(&ff_nmax), 0xf18f_9b8c);
    assert_eq!(adler32(&ff_triple), 0x29a0_d2b1);

    // Worst-case reduced starting state `(a = 65_520, b = 65_520)` across 4 KiB and NMAX blocks.
    let mut worst = Adler32::from_checksum(0xfff0_fff0);
    worst.update(&ff_nmax);
    assert_eq!(worst.finalize(), 0xc62e_9b8a);
    for len in [4_096, 4_097, 8_192] {
        let ff = vec![0xffu8; len];
        let mut h = Adler32::from_checksum(0xfff0_fff0);
        h.update(&ff);
        let (mut a, mut b) = (65_520u32, 65_520u32);
        for &byte in &ff {
            a = (a + u32::from(byte)) % 65_521;
            b = (b + a) % 65_521;
        }
        assert_eq!(h.finalize(), (b << 16) | a, "worst 0xff len={len}");
    }

    for len in [255, 256, 257, 512, 4_095, 4_096, 4_097, 5_551, 5_552, 5_553, 8_192, 4_096 * 3 + 7]
    {
        let data = vec![0xffu8; len];
        assert_eq!(adler32(&data), scalar_adler32(&data), "0xff len={len}");
    }
}

#[test]
fn adler32_incremental_chunked_updates() {
    let data = prng_bytes(12_000, 0x9abc_def0);
    let expected = scalar_adler32(&data);
    for step in [1, 3, 7, 15, 16, 17, 31, 64, 255, 256, 257, 4_095, 4_096, 4_097, 5_551, 5_552, 5_553] {
        let mut hasher = Adler32::new();
        for chunk in data.chunks(step) {
            hasher.update(chunk);
            hasher.update(&[]);
        }
        assert_eq!(hasher.checksum(), expected, "step={step}");
        assert_eq!(hasher.finalize(), expected, "step={step}");
    }
}

#[test]
fn inflate_fast_path_single_symbol_incomplete_tree_and_invalid_zero_entry() {
    let mut ok = single_symbol_eob_header(false);
    ok.push(0, 1);
    let ok_raw = ok.finish();
    let ok_padded = padded(&ok_raw, 16);
    let mut out = Vec::with_capacity(1024);
    assert_eq!(
        inflate_raw_stream(&ok_padded, 0, &mut out, 1024),
        Ok(ok_raw.len())
    );
    assert!(out.is_empty());

    let mut bad = single_symbol_eob_header(false);
    bad.push(1, 1); // unassigned code 1 -> zero slot in root table
    let bad_padded = padded(&bad.finish(), 16);
    out.clear();
    assert_eq!(
        inflate_raw_stream(&bad_padded, 0, &mut out, 1024),
        Err(DeflateError::InvalidHuffmanTree)
    );

    // Complete 2-symbol litlen tree (`256`, `257`) with empty distance table: match must fail.
    let mut empty_dist = single_symbol_eob_header(true);
    empty_dist.push(1, 1); // symbol 257
    empty_dist.push(0, 1); // symbol 256
    let empty_dist_padded = padded(&empty_dist.finish(), 16);
    out.clear();
    assert_eq!(
        inflate_raw_stream(&empty_dist_padded, 0, &mut out, 1024),
        Err(DeflateError::InvalidHuffmanTree)
    );

    // Direct 1-symbol incomplete literal tree: bit 0 emits 'A', bit 1 hits zero slot on both
    // the first and second literal slots without looping.
    let mut lt1_lens = [0u8; MAX_LITLEN_SYMS];
    lt1_lens[usize::from(b'A')] = 1;
    let mut lt1 = HuffmanTable::default();
    lt1.build(&lt1_lens, MAX_BITS, LITLEN_ROOT_BITS, TableKind::LitLen)
        .unwrap();
    let no_dist = HuffmanView {
        entries: &[],
        table_bits: 0,
    };
    for count in [1usize, 2usize] {
        let mut bp = BitPacker::new();
        for _ in 0..count {
            bp.push(0, 1);
        }
        bp.push(1, 1);
        let stream = padded(&bp.finish(), 16);
        let mut bits = BitReader::new(&stream, 0);
        let mut dst = Vec::with_capacity(512);
        assert_eq!(
            inflate_huffman(
                &mut bits,
                lt1.as_view(),
                no_dist,
                &mut dst,
                0,
                InflateLimits::new(512),
            ),
            Err(DeflateError::InvalidHuffmanTree)
        );
        assert_eq!(dst.len(), count);
    }

    // Direct 1-symbol incomplete distance tree: distance bit 1 hits zero slot after a match.
    let mut llens = [0u8; MAX_LITLEN_SYMS];
    llens[usize::from(b'A')] = 1;
    llens[usize::from(b'B')] = 2;
    llens[257] = 3;
    llens[usize::from(END_OF_BLOCK)] = 3;
    let mut lit = HuffmanTable::default();
    lit.build(&llens, MAX_BITS, LITLEN_ROOT_BITS, TableKind::LitLen)
        .unwrap();
    let mut lcodes = [0u16; MAX_LITLEN_SYMS];
    build_enc_codes(&llens, MAX_BITS, &mut lcodes);
    let mut dt1 = HuffmanTable::default();
    dt1.build(&[1u8], MAX_BITS, DIST_ROOT_BITS, TableKind::Dist)
        .unwrap();
    let mut bp = BitPacker::new();
    bp.push(u32::from(lcodes[usize::from(b'A')]), 1);
    bp.push(u32::from(lcodes[257]), 3);
    bp.push(1, 1); // unassigned distance code 1
    let stream = padded(&bp.finish(), 16);
    let mut bits = BitReader::new(&stream, 0);
    let mut dst = Vec::with_capacity(512);
    assert_eq!(
        inflate_huffman(
            &mut bits,
            lit.as_view(),
            dt1.as_view(),
            &mut dst,
            0,
            InflateLimits::new(512),
        ),
        Err(DeflateError::InvalidHuffmanTree)
    );
}

#[test]
fn inflate_fast_path_subtable_redirects_and_reentry() {
    // 11-bit distance codes force `FLAG_SUBTABLE` fallback (`DIST_ROOT_BITS = 8`) and verify
    // token rollback and fast-loop re-entry (both standalone match and literal + match).
    let mut dlens = [0u8; MAX_DIST_SYMS];
    for (i, slot) in dlens.iter_mut().take(11).enumerate() {
        *slot = (i + 1) as u8;
    }
    dlens[11] = 11;
    let mut dist_table = HuffmanTable::default();
    dist_table
        .build(&dlens, MAX_BITS, DIST_ROOT_BITS, TableKind::Dist)
        .unwrap();
    assert!(
        dist_table.as_view().entries[..(1usize << DIST_ROOT_BITS)]
            .iter()
            .any(|&e| e & FLAG_SUBTABLE != 0)
    );
    let mut dcodes = [0u16; MAX_DIST_SYMS];
    build_enc_codes(&dlens, MAX_BITS, &mut dcodes);

    let mut llens = [0u8; MAX_LITLEN_SYMS];
    llens[usize::from(b'A')] = 1;
    llens[usize::from(b'B')] = 2;
    llens[257] = 3;
    llens[usize::from(END_OF_BLOCK)] = 3;
    let mut lit_table = HuffmanTable::default();
    lit_table
        .build(&llens, MAX_BITS, LITLEN_ROOT_BITS, TableKind::LitLen)
        .unwrap();
    let mut lcodes = [0u16; MAX_LITLEN_SYMS];
    build_enc_codes(&llens, MAX_BITS, &mut lcodes);

    let mut bp = BitPacker::new();
    let mut expected = Vec::new();
    for i in 0..60 {
        let ch = if i % 3 == 0 { b'B' } else { b'A' };
        let sym = usize::from(ch);
        bp.push(u32::from(lcodes[sym]), u32::from(llens[sym]));
        expected.push(ch);
    }
    bp.push(u32::from(lcodes[257]), 3);
    bp.push(u32::from(dcodes[10]), u32::from(dlens[10]));
    bp.push(5, u32::from(DIST_EXTRA[10]));
    push_ref_match(&mut expected, usize::from(DIST_BASE[10]) + 5, 3);

    bp.push(u32::from(lcodes[usize::from(b'A')]), 1);
    expected.push(b'A');
    bp.push(u32::from(lcodes[257]), 3);
    bp.push(u32::from(dcodes[11]), u32::from(dlens[11]));
    bp.push(7, u32::from(DIST_EXTRA[11]));
    push_ref_match(&mut expected, usize::from(DIST_BASE[11]) + 7, 3);

    for _ in 0..16 {
        bp.push(u32::from(lcodes[usize::from(b'B')]), 2);
        expected.push(b'B');
    }
    bp.push(u32::from(lcodes[usize::from(END_OF_BLOCK)]), 3);

    let raw = bp.finish();
    let stream = padded(&raw, 16);
    let mut bits = BitReader::new(&stream, 0);
    let mut out = Vec::with_capacity(4096);
    inflate_huffman(
        &mut bits,
        lit_table.as_view(),
        dist_table.as_view(),
        &mut out,
        0,
        InflateLimits::new(4096),
    )
    .unwrap();
    assert!(bits.len < 64 && (bits.buf >> bits.len) == 0);
    bits.align_byte();
    assert_eq!(out, expected);
    assert_eq!(bits.pos, raw.len());

    // 12-bit literal/length codes force `FLAG_SUBTABLE` fallback (`LITLEN_ROOT_BITS = 10`).
    let mut ll12 = [0u8; MAX_LITLEN_SYMS];
    for i in 0..11 {
        ll12[usize::from(b'a') + i] = (i + 1) as u8;
    }
    ll12[usize::from(b'z')] = 12;
    ll12[usize::from(END_OF_BLOCK)] = 12;
    let mut lt12 = HuffmanTable::default();
    lt12.build(&ll12, MAX_BITS, LITLEN_ROOT_BITS, TableKind::LitLen)
        .unwrap();
    let mut lc12 = [0u16; MAX_LITLEN_SYMS];
    build_enc_codes(&ll12, MAX_BITS, &mut lc12);

    let msg = b"aaabbbcccdddeeefffggghhhiiijjjkkkzzzaaazzz";
    let mut bp12 = BitPacker::new();
    for &ch in msg {
        let sym = usize::from(ch);
        bp12.push(u32::from(lc12[sym]), u32::from(ll12[sym]));
    }
    bp12.push(u32::from(lc12[usize::from(END_OF_BLOCK)]), 12);
    let raw12 = bp12.finish();
    // Stop early via a tight `fast_in_end` to verify the zero-masked handoff invariant, then
    // finish the 12-bit subtable stream via `inflate_huffman`.
    let stream12 = padded(&raw12, 24);
    let mut bits12 = BitReader::new(&stream12, 0);
    let mut out12 = Vec::with_capacity(4096);
    let no_dist = HuffmanView {
        entries: &[],
        table_bits: 0,
    };
    let finished = inflate_huffman_fast(
        &mut bits12,
        lt12.as_view(),
        no_dist,
        &mut out12,
        0,
        32_768,
        0,
        4096 - FAST_OUT_MARGIN,
    )
    .unwrap();
    assert!(!finished);
    assert!(bits12.len < 64 && (bits12.buf >> bits12.len) == 0);
    inflate_huffman(
        &mut bits12,
        lt12.as_view(),
        no_dist,
        &mut out12,
        0,
        InflateLimits::new(4096),
    )
    .unwrap();
    bits12.align_byte();
    assert_eq!(out12, msg);
    assert_eq!(bits12.pos, raw12.len());
}

#[test]
fn inflate_fast_path_overlapping_lz77_and_invalid_tokens() {
    let mut bp = BitPacker::new();
    bp.push(1, 1);
    bp.push(1, 2);
    let mut expected = Vec::new();
    for i in 0u8..16 {
        bp.push_fixed_lit(0x20 + i);
        expected.push(0x20 + i);
    }
    for dist in 1usize..=16 {
        for len in [dist + 2, dist * 3 + 1, 258] {
            bp.push_fixed_match(len, dist);
            push_ref_match(&mut expected, dist, len);
        }
    }
    bp.push_fixed_eob();

    let raw = bp.finish();
    let stream = padded(&raw, 16);
    let cap = expected.len() + 1024;
    let mut out = Vec::with_capacity(cap);
    assert_eq!(inflate_raw_stream(&stream, 0, &mut out, cap), Ok(raw.len()));
    assert_eq!(out, expected);

    // Reserved length symbols `286`/`287` inside the fast loop.
    for code in [0b1100_0110u32, 0b1100_0111u32] {
        let mut p = BitPacker::new();
        p.push(1, 1);
        p.push(1, 2);
        p.push_msb(code, 8);
        p.push_fixed_eob();
        let mut dst = Vec::with_capacity(1024);
        assert_eq!(
            inflate_raw_stream(&padded(&p.finish(), 16), 0, &mut dst, 1024),
            Err(DeflateError::InvalidSymbol)
        );
    }

    // Reserved distance symbols `30`/`31` inside the fast loop.
    for dcode in [30u32, 31u32] {
        let mut p = BitPacker::new();
        p.push(1, 1);
        p.push(1, 2);
        p.push_fixed_lit(b'A');
        p.push_msb(1, 7); // symbol 257 (len 3)
        p.push_msb(dcode, 5);
        p.push_fixed_eob();
        let mut dst = Vec::with_capacity(1024);
        assert_eq!(
            inflate_raw_stream(&padded(&p.finish(), 16), 0, &mut dst, 1024),
            Err(DeflateError::InvalidSymbol)
        );
    }

    // Distance reaching into a pre-existing `out` prefix must fail.
    let mut p = BitPacker::new();
    p.push(1, 1);
    p.push(1, 2);
    p.push_fixed_match(3, 1);
    p.push_fixed_eob();
    let mut dst = Vec::with_capacity(1024);
    dst.extend_from_slice(b"existing-prefix!");
    assert_eq!(
        inflate_raw_stream(&padded(&p.finish(), 16), 0, &mut dst, 1024),
        Err(DeflateError::InvalidDistance)
    );
}

#[test]
fn inflate_fast_path_eob_alignment_and_zlib_trailing_checksum() {
    // 9-bit fixed literals (`0x90..=0xff`) sweep EOB across all 8 bit alignments `0..=7`.
    for k in 0..8usize {
        let mut bp = BitPacker::new();
        bp.push(1, 1);
        bp.push(1, 2);
        let mut expected = Vec::new();
        for _ in 0..8 {
            bp.push_fixed_lit(b'A');
            expected.push(b'A');
        }
        for _ in 0..k {
            bp.push_fixed_lit(0x90);
            expected.push(0x90);
        }
        bp.push_fixed_eob();
        let raw = bp.finish();
        let stream = padded(&raw, 24);
        let mut bits = BitReader::new(&stream, 0);
        assert_eq!(bits.read_bits(3).unwrap(), 0b011);
        let mut out = Vec::with_capacity(1024);
        let eob = inflate_huffman_fast(
            &mut bits,
            FIXED_LITLEN_VIEW,
            FIXED_DIST_VIEW,
            &mut out,
            0,
            32_768,
            stream.len() - FAST_IN_MARGIN,
            1024 - FAST_OUT_MARGIN,
        )
        .unwrap();
        assert!(eob, "k={k}");
        assert!(bits.len < 64 && (bits.buf >> bits.len) == 0, "k={k}");
        bits.align_byte();
        assert_eq!(out, expected, "k={k}");
        assert_eq!(bits.pos, raw.len(), "k={k}");
    }

    // Multi-block stream: non-final fixed (fast path) -> non-final stored -> final fixed.
    let mut multi = BitPacker::new();
    multi.push(0, 1);
    multi.push(1, 2);
    let part1 = b"first-block-payload-with-fast-path-literals";
    for &b in part1 {
        multi.push_fixed_lit(b);
    }
    multi.push_fixed_eob();
    multi.push(0, 1);
    multi.push(0, 2);
    multi.align_byte();
    let part2 = b"stored-middle";
    let p2_len = part2.len() as u16;
    let mut raw_multi = multi.finish();
    raw_multi.extend_from_slice(&p2_len.to_le_bytes());
    raw_multi.extend_from_slice(&(!p2_len).to_le_bytes());
    raw_multi.extend_from_slice(part2);
    let mut tail_block = BitPacker::new();
    tail_block.push(1, 1);
    tail_block.push(1, 2);
    let part3 = b"final-block-tail";
    for &b in part3 {
        tail_block.push_fixed_lit(b);
    }
    tail_block.push_fixed_eob();
    raw_multi.extend_from_slice(&tail_block.finish());

    let mut expected_multi = Vec::new();
    expected_multi.extend_from_slice(part1);
    expected_multi.extend_from_slice(part2);
    expected_multi.extend_from_slice(part3);
    let mut out_multi = Vec::with_capacity(4096);
    assert_eq!(
        inflate_raw_stream(&padded(&raw_multi, 16), 0, &mut out_multi, 4096),
        Ok(raw_multi.len())
    );
    assert_eq!(out_multi, expected_multi);

    // Zlib round-trip with trailing bytes and Adler-32 trailer mismatch detection.
    let mut scratch = InflateScratch::new();
    for len in [0, 1, 15, 16, 17, 259, 260, 261, 5_552, 20_000] {
        let payload = prng_bytes(len, 0xfeed + len as u64);
        let z = compress_zlib(&payload, 6);
        assert_eq!(decompress_zlib(&z).unwrap(), payload);

        let z_padded = padded(&z, 12);
        let mut out = Vec::with_capacity(len + 1024);
        assert_eq!(
            decompress_zlib_with_scratch(&z_padded, &mut out, len + 1024, &mut scratch),
            Ok(z.len())
        );
        assert_eq!(out, payload);

        let mut corrupt = z.clone();
        let last = corrupt.len() - 1;
        corrupt[last] ^= 0x01;
        assert_eq!(decompress_zlib(&corrupt), Err(DeflateError::ChecksumMismatch));
    }
}

#[test]
fn inflate_fast_path_limits_growth_and_truncations() {
    let mut sample = Vec::with_capacity(13 * 300);
    for _ in 0..300 {
        sample.extend_from_slice(b"hello world! ");
    }
    let packed = compress_raw(&sample, 6);

    // Exact cap and cap smaller than pre-allocated `Vec` capacity.
    let mut scratch = InflateScratch::new();
    let mut out = Vec::with_capacity(sample.len() + 4096);
    assert_eq!(
        inflate_raw_stream_with_limits(
            &packed,
            0,
            &mut out,
            InflateLimits::new(sample.len()),
            &mut scratch,
        ),
        Ok(packed.len())
    );
    assert_eq!(out, sample);

    out.clear();
    assert!(matches!(
        inflate_raw_stream_with_limits(
            &packed,
            0,
            &mut out,
            InflateLimits::new(sample.len() - 1),
            &mut scratch,
        ),
        Err(DeflateError::OutputLimitExceeded { needed: Some(_) })
    ));

    // `max_output_bytes` right at `FAST_OUT_MARGIN` boundaries with large backing capacity.
    for cap in [259usize, 260, 261, FAST_OUT_MARGIN - 1, FAST_OUT_MARGIN, FAST_OUT_MARGIN + 1] {
        let payload = prng_bytes(cap, 0x3333 + cap as u64);
        let raw = compress_raw(&payload, 6);
        let mut dst = Vec::with_capacity(4096);
        assert_eq!(inflate_raw_stream(&raw, 0, &mut dst, cap), Ok(raw.len()));
        assert_eq!(dst, payload);
        dst.clear();
        assert!(matches!(
            inflate_raw_stream(&raw, 0, &mut dst, cap - 1),
            Err(DeflateError::OutputLimitExceeded { needed: Some(_) })
        ));
    }

    // `max_window_bytes` rejects a back-reference inside the fast loop.
    let mut bp = BitPacker::new();
    bp.push(1, 1);
    bp.push(1, 2);
    for i in 0u8..32 {
        bp.push_fixed_lit(b'a' + (i % 26));
    }
    bp.push_fixed_match(4, 20);
    bp.push_fixed_eob();
    let win_stream = padded(&bp.finish(), 16);
    let mut dst = Vec::with_capacity(1024);
    let tight_win = InflateLimits {
        max_window_bytes: 16,
        ..InflateLimits::new(1024)
    };
    assert_eq!(
        inflate_raw_stream_with_limits(&win_stream, 0, &mut dst, tight_win, &mut scratch),
        Err(DeflateError::InvalidDistance)
    );

    // Every truncated prefix fails cleanly.
    for cut in 0..packed.len() {
        let mut dst = Vec::with_capacity(4096);
        assert!(
            inflate_raw_stream(&packed[..cut], 0, &mut dst, 4096).is_err(),
            "truncated stream of length {cut}/{} unexpectedly succeeded",
            packed.len()
        );
    }

    // Repeated buffer growth re-enters the fast path across 100 KiB.
    let mut large = Vec::with_capacity(100_000);
    for i in 0..100_000usize {
        large.push(b"The quick brown fox jumps over the lazy dog.
"[i % 45]);
    }
    let large_packed = compress_raw(&large, 6);
    assert_eq!(decompress_raw(&large_packed).unwrap(), large);
}

#[test]
fn decompress_zlib_with_retired_pipelines_safely_and_verifies_checksum() {
    // 260 KiB payload with a repeating 32 KiB motif (forcing max-distance LZ77 matches across
    // multiple 64 KiB pipeline flushes) plus a non-aligned tail.
    let motif = prng_bytes(32_768, 0x1308_2026);
    let mut payload = Vec::with_capacity(260 * 1024 + 37);
    for i in 0..8 {
        payload.extend_from_slice(&motif);
        payload[i * 32_768 + i * 17] ^= 0x55;
    }
    payload.extend_from_slice(&motif[..4_096 + 37]);

    let mut scratch = InflateScratch::new();
    for level in [0u8, 6u8] {
        let mut z = compress_zlib(&payload, level);
        let prefix = b"keep-prefix!";
        let mut out = Vec::with_capacity(prefix.len() + payload.len());
        out.extend_from_slice(prefix);
        let mut seen = 0usize;
        let mut calls = 0usize;
        let mut on_retired = |retired: &mut [u8]| {
            assert!(retired.len() >= seen);
            // Mutate retired bytes in place to verify neither Adler-32 nor later LZ77 reads them.
            for b in &mut retired[seen..] {
                *b ^= 0xa5;
            }
            seen = retired.len();
            calls += 1;
        };
        let consumed = decompress_zlib_with_retired(
            &z,
            &mut out,
            prefix.len() + payload.len(),
            &mut scratch,
            &mut on_retired,
        )
        .unwrap();
        assert_eq!(consumed, z.len());
        assert!(calls >= 2, "level={level} expected multiple pipeline flushes, got {calls}");
        assert_eq!(&out[..prefix.len()], prefix);
        for b in &mut out[prefix.len() + seen..] {
            *b ^= 0xa5;
        }
        let expected: Vec<u8> = payload.iter().map(|&b| b ^ 0xa5).collect();
        assert_eq!(&out[prefix.len()..], expected.as_slice(), "level={level}");

        // Stored stream with minimum CINFO = 0 (256-byte window < 4 KiB Adler-32 block alignment)
        // must still only retire bytes that were already fed into Adler-32.
        if level == 0 {
            let mut z_small_win = z.clone();
            z_small_win[0] = 0x08; // CM = 8, CINFO = 0 (256 B window)
            let rem = (u16::from(z_small_win[0]) << 8) % 31;
            z_small_win[1] = if rem == 0 { 0 } else { (31 - rem) as u8 };
            let mut out_sw = Vec::with_capacity(payload.len());
            let mut seen_sw = 0usize;
            let mut cb = |retired: &mut [u8]| {
                for b in &mut retired[seen_sw..] {
                    *b ^= 0xa5;
                }
                seen_sw = retired.len();
            };
            decompress_zlib_with_retired(&z_small_win, &mut out_sw, payload.len(), &mut scratch, &mut cb)
                .unwrap();
            assert!(seen_sw > 0);
            for b in &mut out_sw[seen_sw..] {
                *b ^= 0xa5;
            }
            assert_eq!(out_sw, expected);
        }

        *z.last_mut().unwrap() ^= 0x01;
        let mut bad_out = Vec::with_capacity(payload.len());
        assert_eq!(
            decompress_zlib_with_retired(&z, &mut bad_out, payload.len(), &mut scratch, &mut |_| {}),
            Err(DeflateError::ChecksumMismatch)
        );
    }
}

#[test]
fn inflate_fast_multilit_and_wildcard_match_distances() {
    // Skewed literal lengths (1, 2, 3, 4, 5, 11, 12 bits) exercise 1-, 2-, and 3-literal packed
    // `fast_lit` entries interleaved with inline subtable literals and EOB.
    let mut ll = [0u8; MAX_LITLEN_SYMS];
    for i in 0..11 {
        ll[usize::from(b'a') + i] = (i + 1) as u8;
    }
    ll[usize::from(b'z')] = 12;
    ll[usize::from(END_OF_BLOCK)] = 12;
    let mut lt = HuffmanTable::default();
    lt.build(&ll, MAX_BITS, LITLEN_ROOT_BITS, TableKind::LitLen).unwrap();
    let mut lc = [0u16; MAX_LITLEN_SYMS];
    build_enc_codes(&ll, MAX_BITS, &mut lc);

    let mut expected = Vec::new();
    for i in 0..600usize {
        let ch = match i % 13 {
            0..=4 => b'a',
            5..=7 => b'b',
            8..=9 => b'c',
            10 => b'e',
            11 => b'k', // 11-bit subtable literal
            _ => b'z',  // 12-bit subtable literal
        };
        expected.push(ch);
    }
    let mut bp = BitPacker::new();
    for &ch in &expected {
        bp.push(u32::from(lc[usize::from(ch)]), u32::from(ll[usize::from(ch)]));
    }
    bp.push(u32::from(lc[usize::from(END_OF_BLOCK)]), 12);
    let raw = bp.finish();
    let stream = padded(&raw, 24);
    let no_dist = HuffmanView { entries: &[], table_bits: 0 };
    let mut bits = BitReader::new(&stream, 0);
    let mut out = Vec::with_capacity(4096);
    assert!(
        inflate_huffman_fast(
            &mut bits,
            lt.as_view(),
            no_dist,
            &mut out,
            0,
            32_768,
            stream.len() - FAST_IN_MARGIN,
            4096 - FAST_OUT_MARGIN,
        )
        .unwrap()
    );
    assert!(bits.len < 64 && (bits.buf >> bits.len) == 0);
    bits.align_byte();
    assert_eq!(out, expected);
    assert_eq!(bits.pos, raw.len());

    // Exercise every `copy_match_fast` distance branch (1, 2..=3, 4, 5..=7, 8..=15, 16, 17, 64, 80)
    // across short, medium, and max (258) match lengths, both overlapping and non-overlapping.
    let mut mbp = BitPacker::new();
    mbp.push(1, 1);
    mbp.push(1, 2);
    let mut mexp = Vec::new();
    // Emit > 256 literals first so `inflate_huffman_inner` promotes into the slice fast path.
    for i in 0..300usize {
        let b = (i as u8).wrapping_mul(37).wrapping_add(11);
        mbp.push_fixed_lit(b);
        mexp.push(b);
    }
    for &dist in &[1usize, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 32, 64, 80] {
        for &len in &[3usize, 4, 8, 15, 16, 17, 33, 64, 65, 258] {
            mbp.push_fixed_match(len, dist);
            let start = mexp.len() - dist;
            for i in 0..len {
                let b = mexp[start + i];
                mexp.push(b);
            }
        }
    }
    mbp.push_fixed_eob();
    let mraw = mbp.finish();
    let mut mout = Vec::with_capacity(mexp.len() + 1024);
    assert_eq!(inflate_raw_stream(&mraw, 0, &mut mout, mexp.len() + 1024), Ok(mraw.len()));
    assert_eq!(mout, mexp);

    // Invalid distance inside the fast loop must truncate away the pre-sized zero tail and keep
    // only the exact bytes emitted before the failing token.
    let mut ebp = BitPacker::new();
    ebp.push(1, 1);
    ebp.push(1, 2);
    for &b in b"hello" {
        ebp.push_fixed_lit(b);
    }
    ebp.push_fixed_match(4, 100);
    ebp.push_fixed_eob();
    let eraw = padded(&ebp.finish(), 24);
    let mut ebits = BitReader::new(&eraw, 0);
    assert_eq!(ebits.read_bits(3).unwrap(), 0b011);
    let mut eout = Vec::with_capacity(4096);
    assert_eq!(
        inflate_huffman_fast(
            &mut ebits,
            FIXED_LITLEN_VIEW,
            FIXED_DIST_VIEW,
            &mut eout,
            0,
            32_768,
            eraw.len() - FAST_IN_MARGIN,
            4096 - FAST_OUT_MARGIN,
        ),
        Err(DeflateError::InvalidDistance)
    );
    assert_eq!(eout, b"hello");
}

#[test]
fn inflate_promoted_preserves_exact_preallocated_capacity() {
    // Dense literal-heavy payload (> 256 short tokens, spans multiple 4 -> 16 KiB fast chunks,
    // and keeps > FAST_IN_MARGIN compressed bytes remaining inside the final FAST_OUT_MARGIN
    // output bytes) so `inflate_huffman_promoted` runs right up to `out.capacity()`.
    for len in [1024usize, 4096, 20_000, 32_768] {
        let mut payload = prng_bytes(len, 0x1313_1000 ^ len as u64);
        // Bias into a small alphabet so DEFLATE emits a dense dynamic Huffman block rather than
        // a stored block, while remaining literal-heavy.
        for b in &mut payload {
            *b &= 0x3f;
        }
        let raw = compress_raw(&payload, 6);
        let with_tail = padded(&raw, 64);

        // Caller pre-allocates exact uncompressed length with a much larger `max_output_bytes`
        // (matching callers like `rune-text-fonts` unpacking bundled fonts).
        for src in [raw.as_slice(), with_tail.as_slice()] {
            let mut out = Vec::with_capacity(len);
            let initial_cap = out.capacity();
            let initial_ptr = out.as_ptr();
            let consumed = inflate_raw_stream(src, 0, &mut out, len * 4).unwrap();
            assert_eq!(consumed, raw.len(), "len={len}");
            assert_eq!(out.len(), len, "len={len}");
            assert_eq!(out.capacity(), initial_cap, "must not speculatively grow (len={len})");
            assert_eq!(out.as_ptr(), initial_ptr, "must not reallocate (len={len})");
            assert_eq!(out, payload, "len={len}");
        }

        // Under-allocated buffer still grows on demand and stays within `max_output_bytes`.
        let mut grown = Vec::with_capacity(512);
        let consumed = inflate_raw_stream(&raw, 0, &mut grown, len).unwrap();
        assert_eq!(consumed, raw.len(), "grown len={len}");
        assert_eq!(grown, payload, "grown len={len}");
        assert_eq!(grown.capacity(), len, "grown cap must stay clamped to max_output_bytes");
    }
}
