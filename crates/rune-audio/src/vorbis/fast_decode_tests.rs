//! Bit-exact parity and budget-fallback tests for pre-expanded Vorbis VQ tables, the 10-bit
//! Huffman lookup table with register walk, and flat-shelf / `i64` Floor 1 line synthesis.

use alloc::vec;
use alloc::vec::Vec;

use super::super::bits::{BitReader, float32_unpack, ilog, lookup1_values};
use super::super::codebook::{Codebook, HuffmanTree};
use super::super::tables::FLOOR1_FROMDB_INVERSE_TABLE;
use super::super::{
    ByteBudget, MAX_CODEBOOK_ENTRIES, MAX_CODEBOOK_MULTIPLICANDS, VorbisDecoder, VorbisError,
};
use super::{Floor1, MAX_FLOOR1_VALUES, render_line, render_line_with};

struct XorShift64(u64);

impl XorShift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

#[derive(Default)]
struct LsbWriter {
    buf: Vec<u8>,
    cur: u8,
    used: u8,
}

impl LsbWriter {
    fn write(&mut self, val: u32, bits: u32) {
        for shift in 0..bits {
            if ((val >> shift) & 1) != 0 {
                self.cur |= 1u8 << self.used;
            }
            self.used += 1;
            if self.used == 8 {
                self.buf.push(self.cur);
                self.cur = 0;
                self.used = 0;
            }
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.used > 0 {
            self.buf.push(self.cur);
        }
        self.buf
    }
}

fn pack_vorbis_f32(neg: bool, mant: u32, exp: u32) -> u32 {
    (u32::from(neg) << 31) | ((exp & 0x03ff) << 21) | (mant & 0x001f_ffff)
}

fn write_vq_tail(
    bw: &mut LsbWriter,
    lookup_type: u32,
    min_raw: u32,
    delta_raw: u32,
    value_bits: u32,
    sequence_p: bool,
    mults: &[u16],
) {
    bw.write(lookup_type, 4);
    bw.write(min_raw, 32);
    bw.write(delta_raw, 32);
    bw.write(value_bits - 1, 4);
    bw.write(u32::from(sequence_p), 1);
    for &m in mults {
        bw.write(u32::from(m), value_bits);
    }
}

fn encode_uniform_vq_codebook(
    dims: u32,
    entries_exp: u32,
    lookup_type: u32,
    min_raw: u32,
    delta_raw: u32,
    value_bits: u32,
    sequence_p: bool,
    mults: &[u16],
) -> Vec<u8> {
    let entries = 1u32 << entries_exp;
    let mut bw = LsbWriter::default();
    bw.write(0x564342, 24);
    bw.write(dims, 16);
    bw.write(entries, 24);
    bw.write(1, 1); // ordered
    bw.write(entries_exp.max(1) - 1, 5);
    bw.write(entries, ilog(entries as i32));
    write_vq_tail(&mut bw, lookup_type, min_raw, delta_raw, value_bits, sequence_p, mults);
    bw.finish()
}

fn encode_sparse_four_vq_codebook(
    dims: u32,
    entries: u32,
    active: [usize; 4],
    lookup_type: u32,
    min_raw: u32,
    delta_raw: u32,
    value_bits: u32,
    sequence_p: bool,
    mults: &[u16],
) -> Vec<u8> {
    let mut bw = LsbWriter::default();
    bw.write(0x564342, 24);
    bw.write(dims, 16);
    bw.write(entries, 24);
    bw.write(0, 1); // unordered
    bw.write(1, 1); // sparse
    for idx in 0..(entries as usize) {
        if active.contains(&idx) {
            bw.write(1, 1);
            bw.write(1, 5); // length 2
        } else {
            bw.write(0, 1);
        }
    }
    write_vq_tail(&mut bw, lookup_type, min_raw, delta_raw, value_bits, sequence_p, mults);
    bw.finish()
}

fn parse_book(bytes: &[u8], budget: &mut ByteBudget) -> Result<Codebook, VorbisError> {
    let mut rem_e = MAX_CODEBOOK_ENTRIES;
    let mut rem_m = MAX_CODEBOOK_MULTIPLICANDS;
    let mut br = BitReader::new(bytes, 0);
    Codebook::parse(&mut br, &mut rem_e, &mut rem_m, budget)
}

fn scalar_vq_add_ref(
    lookup_type: u32,
    dims: usize,
    minimum: f32,
    delta: f32,
    sequence_p: bool,
    mults: &[u16],
    entry: usize,
    dst: &mut [f32],
    count: usize,
    stride: usize,
) {
    let n = count.min(dims);
    let mut last = 0.0f32;
    let mut idx = entry;
    let lv = mults.len();
    for k in 0..n {
        let raw = if lookup_type == 1 {
            let v = mults[idx % lv];
            idx /= lv;
            v
        } else {
            mults[entry * dims + k]
        };
        let val = f32::from(raw) * delta + minimum + last;
        if sequence_p {
            last = val;
        }
        if let Some(pos) = k.checked_mul(stride) {
            if let Some(slot) = dst.get_mut(pos) {
                *slot += val;
            }
        }
    }
}

fn to_bits_vec(slice: &[f32]) -> Vec<u32> {
    slice.iter().copied().map(f32::to_bits).collect()
}

#[test]
fn dense_vq_matches_scalar_reference_bit_for_bit() {
    let mut rng = XorShift64(0x9E37_79B9_7F4A_7C15);
    let params = [
        (pack_vorbis_f32(true, 13, 785), pack_vorbis_f32(false, 7, 784)),
        (pack_vorbis_f32(false, 0, 0), pack_vorbis_f32(true, 0, 0)),
        (pack_vorbis_f32(true, 123_457, 780), pack_vorbis_f32(true, 19_301, 777)),
    ];
    let mut payload = LsbWriter::default();
    for e in 0..16u32 {
        for shift in (0..4u32).rev() {
            payload.write((e >> shift) & 1, 1);
        }
    }
    let pkt = payload.finish();
    for lookup_type in [1u32, 2u32] {
        let lv = if lookup_type == 1 {
            lookup1_values(16, 4) as usize
        } else {
            64
        };
        for &(min_raw, delta_raw) in &params {
            for sequence_p in [false, true] {
                let mults: Vec<u16> = (0..lv).map(|_| (rng.next_u64() & 0x3FF) as u16).collect();
                let raw = encode_uniform_vq_codebook(
                    4, 4, lookup_type, min_raw, delta_raw, 10, sequence_p, &mults,
                );
                let book = parse_book(&raw, &mut ByteBudget::new(usize::MAX)).unwrap();
                assert_eq!(book.vq_kind(), 1);
                let (min_f, delta_f) = (float32_unpack(min_raw), float32_unpack(delta_raw));
                for stride in 0..=3usize {
                    for count in [0usize, 1, 2, 3, 4] {
                        for dst_len in [0usize, 2, 16] {
                            let mut br = BitReader::new(&pkt, 0);
                            for e in 0..16usize {
                                let seed = if e % 2 == 0 { 0.125f32 } else { -0.375f32 };
                                let mut got = vec![seed; dst_len];
                                let mut exp = vec![seed; dst_len];
                                assert_eq!(
                                    book.decode_vq_add(&mut br, &mut got, count, stride),
                                    Ok(true)
                                );
                                scalar_vq_add_ref(
                                    lookup_type, 4, min_f, delta_f, sequence_p, &mults, e,
                                    &mut exp, count, stride,
                                );
                                assert_eq!(to_bits_vec(&got), to_bits_vec(&exp));
                            }
                            assert_eq!(book.decode_vq_add(&mut br, &mut [], 1, 1), Ok(false));
                        }
                    }
                }
            }
        }
    }
}

fn make_minimal_mono_headers(min_raw: u32, delta_raw: u32, mults_16: &[u16]) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let mut ident = Vec::with_capacity(30);
    ident.push(1);
    ident.extend_from_slice(b"vorbis");
    ident.extend_from_slice(&0u32.to_le_bytes());
    ident.push(1);
    ident.extend_from_slice(&8_000u32.to_le_bytes());
    ident.extend_from_slice(&[0u8; 12]);
    ident.push(0x66); // bs0 = bs1 = 64
    ident.push(1);

