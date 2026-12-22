//! Parity and precedence tests for unzeroed `VP8L` and animated WebP decoding.

use rune_webp::{
    AlphaMode, AnimDecoder, DecodeLimits, WebpError, decode_rgba8, decode_rgba8_into,
    premultiply_channel, premultiply_rgba8,
};

fn push_chunk(dst: &mut Vec<u8>, fourcc: &[u8; 4], payload: &[u8]) {
    dst.extend_from_slice(fourcc);
    dst.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    dst.extend_from_slice(payload);
    if payload.len() & 1 == 1 {
        dst.push(0);
    }
}

fn wrap_riff(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut body = b"WEBP".to_vec();
    for (cc, data) in chunks {
        push_chunk(&mut body, cc, data);
    }
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn make_vp8x(flags: u8, w: u32, h: u32) -> [u8; 10] {
    let mut out = [0u8; 10];
    out[0] = flags;
    let wm = (w - 1).to_le_bytes();
    let hm = (h - 1).to_le_bytes();
    out[4..7].copy_from_slice(&wm[..3]);
    out[7..10].copy_from_slice(&hm[..3]);
    out
}

struct AnmfSpec<'a> {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    dur: u32,
    blend_none: bool,
    dispose_bg: bool,
    vp8l: &'a [u8],
}

fn make_anmf(spec: AnmfSpec<'_>) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(spec.x / 2).to_le_bytes()[..3]);
    out.extend_from_slice(&(spec.y / 2).to_le_bytes()[..3]);
    out.extend_from_slice(&(spec.w - 1).to_le_bytes()[..3]);
    out.extend_from_slice(&(spec.h - 1).to_le_bytes()[..3]);
    out.extend_from_slice(&spec.dur.to_le_bytes()[..3]);
    out.push(((spec.blend_none as u8) << 1) | (spec.dispose_bg as u8));
    push_chunk(&mut out, b"VP8L", spec.vp8l);
    out
}

fn make_vp8l_chunk(w: u32, h: u32, has_alpha: bool, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + payload.len());
    out.push(0x2f);
    let bits = (w - 1) | ((h - 1) << 14) | (u32::from(has_alpha) << 28);
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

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
        self.buf |= (u64::from(val) & ((1u64 << n) - 1)) << self.bits;
        self.bits += n;
        while self.bits >= 8 {
            self.bytes.push((self.buf & 0xff) as u8);
            self.buf >>= 8;
            self.bits -= 8;
        }
    }

    fn write_bit(&mut self, b: bool) {
        self.write(u32::from(b), 1);
    }

    fn write_rev(&mut self, code: u32, bits: u32) {
        let rev = u32::from((code as u16).reverse_bits() >> (16 - bits));
        self.write(rev, bits);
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

    fn write_normal_flat_256(&mut self, alphabet_size: usize) {
        self.write_bit(false);
        self.write(12 - 4, 4);
        for i in 0..12 {
            self.write(if i == 11 { 1 } else { 0 }, 3);
        }
        if alphabet_size == 256 {
            self.write_bit(false);
        } else {
            self.write_bit(true);
            self.write(3, 3);
            self.write(254, 8);
        }
    }

    /// Writes a canonical prefix tree where each sorted symbol in `syms` (`2^k`, `1 <= k <= 4`)
    /// gets code length `k` and canonical code equal to its index in `syms`.
    fn write_uniform_normal(&mut self, alphabet_size: usize, syms: &[usize]) {
        assert!(syms.len().is_power_of_two() && syms.len() >= 2 && syms.len() <= 16);
        let k = syms.len().trailing_zeros();
        self.write_bit(false);
        // CODE_LEN_ORDER[0..7] = [17, 18, 0, 1, 2, 3, 4].
        // Assign cl=0 -> len 1 (code 0), cl=k -> len 2 (code 10, rev 01), cl=18 -> len 2 (11).
        self.write(7 - 4, 4);
        self.write(0, 3); // 17
        self.write(2, 3); // 18
        self.write(1, 3); // 0
        for len_sym in 1..=4 {
            self.write(if len_sym == k { 2 } else { 0 }, 3);
        }
        self.write_bit(false); // no max_symbol

        let mut cur = 0usize;
        for &s in syms {
            self.write_cl_zeros(s - cur);
            self.write(0b01, 2);
            cur = s + 1;
        }
        self.write_cl_zeros(alphabet_size - cur);
    }

    fn write_cl_zeros(&mut self, mut count: usize) {
        while count >= 11 {
            let run = count.min(138);
            self.write(0b11, 2);
            self.write((run - 11) as u32, 7);
            count -= run;
        }
        for _ in 0..count {
            self.write(0, 1);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.bytes.push((self.buf & 0xff) as u8);
        }
        self.bytes
    }
}

