//! Unit tests for flat two-level VP8L Huffman groups, batched literal refills, and overlapping
//! slice copies.

use alloc::vec;
use alloc::vec::Vec;

use super::{
    BitReader, HuffmanGroup, PixelSink, StreamHeader, decode_image_stream, decode_payload_rgba,
    decode_payload_rgba_into, hash_rgba, mask_and_sync, refill_if_needed,
};
use crate::error::{ByteBudget, DecodeLimits, WebpError};

const CL_ORDER: [usize; 19] = [17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];

#[derive(Default)]
struct BitWriter {
    bytes: Vec<u8>,
    buf: u64,
    bits: u32,
}

impl BitWriter {
    fn write(&mut self, val: u32, n: u32) {
        if n == 0 {
            return;
        }
        self.buf |= u64::from(val & ((1u32 << n) - 1)) << self.bits;
        self.bits += n;
        while self.bits >= 8 {
            self.bytes.push((self.buf & 0xff) as u8);
            self.buf >>= 8;
            self.bits -= 8;
        }
    }

    fn write_bit(&mut self, bit: bool) {
        self.write(u32::from(bit), 1);
    }

    fn write_simple_1(&mut self, sym: u8) {
        self.write_bit(true);
        self.write_bit(false);
        if sym <= 1 {
            self.write_bit(false);
            self.write(u32::from(sym), 1);
        } else {
            self.write_bit(true);
            self.write(u32::from(sym), 8);
        }
    }

    fn write_simple_2(&mut self, s0: u8, s1: u8) {
        self.write_bit(true);
        self.write_bit(true);
        if s0 <= 1 {
            self.write_bit(false);
            self.write(u32::from(s0), 1);
        } else {
            self.write_bit(true);
            self.write(u32::from(s0), 8);
        }
        self.write(u32::from(s1), 8);
    }

    /// Writes a normal prefix-code header using a flat 4-bit code for lengths `0..16`.
    fn write_normal_lengths(&mut self, lengths: &[u8]) {
        self.write_bit(false);
        self.write(15, 4); // num_cl = 19
        for &slot in &CL_ORDER {
            self.write(if slot < 16 { 4 } else { 0 }, 3);
        }
        self.write_bit(false); // full alphabet
        for &len in lengths {
            self.write(u32::from(len.reverse_bits() >> 4), 4);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.bytes.push((self.buf & 0xff) as u8);
        }
        self.bytes
    }
}

/// Builds a complete skewed code-length vector with lengths `1, 2, ..., max_bits, max_bits`.
fn skewed_lengths(alphabet_size: usize, max_bits: u8) -> Vec<u8> {
    let mut lengths = vec![0u8; alphabet_size];
    for l in 1..=max_bits {
        lengths[usize::from(l - 1)] = l;
    }
    lengths[usize::from(max_bits)] = max_bits;
    lengths
}

/// Returns canonical `(reversed_lsb_code, bit_len)` pairs for every symbol in `lengths`.
fn canonical_codes(lengths: &[u8]) -> Vec<(u32, u32)> {
    let mut count = [0u16; 16];
    let mut max_bits = 0usize;
    for &len in lengths {
        if len != 0 {
            let l = usize::from(len);
            count[l] += 1;
            if l > max_bits {
                max_bits = l;
            }
        }
    }
    let mut next_code = [0u32; 16];
    let mut code = 0u32;
    for bits in 1..=max_bits {
        code = (code + u32::from(count[bits - 1])) << 1;
        next_code[bits] = code;
    }
    let mut out = vec![(0u32, 0u32); lengths.len()];
    for (sym, &len) in lengths.iter().enumerate() {
        if len == 0 {
            continue;
        }
        let l = usize::from(len);
        let c = next_code[l];
        next_code[l] += 1;
        let rev = u32::from((c as u16).reverse_bits() >> (16 - l));
        out[sym] = (rev, u32::from(len));
    }
    out
}