    let comment = vec![3, b'v', b'o', b'r', b'b', b'i', b's', 0, 0, 0, 0, 0, 0, 0, 0, 1];

    let mut bw = LsbWriter::default();
    for &b in b"\x05vorbis" {
        bw.write(u32::from(b), 8);
    }
    bw.write(1, 8); // 2 codebooks
    // Codebook 0: 1-entry scalar classbook (len = 1).
    for &(v, bits) in &[(0x564342u32, 24u32), (1, 16), (1, 24), (0, 1), (0, 1), (0, 5), (0, 4)] {
        bw.write(v, bits);
    }
    // Codebook 1: 256-entry, 2-D Implicit VQ codebook (all len = 8, 512 floats -> 2,048 B Dense).
    for &(v, bits) in &[(0x564342u32, 24u32), (2, 16), (256, 24), (1, 1), (7, 5), (256, 9)] {
        bw.write(v, bits);
    }
    write_vq_tail(&mut bw, 1, min_raw, delta_raw, 8, true, mults_16);
    // 1 time, 1 Floor 1 (0 partitions, mult=1, x1=32), 1 Residue 0 (end=4, psize=4, 1 class),
    // 1 mapping (no coupling), 1 mode, framing bit.
    for &(v, bits) in &[
        (0u32, 6u32), (0, 16),
        (0, 6), (1, 16), (0, 5), (0, 2), (5, 4),
        (0, 6), (0, 16), (0, 24), (4, 24), (3, 24), (0, 6), (0, 8), (1, 3), (0, 1), (1, 8),
        (0, 6), (0, 16), (0, 1), (0, 1), (0, 2), (0, 8), (0, 8), (0, 8),
        (0, 6), (0, 1), (0, 16), (0, 16), (0, 8), (1, 1),
    ] {
        bw.write(v, bits);
    }
    (ident, comment, bw.finish())
}