fn write_flat_stream(bw: &mut BitWriter, read_meta: bool, rgba: &[u8]) {
    bw.write_bit(false); // no color cache
    if read_meta {
        bw.write_bit(false);
    }
    bw.write_normal_flat_256(280);
    bw.write_normal_flat_256(256);
    bw.write_normal_flat_256(256);
    bw.write_normal_flat_256(256);
    bw.write_simple_1(0);
    for px in rgba.chunks_exact(4) {
        bw.write_rev(u32::from(px[1]), 8);
        bw.write_rev(u32::from(px[0]), 8);
        bw.write_rev(u32::from(px[2]), 8);
        bw.write_rev(u32::from(px[3]), 8);
    }
}

fn encode_flat_vp8l_chunk(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let mut bw = BitWriter::default();
    bw.write_bit(false); // no transforms
    write_flat_stream(&mut bw, true, rgba);
    make_vp8l_chunk(w, h, true, &bw.finish())
}

fn encode_copy_value(val: u32) -> (usize, u32, u32) {
    assert!(val >= 1);
    if val <= 4 {
        return ((val - 1) as usize, 0, 0);
    }
    let mut prefix = 4u32;
    loop {
        let extra_bits = (prefix - 2) >> 1;
        let offset = (2 + (prefix & 1)) << extra_bits;
        let count = 1u32 << extra_bits;
        if val <= offset + count {
            return (prefix as usize, val - offset - 1, extra_bits);
        }
        prefix += 1;
    }
}

fn pad_to_pow2(syms: &mut Vec<usize>, limit: usize) {
    syms.sort_unstable();
    syms.dedup();
    let target = syms.len().max(2).next_power_of_two();
    let mut fill = limit - 1;
    while syms.len() < target {
        if !syms.contains(&fill) {
            syms.push(fill);
        }
        fill -= 1;
    }
    syms.sort_unstable();
}

const fn hash_rgba(px: [u8; 4], cache_bits: u32) -> usize {
    let argb = u32::from_be_bytes([px[3], px[0], px[1], px[2]]);
    (argb.wrapping_mul(0x1e35_a7bd) >> (32 - cache_bits)) as usize
}

#[derive(Clone, Copy)]
enum Token {
    Lit([u8; 4]),
    Copy { dist: u32, len: u32 },
    Cache(usize),
}