fn read_group_from_bytes(bytes: &[u8], green_size: usize) -> HuffmanGroup {
    let mut br = BitReader::new(bytes);
    let mut budget = ByteBudget::new(1024 * 1024);
    HuffmanGroup::read(&mut br, green_size, &mut budget).unwrap()
}

fn decode_both(payload: &[u8], width: u32, height: u32) -> Vec<u8> {
    let limits = DecodeLimits::default();
    let alloc_out = decode_payload_rgba(payload, width, height, limits).unwrap();
    let mut into_out = vec![0x5au8; alloc_out.len()];
    decode_payload_rgba_into(payload, width, height, limits, &mut into_out).unwrap();
    assert_eq!(alloc_out, into_out);
    alloc_out
}

#[test]
fn flat_group_single_and_two_preserve_unsorted_order_and_layout() {
    let mut bw = BitWriter::default();
    bw.write_simple_1(42);
    bw.write_simple_2(200, 10);
    bw.write_simple_2(1, 0);
    bw.write_simple_1(255);
    bw.write_simple_1(0);
    let raw = bw.finish();

    let group = read_group_from_bytes(&raw, 280);
    assert_eq!(group.entries.len(), 7);
    assert_eq!(group.literal_max_bits, 2);
    assert_eq!((group.green.mask, group.green.max_bits), (0, 0));
    assert_eq!((group.red.mask, group.red.max_bits), (1, 1));
    assert_eq!((group.blue.mask, group.blue.max_bits), (1, 1));

    // Single consumes 0 bits even from an empty reader; Two reports EOF when empty.
    let mut empty = BitReader::new(&[]);
    assert_eq!(group.decode(group.green, &mut empty), Ok(42));
    assert_eq!(group.decode(group.red, &mut empty), Err(WebpError::UnexpectedEof));

    // Bit 0 -> first transmitted symbol, bit 1 -> second (unsorted per RFC 9649 / libwebp).
    let mut data = BitReader::new(&[0b10]);
    assert_eq!(group.decode(group.red, &mut data), Ok(200));
    assert_eq!(group.decode(group.red, &mut data), Ok(10));
    let mut data2 = BitReader::new(&[0b01]);
    assert_eq!(group.decode(group.blue, &mut data2), Ok(0));
    assert_eq!(group.decode(group.blue, &mut data2), Ok(1));

    // Exact ByteBudget boundary: 7 u32 entries = 28 bytes.
    let mut br_tight = BitReader::new(&raw);
    let mut tight = ByteBudget::new(27);
    assert!(matches!(
        HuffmanGroup::read(&mut br_tight, 280, &mut tight),
        Err(WebpError::MemoryLimitExceeded { .. })
    ));
    let mut br_exact = BitReader::new(&raw);
    let mut exact = ByteBudget::new(28);
    assert!(HuffmanGroup::read(&mut br_exact, 280, &mut exact).is_ok());
}