#[test]
fn vq_cap_and_deterministic_budget_monotonicity() {
    let mut rng = XorShift64(0xD1B5_4A32_D192_ED03);
    let min_raw = pack_vorbis_f32(true, 17, 783);
    let delta_raw = pack_vorbis_f32(false, 29, 781);
    let (min_f, delta_f) = (float32_unpack(min_raw), float32_unpack(delta_raw));

    // Exact cap: 4096 * 4 = 16_384 floats -> Dense (1); 1-D streaming path (256 * 1) -> Dense (1).
    let mults_cap: Vec<u16> = (0..8u16).map(|i| i * 37 + 5).collect();
    let raw_cap = encode_uniform_vq_codebook(4, 12, 1, min_raw, delta_raw, 12, true, &mults_cap);
    assert_eq!(parse_book(&raw_cap, &mut ByteBudget::new(usize::MAX)).unwrap().vq_kind(), 1);

    // One float over cap: 3277 * 5 = 16_385 floats -> Implicit (2) / Explicit (3).
    // Canonical 2-bit codewords 00, 01, 10, 11 packed LSB-first -> 0b11_01_10_00.
    let active = [0usize, 13, 1024, 3276];
    let mults_over = [11u16, 42, 7, 199, 3];
    let exp_mults: Vec<u16> = (0..16_385).map(|i| (i & 1) as u16).collect();
    let pkt = [0b11_01_10_00u8];
    for (lt, vb, mults, kind) in [
        (1u32, 8u32, mults_over.as_slice(), 2u8),
        (2u32, 1u32, exp_mults.as_slice(), 3u8),
    ] {
        for sequence_p in [false, true] {
            let raw_over = encode_sparse_four_vq_codebook(
                5, 3277, active, lt, min_raw, delta_raw, vb, sequence_p, mults,
            );
            let over = parse_book(&raw_over, &mut ByteBudget::new(usize::MAX)).unwrap();
            assert_eq!(over.vq_kind(), kind);
            for stride in [1usize, 2] {
                let mut br = BitReader::new(&pkt, 0);
                for &entry in &active {
                    let mut got = [0.25f32; 12];
                    let mut exp = [0.25f32; 12];
                    assert_eq!(over.decode_vq_add(&mut br, &mut got, 5, stride), Ok(true));
                    scalar_vq_add_ref(
                        lt, 5, min_f, delta_f, sequence_p, mults, entry, &mut exp, 5, stride,
                    );
                    assert_eq!(to_bits_vec(&got), to_bits_vec(&exp));
                }
            }
        }
    }

    // Exact deterministic ByteBudget step with zero transient Vec<u16> peak
    // (256 uniform len-8 entries => nodes = 2040, lut = 4096, base = 6136).
    let mults_16: Vec<u16> = (0..16).map(|_| (rng.next_u64() & 0xFF) as u16).collect();
    let raw_imp = encode_uniform_vq_codebook(2, 8, 1, min_raw, delta_raw, 8, true, &mults_16);
    let mut b_fail = ByteBudget::new(6136 + 2047);
    assert_eq!(parse_book(&raw_imp, &mut b_fail).unwrap_err(), VorbisError::LimitExceeded);
    assert_eq!((b_fail.exceeded, b_fail.needed), (true, Some(6136 + 2048)));
    let mut b_ok = ByteBudget::new(6136 + 2048);
    let ok_book = parse_book(&raw_imp, &mut b_ok).unwrap();
    assert_eq!((ok_book.vq_kind(), b_ok.used, b_ok.exceeded), (1, 6136 + 2048, false));

    // 1-D Implicit and Explicit stream directly into Vec<f32> (256 * 4 = 1024 B, no u16 spike).
    let mults_256: Vec<u16> = (0..256).map(|_| (rng.next_u64() & 0xFF) as u16).collect();
    let probe = [0xA5u8, 0x3C, 0x00, 0xFF];
    for lt in [1u32, 2u32] {
        for sequence_p in [false, true] {
            let raw_1d =
                encode_uniform_vq_codebook(1, 8, lt, min_raw, delta_raw, 8, sequence_p, &mults_256);
            let mut bf = ByteBudget::new(6136 + 1023);
            assert_eq!(parse_book(&raw_1d, &mut bf).unwrap_err(), VorbisError::LimitExceeded);
            assert_eq!((bf.exceeded, bf.needed), (true, Some(6136 + 1024)));
            let mut bo = ByteBudget::new(6136 + 1024);
            let book = parse_book(&raw_1d, &mut bo).unwrap();
            assert_eq!((book.vq_kind(), bo.used, bo.exceeded), (1, 6136 + 1024, false));
            let mut br = BitReader::new(&probe, 0);
            for &byte in &probe {
                let entry = usize::from(byte.reverse_bits());
                let mut got = [0.5f32; 1];
                let mut exp = [0.5f32; 1];
                assert_eq!(book.decode_vq_add(&mut br, &mut got, 1, 1), Ok(true));
                scalar_vq_add_ref(lt, 1, min_f, delta_f, sequence_p, &mults_256, entry, &mut exp, 1, 1);
                assert_eq!(got[0].to_bits(), exp[0].to_bits());
            }
        }
    }

    // Explicit > 16_384 streams directly into Vec<f32> (3*8 + 4096 = 4120 base + 16_385*4 = 69_660).
    let raw_exp_over = encode_sparse_four_vq_codebook(
        5, 3277, active, 2, min_raw, delta_raw, 1, false, &exp_mults,
    );
    let mut bef = ByteBudget::new(69_659);
    assert_eq!(parse_book(&raw_exp_over, &mut bef).unwrap_err(), VorbisError::LimitExceeded);
    assert_eq!((bef.exceeded, bef.needed), (true, Some(69_660)));
    let mut beo = ByteBudget::new(69_660);
    let exp_book = parse_book(&raw_exp_over, &mut beo).unwrap();
    assert_eq!((exp_book.vq_kind(), beo.used, beo.exceeded), (3, 69_660, false));

    // Full decoder monotonicity: sweeps the old non-monotonic window [sb - 2048, sb + 16] around
    // the 2,048 B Dense table + mandatory Floor 1/Residue/Mapping/Mode charges.
    let (ident, comment, setup) = make_minimal_mono_headers(min_raw, delta_raw, &mults_16);
    let sb = VorbisDecoder::from_headers(&ident, &comment, &setup)
        .unwrap()
        .scratch_bytes();
    for limit in (sb.saturating_sub(2100))..(sb + 16) {
        let res = VorbisDecoder::from_headers_with_limit(&ident, &comment, &setup, limit);
        if limit < sb {
            assert!(res.is_err(), "expected failure below sb={sb} at limit={limit}");
        } else {
            assert_eq!(res.unwrap().scratch_bytes(), sb);
        }
    }
}