fn write_lz77_stream(bw: &mut BitWriter, read_meta: bool, cache_bits: u32, tokens: &[Token]) {
    if cache_bits > 0 {
        bw.write_bit(true);
        bw.write(cache_bits, 4);
    } else {
        bw.write_bit(false);
    }
    if read_meta {
        bw.write_bit(false);
    }
    let cache_size = if cache_bits > 0 { 1usize << cache_bits } else { 0 };
    let mut green_syms = Vec::new();
    let mut dist_syms = Vec::new();
    for &tok in tokens {
        match tok {
            Token::Lit(px) => green_syms.push(usize::from(px[1])),
            Token::Copy { dist, len } => {
                green_syms.push(256 + encode_copy_value(len).0);
                dist_syms.push(encode_copy_value(120 + dist).0);
            }
            Token::Cache(key) => green_syms.push(280 + key),
        }
    }
    pad_to_pow2(&mut green_syms, 256);
    bw.write_uniform_normal(280 + cache_size, &green_syms);
    bw.write_normal_flat_256(256);
    bw.write_normal_flat_256(256);
    bw.write_normal_flat_256(256);

    dist_syms.sort_unstable();
    dist_syms.dedup();
    let single_dist = dist_syms.len() <= 1;
    if single_dist {
        let sym = dist_syms.first().copied().unwrap_or(0) as u8;
        bw.write_simple_1(sym);
    } else {
        pad_to_pow2(&mut dist_syms, 40);
        bw.write_uniform_normal(40, &dist_syms);
    }

    let g_bits = green_syms.len().trailing_zeros();
    let d_bits = dist_syms.len().trailing_zeros();
    for &tok in tokens {
        match tok {
            Token::Lit(px) => {
                let idx = green_syms.binary_search(&usize::from(px[1])).unwrap() as u32;
                bw.write_rev(idx, g_bits);
                bw.write_rev(u32::from(px[0]), 8);
                bw.write_rev(u32::from(px[2]), 8);
                bw.write_rev(u32::from(px[3]), 8);
            }
            Token::Copy { dist, len } => {
                let (lp, le, lb) = encode_copy_value(len);
                let g_idx = green_syms.binary_search(&(256 + lp)).unwrap() as u32;
                bw.write_rev(g_idx, g_bits);
                bw.write(le, lb);
                let (dp, de, db) = encode_copy_value(120 + dist);
                if !single_dist {
                    let d_idx = dist_syms.binary_search(&dp).unwrap() as u32;
                    bw.write_rev(d_idx, d_bits);
                }
                bw.write(de, db);
            }
            Token::Cache(key) => {
                let g_idx = green_syms.binary_search(&(280 + key)).unwrap() as u32;
                bw.write_rev(g_idx, g_bits);
            }
        }
    }
}

fn build_lz77_webp(w: u32, h: u32, cache_bits: u32, tokens: &[Token]) -> Vec<u8> {
    let mut bw = BitWriter::default();
    bw.write_bit(false); // no transforms
    write_lz77_stream(&mut bw, true, cache_bits, tokens);
    wrap_riff(&[(b"VP8L", &make_vp8l_chunk(w, h, true, &bw.finish()))])
}

fn assert_vp8l_parity(webp: &[u8], expected: &[u8], label: &str) {
    let limits = DecodeLimits::default();
    let got = decode_rgba8(webp, limits).unwrap_or_else(|e| panic!("{label}: alloc err {e:?}"));
    assert_eq!(got.pixels, expected, "{label}: alloc pixels mismatch");
    let mut into = vec![0xa5u8; expected.len()];
    decode_rgba8_into(webp, &mut into, limits)
        .unwrap_or_else(|e| panic!("{label}: into err {e:?}"));
    assert_eq!(into, got.pixels, "{label}: into vs alloc mismatch");
}

