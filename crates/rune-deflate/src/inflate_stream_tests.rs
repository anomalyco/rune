//! Unit tests for the guarded 64-bit fast Huffman and bulk window-copy path in `ZlibInflater`.

use alloc::vec;
use alloc::vec::Vec;
use core::iter::repeat_n;

use crate::adler32::adler32;
use crate::error::DeflateError;
use crate::huffman::{FIXED_ENC_DIST, FIXED_ENC_LITLEN, build_enc_codes};
use crate::tables::{
    CODE_LEN_ORDER, DIST_BASE, DIST_EXTRA, END_OF_BLOCK, FIXED_LITLEN_LENGTHS, MAX_BITS,
    MAX_CL_BITS, MAX_CL_SYMS, MAX_DIST_SYMS, MAX_LITLEN_SYMS, dist_to_code, length_to_code,
};
use crate::zlib::{compress_zlib, decompress_zlib};

use super::{FAST_IN_MARGIN, FAST_OUT_MARGIN, State, ZlibInflater};

struct BitPacker {
    out: Vec<u8>,
    buf: u64,
    len: u32,
}

impl BitPacker {
    fn new() -> Self {
        Self { out: Vec::new(), buf: 0, len: 0 }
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
        self.push(u32::from(FIXED_ENC_LITLEN[sym]), u32::from(FIXED_LITLEN_LENGTHS[sym]));
    }

    fn push_fixed_match(&mut self, len: usize, dist: usize) {
        let (lsym, lextra, lval) = length_to_code(len);
        self.push(u32::from(FIXED_ENC_LITLEN[lsym]), u32::from(FIXED_LITLEN_LENGTHS[lsym]));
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

    fn finish(mut self) -> Vec<u8> {
        if self.len > 0 {
            self.out.push((self.buf & 0xff) as u8);
            self.buf = 0;
            self.len = 0;
        }
        self.out
    }
}

fn push_ref_match(out: &mut Vec<u8>, dist: usize, len: usize) {
    for _ in 0..len {
        let byte = out[out.len() - dist];
        out.push(byte);
    }
}

fn wrap_zlib(raw: &[u8], plain: &[u8], cinfo: u8) -> Vec<u8> {
    let cmf = (cinfo << 4) | 8;
    let flg = ((31 - ((u16::from(cmf) << 8) % 31)) % 31) as u8;
    let mut out = Vec::with_capacity(raw.len() + 6);
    out.push(cmf);
    out.push(flg);
    out.extend_from_slice(raw);
    out.extend_from_slice(&adler32(plain).to_be_bytes());
    out
}

fn padded(raw: &[u8], tail_len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + tail_len);
    out.extend_from_slice(raw);
    out.extend(repeat_n(0xa5u8, tail_len));
    out
}

fn run_chunked(
    data: &[u8],
    in_chunk: usize,
    out_chunk: usize,
    limit: u64,
    raw: bool,
) -> Result<(Vec<u8>, usize), DeflateError> {
    let mut inf = ZlibInflater::new_with_limit(limit);
    if raw {
        inf.state = State::BlockHeader;
        inf.raw_mode = true;
    }
    let mut out = Vec::new();
    let mut buf = vec![0u8; out_chunk];
    let mut pos = 0usize;
    while !inf.is_done() {
        let slice = if pos < data.len() {
            &data[pos..(pos + in_chunk).min(data.len())]
        } else {
            &[]
        };
        let p = inf.decompress(slice, &mut buf)?;
        pos += p.consumed;
        out.extend_from_slice(&buf[..p.written]);
        if !p.done && p.consumed == 0 && p.written == 0 {
            panic!("inflater stalled at {pos}/{} (out={})", data.len(), out.len());
        }
    }
    assert_eq!(inf.total_out(), out.len() as u64);
    Ok((out, (data.len() - pos) + inf.buffered_input()))
}