#[test]
fn canonical_subtables_one_to_fifteen_bits_and_truncation_errors() {
    for max_b in 1u8..=15 {
        let lens = skewed_lengths(256, max_b);
        let codes = canonical_codes(&lens);
        let mut bw = BitWriter::default();
        bw.write_simple_1(0);
        bw.write_normal_lengths(&lens);
        bw.write_simple_1(0);
        bw.write_simple_1(0);
        bw.write_simple_1(0);
        let group = read_group_from_bytes(&bw.finish(), 280);
        assert_eq!(group.red.max_bits, max_b);
        let expected_sub = if max_b > 8 { 1usize << (max_b - 8) } else { 0 };
        assert_eq!(group.entries.len(), 4 + 256 + expected_sub);

        let mut sym_bw = BitWriter::default();
        for &(rc, bl) in &codes[..=usize::from(max_b)] {
            sym_bw.write(rc, bl);
        }
        let encoded = sym_bw.finish();
        let mut br = BitReader::new(&encoded);
        for sym in 0..=u16::from(max_b) {
            assert_eq!(group.decode(group.red, &mut br), Ok(sym));
        }

        // Exact-bit truncation: every strict prefix returns UnexpectedEof.
        for sym in 0..=usize::from(max_b) {
            let (rc, bl) = codes[sym];
            for avail in 0..bl {
                let mut tbr = BitReader::new(&[]);
                tbr.set_raw_parts(0, u64::from(rc) & ((1u64 << avail) - 1), avail);
                assert_eq!(group.decode(group.red, &mut tbr), Err(WebpError::UnexpectedEof));
            }
            let mut buf = u64::from(rc) | (0x5555u64 << bl);
            let mut bits = bl + 16;
            let got = HuffmanGroup::decode_fast(&group.entries, group.red, &mut buf, &mut bits);
            assert_eq!(got, sym as u16);
            assert_eq!(bits, 16);
        }
    }

    // Invalid tables: empty, invalid single-symbol length, incomplete, and oversubscribed.
    let bad_empty = [0u8; 256];
    let mut bad_single = [0u8; 256];
    bad_single[3] = 2;
    let mut bad_incomplete = [0u8; 256];
    bad_incomplete[0] = 2;
    bad_incomplete[1] = 2;
    let mut bad_over = [0u8; 256];
    bad_over[0] = 1;
    bad_over[1] = 1;
    bad_over[2] = 1;
    for case in [&bad_empty, &bad_single, &bad_incomplete, &bad_over] {
        let mut bw = BitWriter::default();
        bw.write_normal_lengths(case);
        let raw = bw.finish();
        let mut br = BitReader::new(&raw);
        let mut budget = ByteBudget::new(65_536);
        assert_eq!(
            HuffmanGroup::read(&mut br, 256, &mut budget).unwrap_err(),
            WebpError::InvalidHuffmanTable
        );
    }
}

#[test]
fn literal_max_bits_zero_fifty_six_and_sixty_match_expected() {
    // Case A: literal_max_bits == 0 (tail-only and padded fast path).
    let mut bw0 = BitWriter::default();
    bw0.write_bit(false);
    bw0.write_bit(false);
    bw0.write_bit(false);
    bw0.write_simple_1(11);
    bw0.write_simple_1(22);
    bw0.write_simple_1(33);
    bw0.write_simple_1(44);
    bw0.write_simple_1(0);
    let solid = bw0.finish();
    let expected0: Vec<u8> = [22u8, 11, 33, 44].repeat(32);
    assert_eq!(decode_both(&solid, 8, 4), expected0);
    let mut solid_padded = solid.clone();
    solid_padded.extend_from_slice(&[0xa5; 16]);
    assert_eq!(decode_both(&solid_padded, 8, 4), expected0);

    // Cases B & C: literal_max_bits == 56 (4 * 14) and 60 (4 * 15, mid-literal refill).
    for max_b in [14u8, 15u8] {
        let g_lens = skewed_lengths(280, max_b);
        let c_lens = skewed_lengths(256, max_b);
        let g_codes = canonical_codes(&g_lens);
        let c_codes = canonical_codes(&c_lens);
        let mut bw = BitWriter::default();
        bw.write_bit(false); // no transforms
        bw.write_bit(false); // no cache
        bw.write_bit(false); // no meta
        bw.write_normal_lengths(&g_lens);
        bw.write_normal_lengths(&c_lens);
        bw.write_normal_lengths(&c_lens);
        bw.write_normal_lengths(&c_lens);
        bw.write_simple_1(0);
        let mut expected = Vec::new();
        let sym_count = usize::from(max_b) + 1;
        for i in 0..36usize {
            // Alternate max-length 4-channel pixels with mixed short/long symbols.
            let g = if i % 2 == 0 { usize::from(max_b) } else { (i * 3) % sym_count };
            let r = if i % 2 == 0 { usize::from(max_b) - 1 } else { (i * 5 + 1) % sym_count };
            let b = if i % 2 == 0 { usize::from(max_b) } else { (i * 7 + 2) % sym_count };
            let a = if i % 2 == 0 { usize::from(max_b) - 1 } else { (i * 11 + 3) % sym_count };
            bw.write(g_codes[g].0, g_codes[g].1);
            bw.write(c_codes[r].0, c_codes[r].1);
            bw.write(c_codes[b].0, c_codes[b].1);
            bw.write(c_codes[a].0, c_codes[a].1);
            expected.extend_from_slice(&[r as u8, g as u8, b as u8, a as u8]);
        }
        let payload = bw.finish();
        assert_eq!(decode_both(&payload, 9, 4), expected);
        // Truncating final byte must fail cleanly with UnexpectedEof.
        let truncated = &payload[..payload.len() - 1];
        assert_eq!(
            decode_payload_rgba(truncated, 9, 4, DecodeLimits::default()),
            Err(WebpError::UnexpectedEof)
        );
    }
}