#[test]
fn vp8l_unzeroed_lz77_modes_and_into_parity() {
    let p = [
        [10u8, 11, 12, 255],
        [40, 41, 42, 200],
        [70, 71, 72, 128],
        [100, 101, 102, 64],
        [130, 131, 132, 0],
        [160, 161, 162, 250],
        [190, 191, 192, 180],
        [220, 221, 222, 90],
    ];

    // Pure literals.
    let mut lit_rgba = Vec::with_capacity(17 * 5 * 4);
    for i in 0u32..(17 * 5) {
        lit_rgba.extend_from_slice(&[
            (i * 19) as u8,
            (i * 37 + 3) as u8,
            (i * 53 + 7) as u8,
            (i * 11) as u8,
        ]);
    }
    let lit_webp = wrap_riff(&[(b"VP8L", &encode_flat_vp8l_chunk(17, 5, &lit_rgba))]);
    assert_vp8l_parity(&lit_webp, &lit_rgba, "literals");

    // dist == 1 RLE.
    for len in [1u32, 4, 17, 35] {
        let toks = [Token::Lit(p[1]), Token::Copy { dist: 1, len }];
        let expected = p[1].repeat(1 + len as usize);
        let webp = build_lz77_webp(1 + len, 1, 0, &toks);
        assert_vp8l_parity(&webp, &expected, "rle_dist_1");
    }

    // 1 < dist < length overlapping LZ77 (dist = 2, 3, 5) spanning multiple doubling steps.
    for (dist, len) in [(2usize, 3usize), (2, 19), (3, 12), (3, 29), (5, 6), (5, 37)] {
        let mut toks = vec![Token::Lit(p[7])]; // prefix before match window
        let mut expected_px = vec![p[7]];
        for &px in &p[..dist] {
            toks.push(Token::Lit(px));
            expected_px.push(px);
        }
        toks.push(Token::Copy { dist: dist as u32, len: len as u32 });
        for i in 0..len {
            expected_px.push(p[i % dist]);
        }
        let expected: Vec<u8> = expected_px.into_iter().flatten().collect();
        let webp = build_lz77_webp((1 + dist + len) as u32, 1, 0, &toks);
        assert_vp8l_parity(&webp, &expected, "overlapping_lz77");
    }

    // dist >= length non-overlapping (dist == length and dist > length).
    for (dist, len) in [(5usize, 5usize), (8, 4), (10, 6)] {
        let seed_len = dist + 2;
        let mut toks = Vec::new();
        let mut expected_px = Vec::new();
        for i in 0..seed_len {
            let px = p[i % p.len()];
            toks.push(Token::Lit(px));
            expected_px.push(px);
        }
        toks.push(Token::Copy { dist: dist as u32, len: len as u32 });
        let start = seed_len - dist;
        for i in 0..len {
            expected_px.push(expected_px[start + i]);
        }
        let expected: Vec<u8> = expected_px.into_iter().flatten().collect();
        let webp = build_lz77_webp((seed_len + len) as u32, 1, 0, &toks);
        assert_vp8l_parity(&webp, &expected, "nonoverlapping_lz77");
    }

    // Color cache enabled with RLE, overlapping dist=3, non-overlapping, and cache lookup.
    // p[0..3] hash to distinct slots under cache_bits = 3 (4, 3, 5).
    let key2 = hash_rgba(p[2], 3);
    let toks = [
        Token::Lit(p[0]),
        Token::Lit(p[1]),
        Token::Lit(p[2]),
        Token::Copy { dist: 3, len: 10 },
        Token::Copy { dist: 1, len: 5 },
        Token::Copy { dist: 6, len: 4 },
        Token::Cache(key2),
    ];
    let mut expected_px = vec![p[0], p[1], p[2]];
    for _ in 0..10 {
        let px = expected_px[expected_px.len() - 3];
        expected_px.push(px);
    }
    let last = *expected_px.last().unwrap();
    for _ in 0..5 {
        expected_px.push(last);
    }
    for _ in 0..4 {
        let px = expected_px[expected_px.len() - 6];
        expected_px.push(px);
    }
    expected_px.push(p[2]);
    let expected: Vec<u8> = expected_px.into_iter().flatten().collect();
    let webp = build_lz77_webp(23, 1, 3, &toks);
    assert_vp8l_parity(&webp, &expected, "cached_lz77");
}