fn single_symbol_eob_header(include_sym_257: bool) -> BitPacker {
    let mut p = BitPacker::new();
    p.push(1, 1);
    p.push(2, 2);
    p.push(u32::from(include_sym_257), 5);
    p.push(0, 5);
    p.push((MAX_CL_SYMS - 4) as u32, 4);
    for sym in CODE_LEN_ORDER {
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
    p.push_msb(0b11, 2); // 256 (EOB) -> len 1
    if include_sym_257 {
        p.push_msb(0b11, 2); // 257 (len 3) -> len 1
    }
    p.push_msb(0b10, 2); // dist[0] -> len 0 (empty distance table)
    p
}

#[test]
fn window_wrap_straddle_and_overlapping_matches() {
    let mut bp = BitPacker::new();
    let mut expected = Vec::new();
    bp.push(1, 1);
    bp.push(1, 2);
    for i in 0..300u32 {
        let b = (i.wrapping_mul(37).wrapping_add(11) & 0xff) as u8;
        bp.push_fixed_lit(b);
        expected.push(b);
    }
    // Cross the 32 KiB sliding-window boundary (`300 + 125 * 258 = 32_550`).
    for _ in 0..125 {
        bp.push_fixed_match(258, 257);
        push_ref_match(&mut expected, 257, 258);
    }
    for dist in [1usize, 2, 3, 4, 5, 7, 255, 256, 257, 258, 32_768] {
        for len in [258usize, 3, 17] {
            bp.push_fixed_match(len, dist);
            push_ref_match(&mut expected, dist, len);
        }
    }
    bp.push_fixed_eob();
    let z = wrap_zlib(&bp.finish(), &expected, 7);
    assert_eq!(decompress_zlib(&z).unwrap(), expected);

    for in_chunk in [FAST_IN_MARGIN, 17, 1024, 65_536] {
        for out_chunk in [FAST_OUT_MARGIN, 259, 260, 300, 4096, 32_767, 32_768, 32_769, 65_536] {
            let (got, tail) = run_chunked(&z, in_chunk, out_chunk, u64::MAX, false).unwrap();
            assert_eq!(got, expected, "in={in_chunk} out={out_chunk}");
            assert_eq!(tail, 0);
        }
    }

    // Small zlib window (`cinfo = 0`, 256-byte ring): match straddles and wraps the full window.
    let mut bp8 = BitPacker::new();
    let mut exp8 = Vec::new();
    bp8.push(1, 1);
    bp8.push(1, 2);
    for b in 0..=255u8 {
        bp8.push_fixed_lit(b);
        exp8.push(b);
    }
    for dist in [256usize, 1, 2, 3, 4, 5, 255] {
        bp8.push_fixed_match(258, dist);
        push_ref_match(&mut exp8, dist, 258);
    }
    bp8.push_fixed_eob();
    let z8 = wrap_zlib(&bp8.finish(), &exp8, 0);
    for out_chunk in [256usize, 257, 258, 259, 1024] {
        let (got, tail) = run_chunked(&z8, 65_536, out_chunk, u64::MAX, false).unwrap();
        assert_eq!(got, exp8, "wbits=8 out={out_chunk}");
        assert_eq!(tail, 0);
    }
}

#[test]
fn input_16_and_output_258_boundary_chunks() {
    let mut payload = Vec::with_capacity(42_000);
    for i in 0..42_000u32 {
        let b = match i % 200 {
            0..=39 => (i / 200) as u8,
            40..=99 => b"ABCDE"[(i % 5) as usize],
            _ => (i.wrapping_mul(1103515245).wrapping_add(12345) >> 16) as u8,
        };
        payload.push(b);
    }
    let pairs = [
        (1, 1),
        (FAST_IN_MARGIN - 1, FAST_OUT_MARGIN - 1),
        (FAST_IN_MARGIN, FAST_OUT_MARGIN),
        (FAST_IN_MARGIN + 1, FAST_OUT_MARGIN + 1),
        (FAST_IN_MARGIN, 1024),
        (1024, FAST_OUT_MARGIN),
        (65_536, 65_536),
    ];
    for level in [0u8, 1, 6, 9] {
        let z = compress_zlib(&payload, level);
        for (in_chunk, out_chunk) in pairs {
            let (got, tail) = run_chunked(&z, in_chunk, out_chunk, payload.len() as u64, false)
                .unwrap();
            assert_eq!(got, payload, "level={level} in={in_chunk} out={out_chunk}");
            assert_eq!(tail, 0);
        }
    }

    // One literal followed by a 258-byte match in a 258-byte output buffer must exit cleanly after
    // emitting the literal, leave the match for the slow path, and account for all trailing bytes.
    let mut bp = BitPacker::new();
    bp.push(1, 1);
    bp.push(1, 2);
    bp.push_fixed_lit(b'A');
    bp.push_fixed_match(258, 1);
    bp.push_fixed_lit(b'B');
    bp.push_fixed_eob();
    let mut expected = vec![b'A'; 259];
    expected.push(b'B');
    let z = wrap_zlib(&bp.finish(), &expected, 7);
    let with_tail = padded(&z, 32);
    let (got, tail) = run_chunked(&with_tail, 65_536, FAST_OUT_MARGIN, u64::MAX, false).unwrap();
    assert_eq!(got, expected);
    assert_eq!(tail, 32);
}

#[test]
fn max_output_bytes_exact_limit_and_overflow() {
    let mut bp = BitPacker::new();
    bp.push(1, 1);
    bp.push(1, 2);
    for b in 0..=255u8 {
        bp.push_fixed_lit(b);
    }
    bp.push_fixed_match(258, 4);
    bp.push_fixed_eob();
    let mut expected: Vec<u8> = (0..=255u8).collect();
    push_ref_match(&mut expected, 4, 258);
    let exact = expected.len() as u64; // 514
    let z = wrap_zlib(&bp.finish(), &expected, 7);

    let (got, tail) = run_chunked(&z, 65_536, 4096, exact, false).unwrap();
    assert_eq!(got, expected);
    assert_eq!(tail, 0);

    for limit in [0u64, 255, 256, 257, 258, exact - 1] {
        let mut inf = ZlibInflater::new_with_limit(limit);
        let mut buf = vec![0u8; 4096];
        let err = inf.decompress(&z, &mut buf).unwrap_err();
        assert!(matches!(err, DeflateError::OutputLimitExceeded { .. }), "limit={limit} got {err:?}");
        assert_eq!(inf.decompress(&[], &mut buf), Err(err), "limit={limit} did not latch");
    }
}

#[test]
fn subtable_redirect_incomplete_tree_and_invalid_tokens() {
    // 11-bit distance codes force second-level subtable fallback (`DIST_ROOT_BITS = 8`) and
    // rollback of the partially consumed match token.
    let mut llens = [0u8; 258];
    llens[usize::from(b'A')] = 1;
    llens[usize::from(b'B')] = 2;
    llens[usize::from(END_OF_BLOCK)] = 3;
    llens[257] = 3;
    let mut lcodes = [0u16; MAX_LITLEN_SYMS];
    build_enc_codes(&llens, MAX_BITS, &mut lcodes[..258]);

    let mut dlens = [0u8; 12];
    for (i, slot) in dlens.iter_mut().take(11).enumerate() {
        *slot = (i + 1) as u8;
    }
    dlens[11] = 11;
    let mut dcodes = [0u16; MAX_DIST_SYMS];
    build_enc_codes(&dlens, MAX_BITS, &mut dcodes[..12]);

    let mut cl_lens = [0u8; MAX_CL_SYMS];
    cl_lens[..16].fill(4);
    let mut cl_codes = [0u16; MAX_CL_SYMS];
    build_enc_codes(&cl_lens, MAX_CL_BITS, &mut cl_codes);

    let mut bp = BitPacker::new();
    let mut expected = Vec::new();
    bp.push(1, 1);
    bp.push(2, 2);
    bp.push(1, 5); // HLIT = 258
    bp.push(11, 5); // HDIST = 12
    bp.push((MAX_CL_SYMS - 4) as u32, 4);
    for sym in CODE_LEN_ORDER {
        bp.push(u32::from(cl_lens[sym]), 3);
    }
    for &l in llens.iter().chain(dlens.iter()) {
        bp.push(u32::from(cl_codes[usize::from(l)]), 4);
    }
    for i in 0..400 {
        let ch = if i % 3 == 0 { b'B' } else { b'A' };
        bp.push(u32::from(lcodes[usize::from(ch)]), u32::from(llens[usize::from(ch)]));
        expected.push(ch);
    }
    bp.push(u32::from(lcodes[257]), 3);
    bp.push(u32::from(dcodes[11]), u32::from(dlens[11]));
    bp.push(5, u32::from(DIST_EXTRA[11]));
    push_ref_match(&mut expected, usize::from(DIST_BASE[11]) + 5, 3);
    bp.push(u32::from(lcodes[usize::from(b'A')]), 1);
    expected.push(b'A');
    bp.push(u32::from(lcodes[257]), 3);
    bp.push(u32::from(dcodes[10]), u32::from(dlens[10]));
    bp.push(3, u32::from(DIST_EXTRA[10]));
    push_ref_match(&mut expected, usize::from(DIST_BASE[10]) + 3, 3);
    bp.push(u32::from(lcodes[usize::from(END_OF_BLOCK)]), 3);

    let (got, tail) = run_chunked(&padded(&bp.finish(), 32), 65_536, 4096, u64::MAX, true).unwrap();
    assert_eq!(got, expected);
    assert_eq!(tail, 32);

    let mut ok = single_symbol_eob_header(false);
    ok.push(0, 1);
    let (empty, tail) = run_chunked(&padded(&ok.finish(), 32), 65_536, 4096, u64::MAX, true).unwrap();
    assert!(empty.is_empty());
    assert_eq!(tail, 32);

    let mut bad = single_symbol_eob_header(false);
    bad.push(1, 1);
    assert_eq!(
        run_chunked(&padded(&bad.finish(), 32), 65_536, 4096, u64::MAX, true),
        Err(DeflateError::InvalidHuffmanTree)
    );

    let mut empty_dist = single_symbol_eob_header(true);
    empty_dist.push(1, 1);
    empty_dist.push(0, 1);
    assert_eq!(
        run_chunked(&padded(&empty_dist.finish(), 32), 65_536, 4096, u64::MAX, true),
        Err(DeflateError::InvalidHuffmanTree)
    );

    let mut sym286 = BitPacker::new();
    sym286.push(1, 1);
    sym286.push(1, 2);
    sym286.push_msb(0xc6, 8);
    assert_eq!(
        run_chunked(&padded(&sym286.finish(), 32), 65_536, 4096, u64::MAX, true),
        Err(DeflateError::InvalidSymbol)
    );

    let mut dsym30 = BitPacker::new();
    dsym30.push(1, 1);
    dsym30.push(1, 2);
    dsym30.push_fixed_lit(b'A');
    dsym30.push_msb(1, 7);
    dsym30.push_msb(30, 5);
    assert_eq!(
        run_chunked(&padded(&dsym30.finish(), 32), 65_536, 4096, u64::MAX, true),
        Err(DeflateError::InvalidSymbol)
    );

    let mut dist_oob = BitPacker::new();
    dist_oob.push(1, 1);
    dist_oob.push(1, 2);
    dist_oob.push_fixed_lit(b'A');
    dist_oob.push_fixed_match(3, 5);
    assert_eq!(
        run_chunked(&padded(&dist_oob.finish(), 32), 65_536, 4096, u64::MAX, true),
        Err(DeflateError::InvalidDistance)
    );
}

#[test]
fn bit_len_64_entry_and_empty_block_tracking() {
    let mut bp = BitPacker::new();
    for _ in 0..400 {
        bp.push_fixed_lit(b'X');
    }
    bp.push_fixed_eob();
    let stream = padded(&bp.finish(), 32);
    let mut inf = ZlibInflater::new();
    inf.init_window(32_768).unwrap();
    inf.state = State::HuffmanSym { fixed: true };
    inf.bfinal = true;
    inf.raw_mode = true;
    inf.bit_buf = u64::from_le_bytes(stream[..8].try_into().unwrap());
    inf.bit_len = 64;
    let mut out = vec![0u8; 1024];
    let p = inf.decompress(&stream[8..], &mut out).unwrap();
    assert!(p.done);
    assert_eq!(&out[..p.written], &[b'X'; 400]);

    let mut too_many = BitPacker::new();
    for i in 0..65 {
        too_many.push(u32::from(i == 64), 1);
        too_many.push(1, 2);
        too_many.push_fixed_eob();
    }
    assert_eq!(
        run_chunked(&padded(&too_many.finish(), 32), 65_536, 4096, u64::MAX, true),
        Err(DeflateError::TooManyBlocks)
    );

    let mut reset = BitPacker::new();
    for _ in 0..64 {
        reset.push(0, 1);
        reset.push(1, 2);
        reset.push_fixed_eob();
    }
    reset.push(0, 1);
    reset.push(1, 2);
    reset.push_fixed_lit(b'A');
    reset.push_fixed_eob();
    for i in 0..64 {
        reset.push(u32::from(i == 63), 1);
        reset.push(1, 2);
        reset.push_fixed_eob();
    }
    let (got, _) = run_chunked(&padded(&reset.finish(), 32), 65_536, 4096, u64::MAX, true).unwrap();
    assert_eq!(got, b"A");
}

#[cfg(feature = "std")]
#[test]
fn raw_member_reset_isolates_fast_loop_history() {
    let mut m1 = BitPacker::new();
    m1.push(1, 1);
    m1.push(1, 2);
    for &b in b"ABCDEFGH" {
        m1.push_fixed_lit(b);
    }
    m1.push_fixed_match(258, 8);
    m1.push_fixed_eob();

    let mut m2 = BitPacker::new();
    m2.push(1, 1);
    m2.push(1, 2);
    m2.push_fixed_lit(b'Z');
    m2.push_fixed_match(5, 4);
    m2.push_fixed_eob();

    let mut inf = ZlibInflater::new_raw_with_limit(u64::MAX);
    let mut out = vec![0u8; 1024];
    let p = inf.decompress(&padded(&m1.finish(), 32), &mut out).unwrap();
    assert!(p.done);
    assert_eq!(p.written, 266);

    inf.reset_raw_member();
    assert_eq!(
        inf.decompress(&padded(&m2.finish(), 32), &mut out),
        Err(DeflateError::InvalidDistance)
    );
}