#[test]
fn refill_mask_and_bits_64_entry_invariants() {
    let mut data = [0u8; 32];
    for (i, slot) in data.iter_mut().enumerate() {
        *slot = (i as u8).wrapping_mul(131).wrapping_add(17);
    }
    let stream_bits = |offset: usize, count: u32| -> u64 {
        let mut acc = 0u64;
        for k in 0..count {
            let bo = offset + k as usize;
            acc |= u64::from((data[bo >> 3] >> (bo & 7)) & 1) << k;
        }
        acc
    };

    for init_bits in 0u32..=64 {
        let start_pos = 8usize;
        let stream_off = start_pos * 8 - init_bits as usize;
        let mut bp = start_pos;
        let mut buf = stream_bits(stream_off, init_bits);
        let mut bits = init_bits;
        refill_if_needed(&data, &mut bp, &mut buf, &mut bits);
        assert!(bits >= 56 && bits <= 64);
        assert_eq!(bp * 8 - bits as usize, stream_off);
        if bits < 64 {
            assert_eq!(buf & ((1u64 << bits) - 1), stream_bits(stream_off, bits));
        } else {
            assert_eq!(buf, stream_bits(stream_off, 64));
        }
        // Consume 45 bits and refill again without masking to verify overlap-byte invariance.
        buf >>= 45;
        bits -= 45;
        refill_if_needed(&data, &mut bp, &mut buf, &mut bits);
        assert!(bits >= 56 && bits <= 63);
        let mut br = BitReader::new(&data);
        mask_and_sync(&mut br, bp, buf, bits);
        let synced = br.as_raw_parts();
        assert_eq!(synced.2 >> synced.3, 0);
        assert_eq!(br.read_bits(20), Ok(stream_bits(stream_off + 45, 20) as u32));
        assert_eq!(br.remaining_bits(), (data.len() * 8 - (stream_off + 65)) as u64);
    }

    // Enter decode_image_stream with br.available() == 64 on a literal_max_bits == 0 group.
    let mut gbw = BitWriter::default();
    gbw.write_simple_1(2);
    gbw.write_simple_1(1);
    gbw.write_simple_1(3);
    gbw.write_simple_1(4);
    gbw.write_simple_1(0);
    let group = read_group_from_bytes(&gbw.finish(), 280);
    let mut br = BitReader::new(&data);
    br.fill();
    assert_eq!(br.available(), 64);
    let header = StreamHeader {
        cache_bits: 0,
        cache_size: 0,
        huffman_bits: 0,
        meta_w: 0,
        meta_img: Vec::new(),
        groups: vec![group],
    };
    let mut out = Vec::with_capacity(4);
    decode_image_stream(&mut br, 4, 4, header, &mut out, DecodeLimits::default()).unwrap();
    assert_eq!(out, [[1, 2, 3, 4]; 4]);
    assert_eq!(br.available(), 64);
}