#[test]
fn vp8l_unzeroed_color_indexing_bundled_and_subimage_parity() {
    // 1. SubtractGreen + 1-bit bundled ColorIndexing (13x3, cur_width = 2) so inverse runs
    //    ColorIndexing across the resized tail before SubtractGreen touches all 39 pixels.
    let mut bw = BitWriter::default();
    bw.write_bit(true);
    bw.write(2, 2); // SubtractGreen
    bw.write_bit(true);
    bw.write(3, 2); // ColorIndexing
    bw.write(1, 8); // table_size = 2 (width_bits = 3, 8 px per byte)
    // Delta-coded palette: [10, 20, 30, 255], [100, 50, 10, 128].
    write_flat_stream(&mut bw, false, &[10, 20, 30, 255, 90, 30, 236, 129]);
    bw.write_bit(false); // end transforms
    let packed_rows: [[u8; 2]; 3] =
        [[0b1011_0100, 0b0001_0110], [0b0100_1110, 0b0000_1001], [0xff, 0x05]];
    let mut packed_rgba = Vec::new();
    for row in packed_rows {
        for byte in row {
            packed_rgba.extend_from_slice(&[0, byte, 0, 255]);
        }
    }
    write_flat_stream(&mut bw, true, &packed_rgba);
    let pal = [[10u8, 20, 30, 255], [100, 50, 10, 128]];
    let mut expected = Vec::with_capacity(13 * 3 * 4);
    for row in packed_rows {
        for x in 0..13usize {
            let idx = usize::from((row[x >> 3] >> (x & 7)) & 1);
            let px = pal[idx];
            expected.extend_from_slice(&[
                px[0].wrapping_add(px[1]),
                px[1],
                px[2].wrapping_add(px[1]),
                px[3],
            ]);
        }
    }
    let webp = wrap_riff(&[(b"VP8L", &make_vp8l_chunk(13, 3, true, &bw.finish()))]);
    assert_vp8l_parity(&webp, &expected, "color_indexing_1bit_subtract_green");

    // 2. 2-bit bundled ColorIndexing (7x2, table_size = 3) with LZ77-encoded palette subimage
    //    and out-of-range index 3 mapping to [0, 0, 0, 0].
    let mut bw = BitWriter::default();
    bw.write_bit(true);
    bw.write(3, 2); // ColorIndexing
    bw.write(2, 8); // table_size = 3 (width_bits = 2, 4 px per byte)
    let pal_toks = [Token::Lit([10, 20, 30, 255]), Token::Copy { dist: 1, len: 2 }];
    write_lz77_stream(&mut bw, false, 0, &pal_toks);
    bw.write_bit(false); // end transforms
    let g0 = 0b11_10_01_00u8; // indices 0, 1, 2, 3
    let g1 = 0b00_00_01_10u8; // indices 2, 1, 0, 0
    let img_toks =
        [Token::Lit([0, g0, 0, 255]), Token::Lit([0, g1, 0, 255]), Token::Copy { dist: 2, len: 2 }];
    write_lz77_stream(&mut bw, true, 0, &img_toks);
    let pal3 = [[10u8, 20, 30, 255], [20, 40, 60, 254], [30, 60, 90, 253], [0, 0, 0, 0]];
    let mut expected3 = Vec::with_capacity(7 * 2 * 4);
    for _ in 0..2 {
        for x in 0..7usize {
            let byte = if x < 4 { g0 } else { g1 };
            let idx = usize::from((byte >> ((x & 3) * 2)) & 3);
            expected3.extend_from_slice(&pal3[idx]);
        }
    }
    let webp3 = wrap_riff(&[(b"VP8L", &make_vp8l_chunk(7, 2, true, &bw.finish()))]);
    assert_vp8l_parity(&webp3, &expected3, "color_indexing_2bit_lz77_subimage");

    // 3. Unbundled ColorIndexing (table_size = 17, width_bits = 0, cur_width == width).
    let mut bw = BitWriter::default();
    bw.write_bit(true);
    bw.write(3, 2);
    bw.write(16, 8); // table_size = 17
    let pal17_toks = [Token::Lit([5, 7, 9, 255]), Token::Copy { dist: 1, len: 16 }];
    write_lz77_stream(&mut bw, false, 0, &pal17_toks);
    bw.write_bit(false);
    let toks17 =
        [Token::Lit([0, 0, 0, 255]), Token::Lit([0, 16, 0, 255]), Token::Lit([0, 20, 0, 255])];
    write_lz77_stream(&mut bw, true, 0, &toks17);
    let mut pal17 = [[0u8; 4]; 17];
    pal17[0] = [5, 7, 9, 255];
    for i in 1..17 {
        pal17[i] = [
            pal17[i - 1][0].wrapping_add(5),
            pal17[i - 1][1].wrapping_add(7),
            pal17[i - 1][2].wrapping_add(9),
            pal17[i - 1][3].wrapping_add(255),
        ];
    }
    let expected17 = [pal17[0], pal17[16], [0, 0, 0, 0]].concat();
    let webp17 = wrap_riff(&[(b"VP8L", &make_vp8l_chunk(3, 1, true, &bw.finish()))]);
    assert_vp8l_parity(&webp17, &expected17, "color_indexing_unbundled");
}