fn walk_trie_ref(nodes: &[[i32; 2]], reader: &mut BitReader<'_>) -> Option<u32> {
    let mut cursor = 0usize;
    loop {
        let bit = reader.read_bit_or_eof()?;
        let next = nodes[cursor][usize::from(bit)];
        if next < 0 {
            return Some(!next as u32);
        }
        cursor = next as usize;
    }
}

#[test]
fn huffman_10bit_lut_and_tail_walk_match_trie_up_to_32_bits() {
    let mut rng = XorShift64(0x2545_F491_4F6C_DD1D);
    let mut deep_lengths = [0u8; 33];
    for i in 0..32 {
        deep_lengths[i] = (i + 1) as u8;
    }
    deep_lengths[32] = 32;
    let deep = HuffmanTree::from_lengths(&deep_lengths).unwrap();
    let uniform10 = HuffmanTree::from_lengths(&[10u8; 1024]).unwrap();
    let single = HuffmanTree::from_lengths(&[0u8, 0, 1, 0]).unwrap();
    let mixed =
        HuffmanTree::from_lengths(&[1u8, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 12, 2]).unwrap();

    // Direct peek_u10 verification across byte offsets and sub-10-bit tail preservation.
    let buf: Vec<u8> = (0..40).map(|_| (rng.next_u64() & 0xFF) as u8).collect();
    let mut br = BitReader::new(&buf, 1);
    let mut bit_pos = 8usize;
    while buf.len() * 8 - bit_pos >= 10 {
        let mut exp = 0u16;
        for s in 0..10usize {
            let p = bit_pos + s;
            exp |= u16::from((buf[p >> 3] >> (p & 7)) & 1) << s;
        }
        assert_eq!(br.peek_u10(), Some(exp));
        br.consume_buffered(3);
        bit_pos += 3;
    }
    assert_eq!(br.peek_u10(), None);
    let rem = (buf.len() * 8 - bit_pos) as u32;
    let mut tail_exp = 0u32;
    for s in 0..(rem as usize) {
        let p = bit_pos + s;
        tail_exp |= u32::from((buf[p >> 3] >> (p & 7)) & 1) << s;
    }
    assert_eq!(br.read_bits(rem), Ok(tail_exp));

    // Compare fast decode_or_eof vs bit-by-bit walk across lengths 0..=48 (incl. 32-bit runs).
    let mut data = [0u8; 48];
    for tree in [&deep, &uniform10, &single, &mixed] {
        for len in 0..=48usize {
            for b in &mut data[..len] {
                *b = if len % 3 == 0 {
                    0xFF
                } else {
                    (rng.next_u64() & 0xFF) as u8
                };
            }
            let mut r_fast = BitReader::new(&data[..len], 0);
            let mut r_ref = BitReader::new(&data[..len], 0);
            loop {
                let got = tree.decode_or_eof(&mut r_fast).unwrap();
                let exp = walk_trie_ref(tree.nodes(), &mut r_ref);
                assert_eq!(got, exp);
                if got.is_none() {
                    break;
                }
            }
            assert_eq!(r_fast.read_bit_or_eof(), None);
        }
    }
}