#[test]
fn single_group_fast_path_backref_and_color_cache() {
    // 1x12 strip, cache_bits = 2 (4 slots).
    let px0 = [10u8, 20, 30, 255];
    let px1 = [40u8, 50, 60, 200];
    let key0 = hash_rgba(px0, 2);
    let cache_sym0 = 280 + key0;
    // Green symbols: 20 (len 2), 50 (len 2), 259 (len=4 backref, len 2), cache_sym0 (len 2).
    let mut g_lens = [0u8; 284];
    g_lens[20] = 2;
    g_lens[50] = 2;
    g_lens[259] = 2;
    g_lens[cache_sym0] = 2;
    let g_codes = canonical_codes(&g_lens);

    let mut bw = BitWriter::default();
    bw.write_bit(false); // no transforms
    bw.write_bit(true); // color cache
    bw.write(2, 4); // cache_bits = 2
    bw.write_bit(false); // no meta
    bw.write_normal_lengths(&g_lens);
    bw.write_simple_2(10, 40);
    bw.write_simple_2(30, 60);
    bw.write_simple_2(255, 200);
    bw.write_simple_1(1); // dist_sym = 1 -> plane_code = 2 -> (dx=1, dy=0) -> dist = 1

    // px[0] = px0, px[1] = px1, px[2] = cache hit px0, px[3..7] = backref len 4 dist 1,
    // px[7..11] = backref len 4 dist 1, px[11] = px1.
    bw.write(g_codes[20].0, g_codes[20].1);
    bw.write_bit(false);
    bw.write_bit(false);
    bw.write_bit(false);
    bw.write(g_codes[50].0, g_codes[50].1);
    bw.write_bit(true);
    bw.write_bit(true);
    bw.write_bit(true);
    bw.write(g_codes[cache_sym0].0, g_codes[cache_sym0].1);
    bw.write(g_codes[259].0, g_codes[259].1);
    bw.write(g_codes[259].0, g_codes[259].1);
    bw.write(g_codes[50].0, g_codes[50].1);
    bw.write_bit(true);
    bw.write_bit(true);
    bw.write_bit(true);

    let mut payload = bw.finish();
    payload.extend_from_slice(&[0u8; 16]); // keep backref inside the fast loop
    let mut expected = Vec::new();
    expected.extend_from_slice(&px0);
    expected.extend_from_slice(&px1);
    for _ in 0..9 {
        expected.extend_from_slice(&px0);
    }
    expected.extend_from_slice(&px1);
    assert_eq!(decode_both(&payload, 12, 1), expected);

    // Non-cached overlapping backref (dist = 2, len = 4) inside the fast loop, plus OOB backref.
    // dist_sym = 4 -> extra_bits = 1, offset = 4 -> plane_code = 6 -> DISTANCE_MAP[5] = (2, 0).
    let mut g2_lens = [0u8; 280];
    g2_lens[10] = 1; // literal green 10
    g2_lens[20] = 2; // literal green 20
    g2_lens[259] = 2; // len = 4 backref
    let g2_codes = canonical_codes(&g2_lens);
    let mut bw2 = BitWriter::default();
    bw2.write_bit(false);
    bw2.write_bit(false);
    bw2.write_bit(false);
    bw2.write_normal_lengths(&g2_lens);
    bw2.write_simple_1(1);
    bw2.write_simple_1(2);
    bw2.write_simple_1(255);
    bw2.write_simple_1(4); // dist_sym = 4 (1 extra bit)
    bw2.write(g2_codes[10].0, g2_codes[10].1);
    bw2.write(g2_codes[20].0, g2_codes[20].1);
    bw2.write(g2_codes[259].0, g2_codes[259].1);
    bw2.write_bit(true); // extra = 1 -> plane_code = 6 -> (2, 0) -> dist = 2
    let mut ov_payload = bw2.finish();
    ov_payload.extend_from_slice(&[0u8; 16]);
    assert_eq!(
        decode_both(&ov_payload, 6, 1),
        [1u8, 10, 2, 255, 1, 20, 2, 255].repeat(3)
    );

    // OOB backref: backref at pos = 0 (dist = 1 > pos = 0) fails with InvalidBitstream.
    let mut bw_oob = BitWriter::default();
    bw_oob.write_bit(false);
    bw_oob.write_bit(false);
    bw_oob.write_bit(false);
    bw_oob.write_normal_lengths(&g2_lens);
    bw_oob.write_simple_1(1);
    bw_oob.write_simple_1(2);
    bw_oob.write_simple_1(255);
    bw_oob.write_simple_1(1);
    bw_oob.write(g2_codes[259].0, g2_codes[259].1);
    let mut oob_payload = bw_oob.finish();
    oob_payload.extend_from_slice(&[0u8; 16]);
    assert_eq!(
        decode_payload_rgba(&oob_payload, 4, 1, DecodeLimits::default()),
        Err(WebpError::InvalidBitstream)
    );
}