#[test]
fn vp8l_memory_limit_precedence_over_eof_and_bad_backref() {
    // 1. Main payload (8x8 = 256 B) truncated to empty.
    let empty_8x8 = wrap_riff(&[(b"VP8L", &make_vp8l_chunk(8, 8, true, &[]))]);
    let lim_255 = DecodeLimits::new(16, 16, 256, 255);
    let lim_256 = DecodeLimits::new(16, 16, 256, 256);
    assert_eq!(
        decode_rgba8(&empty_8x8, lim_255),
        Err(WebpError::MemoryLimitExceeded { needed: Some(256), max: 255 })
    );
    assert_eq!(decode_rgba8(&empty_8x8, lim_256), Err(WebpError::UnexpectedEof));
    let mut dst = [0u8; 256];
    assert_eq!(
        decode_rgba8_into(&empty_8x8, &mut dst, lim_255),
        Err(WebpError::MemoryLimitExceeded { needed: Some(256), max: 255 })
    );
    assert_eq!(decode_rgba8_into(&empty_8x8, &mut dst, lim_256), Err(WebpError::UnexpectedEof));

    // 2. Predictor subimage (8x8, size_bits = 2 -> 2x2 = 16 B) truncated mid-cache_bits.
    //    Bits: 1 (transform), 00 (Predictor), 000 (size_bits=2), 1 (use_color_cache), 1 pad bit left.
    let mut bw = BitWriter::default();
    bw.write_bit(true);
    bw.write(0, 2);
    bw.write(0, 3);
    bw.write_bit(true);
    let pred_trunc = wrap_riff(&[(b"VP8L", &make_vp8l_chunk(8, 8, true, &bw.finish()))]);
    let lim_271 = DecodeLimits::new(16, 16, 256, 271);
    let lim_272 = DecodeLimits::new(16, 16, 256, 272);
    assert_eq!(
        decode_rgba8(&pred_trunc, lim_271),
        Err(WebpError::MemoryLimitExceeded { needed: Some(272), max: 271 })
    );
    assert_eq!(decode_rgba8(&pred_trunc, lim_272), Err(WebpError::UnexpectedEof));
    assert_eq!(
        decode_rgba8_into(&pred_trunc, &mut dst, lim_271),
        Err(WebpError::MemoryLimitExceeded { needed: Some(272), max: 271 })
    );
    assert_eq!(decode_rgba8_into(&pred_trunc, &mut dst, lim_272), Err(WebpError::UnexpectedEof));

    // 3. Out-of-bounds back-references rejected on both paths without reallocation.
    let bad_dist_zero = build_lz77_webp(2, 1, 0, &[Token::Copy { dist: 1, len: 1 }]);
    let bad_dist =
        build_lz77_webp(4, 1, 0, &[Token::Lit([1, 2, 3, 255]), Token::Copy { dist: 2, len: 1 }]);
    let bad_len =
        build_lz77_webp(3, 1, 0, &[Token::Lit([1, 2, 3, 255]), Token::Copy { dist: 1, len: 3 }]);
    let def = DecodeLimits::default();
    for (webp, nbytes) in [(&bad_dist_zero, 8usize), (&bad_dist, 16), (&bad_len, 12)] {
        assert_eq!(decode_rgba8(webp, def), Err(WebpError::InvalidBitstream));
        let mut buf = vec![0u8; nbytes];
        assert_eq!(decode_rgba8_into(webp, &mut buf, def), Err(WebpError::InvalidBitstream));
    }
}