fn render_line_i128_ref(
    x0: usize,
    y0: i64,
    x1: usize,
    y1: i64,
    out: &mut [f32],
    mut apply: impl FnMut(&mut f32, f32),
) {
    if x1 <= x0 {
        return;
    }
    let dy = i128::from(y1) - i128::from(y0);
    let adx = (x1 - x0) as i128;
    let base = dy / adx;
    let sy = if dy < 0 { base - 1 } else { base + 1 };
    let ady = dy.abs() - base.abs() * adx;
    let mut y = i128::from(y0);
    let mut err = 0i128;
    let limit = x1.min(out.len());
    if x0 < limit {
        apply(&mut out[x0], FLOOR1_FROMDB_INVERSE_TABLE[y.clamp(0, 255) as usize]);
    }
    for slot in &mut out[x0.saturating_add(1).min(limit)..limit] {
        err += ady;
        if err >= adx {
            err -= adx;
            y += sy;
        } else {
            y += base;
        }
        apply(slot, FLOOR1_FROMDB_INVERSE_TABLE[y.clamp(0, 255) as usize]);
    }
}

#[test]
fn floor1_render_line_and_synthesize_match_i128_reference() {
    let i32_max_u = i32::MAX as usize;
    let cases = [
        (0usize, 128i64, 16usize, 128i64),
        (2, -50, 12, -50),
        (0, 400, 8, 400),
        (0, i64::MIN, 5, i64::MIN),
        (0, i64::MAX, 5, i64::MAX),
        (16, 100, 16, 100),
        (10, 100, 4, 200),
        (20, 100, 25, 200),
        (usize::MAX, 10, usize::MAX, 20),
        (0, i64::from(i32::MIN), 1, i64::from(i32::MAX)),
        (0, i64::from(i32::MAX), 2, i64::from(i32::MIN)),
        (2, i64::from(i32::MIN), i32_max_u + 2, i64::from(i32::MAX)),
        (2, i64::from(i32::MIN), i32_max_u + 3, i64::from(i32::MAX)),
        (0, i64::from(i32::MAX) + 1, 7, 10),
        (0, 10, 7, i64::from(i32::MIN) - 1),
        (0, i64::MIN, 9, i64::MAX),
        (0, i64::MAX, usize::MAX, i64::MIN),
    ];
    for &(x0, y0, x1, y1) in &cases {
        for len in [0usize, 1, 8, 16] {
            let mut got = vec![-0.75f32; len];
            let mut exp = vec![-0.75f32; len];
            render_line_with(x0, y0, x1, y1, &mut got, |d, g| *d *= g);
            render_line_i128_ref(x0, y0, x1, y1, &mut exp, |d, g| *d *= g);
            assert_eq!(to_bits_vec(&got), to_bits_vec(&exp));
        }
    }

    let mut rng = XorShift64(0xA076_1D64_78BD_642F);
    for _ in 0..400 {
        let len = (rng.next_u64() % 64) as usize;
        let x0 = (rng.next_u64() % 80) as usize;
        let x1 = (rng.next_u64() % 80) as usize;
        let y0 = (rng.next_u64() as i64) >> 54;
        let y1 = if rng.next_u64() % 4 == 0 {
            y0
        } else {
            (rng.next_u64() as i64) >> 54
        };
        let mut got = vec![1.5f32; len];
        let mut exp = vec![1.5f32; len];
        render_line(x0, y0 as i32, x1, y1 as i32, &mut got);
        render_line_i128_ref(x0, y0, x1, y1, &mut exp, |d, g| *d = g);
        assert_eq!(to_bits_vec(&got), to_bits_vec(&exp));
    }

    // Exercise Floor1::synthesize_and_mul across flat segments, slopes, and trailing shelf.
    for mult_bits in 0..4u32 {
        let mut bw = LsbWriter::default();
        bw.write(1, 5); // 1 partition
        bw.write(0, 4); // class 0
        bw.write(1, 3); // dims = 2
        bw.write(0, 2); // subclasses = 0
        bw.write(0, 8); // no subclass book
        bw.write(mult_bits, 2);
        bw.write(5, 4); // rangebits = 5 => x1 = 32
        bw.write(8, 5); // x2 = 8
        bw.write(20, 5); // x3 = 20
        let fl_bytes = bw.finish();
        let floor = Floor1::parse(&mut BitReader::new(&fl_bytes, 0), 1).unwrap();
        let mut y = [0u32; MAX_FLOOR1_VALUES];
        y[0] = 20;
        y[1] = 20;
        y[2] = 0; // unstepped flat shelf; promoted when y[3] marks its low neighbor
        y[3] = 3; // delta = -2 below predicted 20
        let mut spec = [2.0f32; 48];
        floor.synthesize_and_mul(&y, &mut spec);
        let mult = i64::from(mult_bits + 1);
        let mut exp = [2.0f32; 48];
        render_line_i128_ref(0, 20 * mult, 8, 20 * mult, &mut exp, |d, g| *d *= g);
        render_line_i128_ref(8, 20 * mult, 20, 18 * mult, &mut exp, |d, g| *d *= g);
        render_line_i128_ref(20, 18 * mult, 32, 20 * mult, &mut exp, |d, g| *d *= g);
        render_line_i128_ref(32, 20 * mult, 48, 20 * mult, &mut exp, |d, g| *d *= g);
        assert_eq!(to_bits_vec(&spec), to_bits_vec(&exp));
    }
}