#[test]
fn meta_huffman_tiles_and_slice_copy_overlapping() {
    // 8x1 with huffman_bits = 2 -> 2 tiles: group 0 (Single red), group 1 (Two green).
    let mut bw = BitWriter::default();
    bw.write_bit(false); // no transforms
    bw.write_bit(false); // no cache
    bw.write_bit(true); // meta-prefix image
    bw.write(0, 3); // huffman_bits = 2 -> 2x1 meta image
    bw.write_bit(false); // meta: no cache
    bw.write_simple_2(0, 1); // meta green = 0, 1 -> group_idx 0, 1
    bw.write_simple_1(0); // meta red = 0
    bw.write_simple_1(0); // meta blue = 0
    bw.write_simple_1(255); // meta alpha
    bw.write_simple_1(0); // meta dist
    bw.write_bit(false); // tile 0 -> group 0
    bw.write_bit(true); // tile 1 -> group 1
    // Group 0: solid [200, 10, 20, 255]
    bw.write_simple_1(10);
    bw.write_simple_1(200);
    bw.write_simple_1(20);
    bw.write_simple_1(255);
    bw.write_simple_1(0);
    // Group 1: green toggles 99/11 via unsorted Two
    bw.write_simple_2(99, 11);
    bw.write_simple_1(5);
    bw.write_simple_1(6);
    bw.write_simple_1(255);
    bw.write_simple_1(0);
    bw.write(0b1010, 4);
    let mut payload = bw.finish();
    payload.extend_from_slice(&[0u8; 16]);
    let mut expected = Vec::new();
    for _ in 0..4 {
        expected.extend_from_slice(&[200, 10, 20, 255]);
    }
    for g in [99u8, 11, 99, 11] {
        expected.extend_from_slice(&[5, g, 6, 255]);
    }
    assert_eq!(decode_both(&payload, 8, 1), expected);

    // Exhaustive exponential copy_overlapping vs bytewise oracle on slices and Vecs.
    for dist in 1usize..=32 {
        for len in 1usize..=100 {
            let pos = dist + 4;
            let sentinel = [0xaa, 0xbb, 0xcc, 0xdd];
            let mut ref_buf = Vec::with_capacity(pos + len + 1);
            for i in 0..pos {
                ref_buf.push([(i * 19) as u8, (i * 37) as u8, (i * 73) as u8, (i * 97) as u8]);
            }
            let mut vec_buf = ref_buf.clone();
            vec_buf.reserve(len);
            ref_buf.resize(pos + len, [0; 4]);
            ref_buf.push(sentinel);
            let mut slice_buf = ref_buf.clone();

            for i in 0..len {
                ref_buf[pos + i] = ref_buf[pos - dist + i];
            }
            let slice: &mut [[u8; 4]] = &mut slice_buf;
            slice.copy_overlapping(pos, dist, len);
            vec_buf.copy_overlapping(pos, dist, len);

            assert_eq!(slice_buf, ref_buf);
            assert_eq!(vec_buf.as_slice(), &ref_buf[..pos + len]);
        }
    }
}