fn assert_anim_parity(webp: &[u8], bg_override: Option<[u8; 4]>, canvas_len: usize) {
    let limits = DecodeLimits::default();
    for mode in [AlphaMode::Straight, AlphaMode::Premultiplied] {
        let mut dec_alloc = AnimDecoder::new(webp, limits).unwrap();
        let mut dec_into = AnimDecoder::new(webp, limits).unwrap();
        if let Some(bg) = bg_override {
            dec_alloc.set_background_color(bg);
            dec_into.set_background_color(bg);
        }
        loop {
            let a = dec_alloc.next_composited(mode).transpose().unwrap();
            let mut dst = vec![0xccu8; canvas_len];
            let b = dec_into.read_frame_into(&mut dst, mode).unwrap();
            match (a, b) {
                (Some(frame), Some(dur)) => {
                    assert_eq!(frame.duration_ms, dur);
                    assert_eq!(frame.pixels, dst);
                }
                (None, None) => break,
                _ => panic!("frame count mismatch between next_composited and read_frame_into"),
            }
        }
    }
}

#[test]
fn anim_unzeroed_frame0_and_alpha_mode_parity() {
    let limits = DecodeLimits::default();
    // 18x18 = 324 px = 1,296 B (> 1,024 B stack tile) covering multi-tile + tail paths.
    let (cw, ch) = (18u32, 18u32);
    let canvas_len = (cw * ch * 4) as usize;
    let vp8x = make_vp8x((1 << 4) | (1 << 1), cw, ch);
    // Wire BGRA [120, 80, 40, 200] -> RGBA [40, 80, 120, 200].
    let anim = [120u8, 80, 40, 200, 0, 0];

    let mut f0_rgba = Vec::with_capacity(canvas_len);
    for i in 0..324usize {
        let a = match i % 5 {
            0 => 0,
            1 => 255,
            _ => (i * 29) as u8,
        };
        f0_rgba.extend_from_slice(&[
            (i * 17 + 5) as u8,
            (i * 31 + 11) as u8,
            (i * 47 + 19) as u8,
            a,
        ]);
    }
    let f0_vp8l = encode_flat_vp8l_chunk(cw, ch, &f0_rgba);

    // 1. Frame 0 full-canvas BlendOp::None + DisposeOp::Background, followed by 2x2 sub-frame.
    let f1_vp8l = encode_flat_vp8l_chunk(2, 2, &[200u8, 10, 50, 128].repeat(4));
    let full_webp = wrap_riff(&[
        (b"VP8X", &vp8x),
        (b"ANIM", &anim),
        (
            b"ANMF",
            &make_anmf(AnmfSpec {
                x: 0,
                y: 0,
                w: cw,
                h: ch,
                dur: 40,
                blend_none: true,
                dispose_bg: true,
                vp8l: &f0_vp8l,
            }),
        ),
        (
            b"ANMF",
            &make_anmf(AnmfSpec {
                x: 4,
                y: 6,
                w: 2,
                h: 2,
                dur: 60,
                blend_none: false,
                dispose_bg: false,
                vp8l: &f1_vp8l,
            }),
        ),
    ]);
    assert_anim_parity(&full_webp, None, canvas_len);
    let mut dec = AnimDecoder::new(&full_webp, limits).unwrap();
    let frame0_straight = dec.next_composited(AlphaMode::Straight).unwrap().unwrap();
    // BlendOp::None overwrites verbatim, including a=0 pixels with non-zero RGB.
    assert_eq!(frame0_straight.pixels, f0_rgba);
    // Frame 1 must see background [40, 80, 120, 200] at (0, 0) due to frame 0 DisposeOp::Background.
    let frame1_straight = dec.next_composited(AlphaMode::Straight).unwrap().unwrap();
    assert_eq!(&frame1_straight.pixels[..4], &[40, 80, 120, 200]);

    let mut dec_pre = AnimDecoder::new(&full_webp, limits).unwrap();
    let frame0_pre = dec_pre.next_composited(AlphaMode::Premultiplied).unwrap().unwrap();
    let mut expected_pre = f0_rgba.clone();
    premultiply_rgba8(&mut expected_pre);
    assert_eq!(frame0_pre.pixels, expected_pre);

    // 2. Frame 0 sub-rect BlendOp::Alpha with non-zero background and zero-background override.
    let sub_vp8l = encode_flat_vp8l_chunk(4, 4, &[220u8, 60, 40, 128].repeat(16));
    let sub_webp = wrap_riff(&[
        (b"VP8X", &vp8x),
        (b"ANIM", &anim),
        (
            b"ANMF",
            &make_anmf(AnmfSpec {
                x: 6,
                y: 8,
                w: 4,
                h: 4,
                dur: 50,
                blend_none: false,
                dispose_bg: false,
                vp8l: &sub_vp8l,
            }),
        ),
    ]);
    assert_anim_parity(&sub_webp, None, canvas_len);
    assert_anim_parity(&sub_webp, Some([0, 0, 0, 0]), canvas_len);
    let mut sub_dec = AnimDecoder::new(&sub_webp, limits).unwrap();
    let sub_f0 = sub_dec.next_composited(AlphaMode::Straight).unwrap().unwrap();
    // Corners past the 1,024 B tile boundary hold the background color.
    assert_eq!(&sub_f0.pixels[..4], &[40, 80, 120, 200]);
    assert_eq!(&sub_f0.pixels[canvas_len - 4..], &[40, 80, 120, 200]);

    // 3. Full-canvas BlendOp::Alpha over transparent black keeps [0, 0, 0, 0] for a=0 non-zero RGB.
    let alpha_full_vp8l = encode_flat_vp8l_chunk(4, 4, &[10u8, 20, 30, 0].repeat(16));
    let alpha_full_webp = wrap_riff(&[
        (b"VP8X", &make_vp8x((1 << 4) | (1 << 1), 4, 4)),
        (b"ANIM", &[0, 0, 0, 0, 0, 0]),
        (
            b"ANMF",
            &make_anmf(AnmfSpec {
                x: 0,
                y: 0,
                w: 4,
                h: 4,
                dur: 10,
                blend_none: false,
                dispose_bg: false,
                vp8l: &alpha_full_vp8l,
            }),
        ),
    ]);
    assert_anim_parity(&alpha_full_webp, None, 64);
    let mut af_dec = AnimDecoder::new(&alpha_full_webp, limits).unwrap();
    assert_eq!(af_dec.next_composited(AlphaMode::Straight).unwrap().unwrap().pixels, vec![0u8; 64]);

    // 4. All 256 alpha levels (16x16 = 1,024 B) premultiplied parity against premultiply_channel.
    let mut ramp = Vec::with_capacity(256 * 4);
    for a in 0u8..=255 {
        ramp.extend_from_slice(&[a.wrapping_mul(3), a.wrapping_mul(7).wrapping_add(1), 255 - a, a]);
    }
    let ramp_vp8l = encode_flat_vp8l_chunk(16, 16, &ramp);
    let ramp_webp = wrap_riff(&[
        (b"VP8X", &make_vp8x((1 << 4) | (1 << 1), 16, 16)),
        (b"ANIM", &[0, 0, 0, 0, 0, 0]),
        (
            b"ANMF",
            &make_anmf(AnmfSpec {
                x: 0,
                y: 0,
                w: 16,
                h: 16,
                dur: 16,
                blend_none: true,
                dispose_bg: false,
                vp8l: &ramp_vp8l,
            }),
        ),
    ]);
    assert_anim_parity(&ramp_webp, None, 1024);
    let mut r_dec = AnimDecoder::new(&ramp_webp, limits).unwrap();
    let r_pre = r_dec.next_composited(AlphaMode::Premultiplied).unwrap().unwrap();
    for (src, got) in ramp.chunks_exact(4).zip(r_pre.pixels.chunks_exact(4)) {
        let a = src[3];
        assert_eq!(
            got,
            &[
                premultiply_channel(src[0], a),
                premultiply_channel(src[1], a),
                premultiply_channel(src[2], a),
                a,
            ]
        );
    }
}
