//! Parity and boundary tests for register-resident VP8L multi-group tile decoding, LZ77
//! back-references, and bulk `PixelSink::copy_cached`.

use alloc::vec;
use alloc::vec::Vec;

use super::stream::{FAST_TAIL_BYTES, plane_code_to_distance, read_copy_value};
use super::{
    BitReader, HuffmanGroup, NUM_LENGTH_CODES, NUM_LITERAL_CODES, PixelSink, StreamHeader,
    decode_image_stream, decode_payload_rgba, decode_payload_rgba_into, hash_rgba, meta_group,
};
use crate::error::{ByteBudget, DecodeLimits, WebpError};

const CL_ORDER: [usize; 19] = [17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
const SENTINEL: [u8; 4] = [0x5a, 0xa5, 0x3c, 0xc3];

#[derive(Default)]
struct BitWriter { bytes: Vec<u8>, buf: u64, bits: u32 }

impl BitWriter {
    fn write(&mut self, val: u32, n: u32) {
        if n == 0 { return; }
        self.buf |= u64::from(val & ((1u32 << n) - 1)) << self.bits;
        self.bits += n;
        while self.bits >= 8 { self.bytes.push(self.buf as u8); self.buf >>= 8; self.bits -= 8; }
    }
    fn sym(&mut self, c: &[(u32, u32)], s: usize) {
        assert!(c[s].1 > 0);
        self.write(c[s].0, c[s].1);
    }
    fn lit(&mut self, gc: &[(u32, u32)], cc: &[(u32, u32)], rgba: [usize; 4]) {
        self.sym(gc, rgba[1]);
        for ch in [rgba[0], rgba[2], rgba[3]] { self.sym(cc, ch); }
    }
    fn simple(&mut self, s0: u8, s1: Option<u8>) {
        self.write(1 | (u32::from(s1.is_some()) << 1) | (u32::from(s0 > 1) << 2), 3);
        self.write(u32::from(s0), if s0 > 1 { 8 } else { 1 });
        if let Some(second) = s1 { self.write(u32::from(second), 8); }
    }
    fn normal(&mut self, lengths: &[u8]) {
        self.write(30, 5); // normal (bit 0) + num_cl = 4 + 15 = 19
        for &slot in &CL_ORDER { self.write(if slot < 16 { 4 } else { 0 }, 3); }
        self.write(0, 1);
        for &len in lengths { self.write(u32::from(len.reverse_bits() >> 4), 4); }
    }
    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 { self.bytes.push((self.buf & 0xff) as u8); }
        self.bytes
    }
}

fn canonical_codes(lengths: &[u8]) -> Vec<(u32, u32)> {
    let (mut count, mut max_bits) = ([0u16; 16], 0usize);
    for &len in lengths {
        if len != 0 { count[usize::from(len)] += 1; max_bits = max_bits.max(usize::from(len)); }
    }
    let (mut next, mut code, mut out) = ([0u32; 16], 0u32, vec![(0u32, 0u32); lengths.len()]);
    for bits in 1..=max_bits { code = (code + u32::from(count[bits - 1])) << 1; next[bits] = code; }
    for (s, &len) in lengths.iter().enumerate() {
        let l = usize::from(len);
        if l != 0 {
            out[s] = (u32::from((next[l] as u16).reverse_bits() >> (16 - l)), u32::from(len));
            next[l] += 1;
        }
    }
    out
}

fn skewed_lens(size: usize, syms: &[usize]) -> Vec<u8> {
    let (mut lens, last) = (vec![0u8; size], syms.len() - 1);
    for (i, &s) in syms.iter().enumerate() {
        lens[s] = (if i == last { last } else { i + 1 }) as u8;
    }
    lens
}

fn uniform_lens(size: usize, syms: &[usize], bit_len: u8) -> Vec<u8> {
    let mut lens = vec![0u8; size];
    for &s in syms { lens[s] = bit_len; }
    lens
}

fn encode_copy(val: u32) -> (u32, u32, u32) {
    if val <= 4 { return (val - 1, 0, 0); }
    let v = val - 1;
    let eb = (31 - v.leading_zeros()) - 1;
    (2 * eb + 2 + ((v >> eb) & 1), v & ((1u32 << eb) - 1), eb)
}

fn read_group(g: &[u8], r: &[u8], b: &[u8], a: &[u8], d: &[u8]) -> HuffmanGroup {
    let mut bw = BitWriter::default();
    for lens in [g, r, b, a, d] { bw.normal(lens); }
    let raw = bw.finish();
    HuffmanGroup::read(&mut BitReader::new(&raw), g.len(), &mut ByteBudget::new(1 << 20)).unwrap()
}

fn padded(raw: &[u8], extra: usize, fill: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + extra);
    out.extend_from_slice(raw);
    out.resize(raw.len() + extra, fill);
    out
}

fn mk_hdr(cb: u32, hb: usize, mw: usize, m: Vec<[u8; 4]>, gs: Vec<HuffmanGroup>) -> StreamHeader {
    let cs = if cb > 0 { 1usize << cb } else { 0 };
    StreamHeader {
        cache_bits: cb, cache_size: cs, huffman_bits: hb, meta_w: mw, meta_img: m, groups: gs,
    }
}

fn tile_hdr(cb: u32, hb: usize, gi: u8, gs: Vec<HuffmanGroup>) -> StreamHeader {
    let meta = if hb > 0 { vec![[0, gi, 0, 255]] } else { Vec::new() };
    mk_hdr(cb, hb, usize::from(hb > 0), meta, gs)
}

fn run_vec(data: &[u8], w: u32, n: usize, h: &StreamHeader) -> Result<Vec<[u8; 4]>, WebpError> {
    let mut out = Vec::with_capacity(n);
    let hdr = mk_hdr(h.cache_bits, h.huffman_bits, h.meta_w, h.meta_img.clone(), h.groups.clone());
    decode_image_stream(&mut BitReader::new(data), w, n, hdr, &mut out, DecodeLimits::default())?;
    Ok(out)
}

fn decode_ref(
    br: &mut BitReader<'_>, w: usize, n: usize, h: &StreamHeader,
) -> Result<Vec<[u8; 4]>, WebpError> {
    let mut cache = vec![[0u8; 4]; h.cache_size];
    let (mut out, mut pos) = (Vec::with_capacity(n), 0usize);
    while pos < n {
        let gi = if h.huffman_bits == 0 { 0 } else {
            let (tx, ty) = ((pos % w) >> h.huffman_bits, (pos / w) >> h.huffman_bits);
            meta_group(h.meta_img[ty * h.meta_w + tx])
        };
        let g = h.groups.get(gi).ok_or(WebpError::InvalidBitstream)?;
        let code = u32::from(g.decode(g.green, br)?);
        if code < NUM_LITERAL_CODES {
            let r = g.decode(g.red, br)? as u8;
            let (b, a) = (g.decode(g.blue, br)? as u8, g.decode(g.alpha, br)? as u8);
            let px = [r, code as u8, b, a];
            out.push(px);
            if h.cache_bits > 0 { cache[hash_rgba(px, h.cache_bits)] = px; }
            pos += 1;
        } else if code < NUM_LITERAL_CODES + NUM_LENGTH_CODES {
            let len = read_copy_value(code - NUM_LITERAL_CODES, br)? as usize;
            let dist_sym = u32::from(g.decode(g.dist, br)?);
            let dist = plane_code_to_distance(w, read_copy_value(dist_sym, br)?);
            if dist == 0 || dist > pos || len > n - pos { return Err(WebpError::InvalidBitstream); }
            let mut src = pos - dist;
            for _ in 0..len {
                let px = out[src];
                out.push(px);
                if h.cache_bits > 0 { cache[hash_rgba(px, h.cache_bits)] = px; }
                src += 1;
            }
            pos += len;
        } else {
            let key = (code - NUM_LITERAL_CODES - NUM_LENGTH_CODES) as usize;
            out.push(*cache.get(key).ok_or(WebpError::InvalidBitstream)?);
            pos += 1;
        }
    }
    Ok(out)
}

fn assert_eq_ref(data: &[u8], w: u32, n: usize, h: &StreamHeader) {
    let lim = DecodeLimits::default();
    let (mut br_r, mut br_v, mut br_s) =
        (BitReader::new(data), BitReader::new(data), BitReader::new(data));
    let expected = decode_ref(&mut br_r, w as usize, n, h);
    let (mut vout, mut sout) = (Vec::with_capacity(n), vec![SENTINEL; n + 1]);
    let hv = mk_hdr(h.cache_bits, h.huffman_bits, h.meta_w, h.meta_img.clone(), h.groups.clone());
    let hs = mk_hdr(h.cache_bits, h.huffman_bits, h.meta_w, h.meta_img.clone(), h.groups.clone());
    let rv = decode_image_stream(&mut br_v, w, n, hv, &mut vout, lim);
    let rs = decode_image_stream(&mut br_s, w, n, hs, &mut sout[..n], lim);
    let rem = br_r.remaining_bits();
    assert_eq!((br_v.remaining_bits(), br_s.remaining_bits()), (rem, rem));
    match expected {
        Ok(exp) => {
            assert_eq!((rv, rs, sout[n]), (Ok(()), Ok(()), SENTINEL));
            assert_eq!((vout.as_slice(), &sout[..n]), (exp.as_slice(), exp.as_slice()));
        }
        Err(err) => assert_eq!((rv, rs), (Err(err), Err(err))),
    }
}

fn rng_next(s: &mut u64) -> usize { *s ^= *s << 13; *s ^= *s >> 7; *s ^= *s << 17; *s as usize }

fn pick_sym(v: &[usize], rng: &mut u64) -> usize { v[rng_next(rng) % v.len()] }

#[test]
fn multi_group_tiles_match_reference_across_bits_and_caches() {
    for val in (1u32..=4096).chain(1_048_500u32..=1_048_576) {
        let ((pref, extra, eb), mut bw) = (encode_copy(val), BitWriter::default());
        bw.write(extra, eb);
        let raw = bw.finish();
        assert_eq!(read_copy_value(pref, &mut BitReader::new(&raw)), Ok(val));
    }
    let d_lens = uniform_lens(40, &(0usize..32).collect::<Vec<_>>(), 5);
    let (d_codes, mut rng) = (canonical_codes(&d_lens), 0x9e37_79b9_7f4a_7c15u64);
    for (hb, w, h) in [(0usize, 13u32, 7u32), (2, 11, 7), (3, 19, 11), (5, 37, 34), (9, 515, 2)] {
        let (wu, hu) = (w as usize, h as usize);
        let (mw, mh, ng) = if hb == 0 { (0, 0, 1) } else {
            (wu.div_ceil(1usize << hb), hu.div_ceil(1usize << hb), if hb == 9 { 2 } else { 4 })
        };
        for cb in [0u32, 1, 7, 11] {
            let (csize, mut groups, mut plans) =
                (if cb > 0 { 1usize << cb } else { 0 }, Vec::new(), Vec::new());
            for gi in 0..ng {
                let cs = match cb {
                    0 => Vec::new(),
                    1 => vec![280usize, 281],
                    _ => vec![280usize, 281, 280 + csize / 2, 280 + csize - 1],
                };
                let lits: Vec<usize> =
                    (0..8 - cs.len()).map(|k| (gi * 17 + k * 29) & 0xff).collect();
                let mut gs = lits.clone(); gs.extend(256usize..280); gs.extend_from_slice(&cs);
                let gl = uniform_lens(280 + csize, &gs, 5);
                let chs: Vec<usize> = (0..4usize).map(|k| (gi * 31 + k * 53) & 0xff).collect();
                let cl = uniform_lens(256, &chs, 2);
                groups.push(read_group(&gl, &cl, &cl, &cl, &d_lens));
                plans.push((canonical_codes(&gl), canonical_codes(&cl), lits, chs, cs));
            }
            let meta: Vec<[u8; 4]> = (0..mw * mh).map(|i| {
                let gi = (rng_next(&mut rng) ^ i) % ng;
                [(gi >> 8) as u8, gi as u8, 0, 255]
            }).collect();
            let (npx, mut bw, mut pos) = (wu * hu, BitWriter::default(), 0usize);
            while pos < npx {
                let gi = if hb == 0 { 0 } else {
                    meta_group(meta[((pos / wu) >> hb) * mw + ((pos % wu) >> hb)])
                };
                let (pl, pick) = (&plans[gi], rng_next(&mut rng) % 10);
                if pos > 0 && pick < 5 {
                    let len = 1 + rng_next(&mut rng) % (npx - pos).min(wu * 2 + 17).min(4096);
                    let cand = match pick {
                        0 => 2u32, 1 => 1u32, 2 => pos as u32 + 120,
                        3 => (1 + rng_next(&mut rng) % pos.min(7)) as u32 + 120,
                        _ => (1 + rng_next(&mut rng) % pos) as u32 + 120,
                    };
                    let plane = if plane_code_to_distance(wu, cand) <= pos { cand } else { 2 };
                    let (lp, le, leb) = encode_copy(len as u32);
                    let (dp, de, deb) = encode_copy(plane);
                    bw.sym(&pl.0, 256 + lp as usize); bw.write(le, leb);
                    bw.sym(&d_codes, dp as usize); bw.write(de, deb);
                    pos += len;
                } else if cb > 0 && pick == 5 {
                    bw.sym(&pl.0, pick_sym(&pl.4, &mut rng));
                    pos += 1;
                } else {
                    let (r, g) = (pick_sym(&pl.3, &mut rng), pick_sym(&pl.2, &mut rng));
                    let (b, a) = (pick_sym(&pl.3, &mut rng), pick_sym(&pl.3, &mut rng));
                    bw.lit(&pl.0, &pl.1, [r, g, b, a]);
                    pos += 1;
                }
            }
            let (raw, hdr) = (bw.finish(), mk_hdr(cb, hb, mw, meta, groups));
            assert_eq_ref(&raw, w, npx, &hdr);
            assert_eq_ref(&padded(&raw, 20, 0xa5), w, npx, &hdr);
            if cb == 1 && (hb == 0 || hb == 2) {
                for drop in 0..=24usize.min(raw.len()) {
                    assert_eq_ref(&raw[..raw.len() - drop], w, npx, &hdr);
                }
            }
        }
    }
}

#[test]
fn max_bit_budget_and_tail_truncations_match_reference() {
    let gs = [10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 256, 259, 262, 270, 200, 279];
    let cs = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 150, 250];
    let ds = [0, 2, 3, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 4, 1, 39];
    let (gl, cl, dl) = (skewed_lens(280, &gs), skewed_lens(256, &cs), skewed_lens(40, &ds));
    let (gc, cc, dc) = (canonical_codes(&gl), canonical_codes(&cl), canonical_codes(&dl));
    let grp = read_group(&gl, &cl, &cl, &cl, &dl);
    assert_eq!((grp.literal_max_bits, grp.green.max_bits, grp.dist.max_bits), (60, 15, 15));
    let mut bw = BitWriter::default();
    for i in 0..24usize {
        if i > 0 && i % 5 == 0 { bw.sym(&gc, 259); bw.sym(&dc, 1); }
        else { bw.lit(&gc, &cc, [250, 200, 150, 250]); }
    }
    let raw = bw.finish();
    let hs = tile_hdr(0, 0, 0, vec![grp.clone()]);
    let meta = vec![[0, 0, 0, 255], [0, 1, 0, 255], [0, 1, 0, 255], [0, 0, 0, 255]];
    let hm = mk_hdr(0, 2, 2, meta, vec![grp.clone(), grp]);
    for drop in 0..=24usize.min(raw.len()) {
        assert_eq_ref(&raw[..raw.len() - drop], 6, 36, &hs);
        assert_eq_ref(&raw[..raw.len() - drop], 6, 36, &hm);
    }
    for pad in [0usize, FAST_TAIL_BYTES - 1, FAST_TAIL_BYTES, FAST_TAIL_BYTES + 1, 24] {
        let p = padded(&raw, pad, 0xff);
        assert_eq_ref(&p, 6, 36, &hs);
        assert_eq_ref(&p, 6, 36, &hm);
    }
    for prefix in [0usize, 1, 7] {
        let mut b58 = BitWriter::default();
        for _ in 0..prefix { b58.lit(&gc, &cc, [1, 10, 1, 1]); }
        b58.sym(&gc, 279); b58.write(0x2a5, 10); b58.sym(&dc, 39); b58.write(0x1_5a5a, 18);
        let full = padded(&b58.finish(), FAST_TAIL_BYTES + 8, 0x33);
        for len in 0..=FAST_TAIL_BYTES + 8 {
            assert_eq_ref(&full[..len], 8, 64, &hs);
            assert_eq_ref(&full[..len], 8, 64, &hm);
        }
    }
    // Valid 58-bit backref: dist_sym 39 + extra 0x3_6079 -> plane 1_007_738 -> dist 1_007_618.
    let (target, mut bv) = (246usize * 4096 + 2, BitWriter::default());
    bv.lit(&gc, &cc, [250, 200, 150, 250]);
    bv.lit(&gc, &cc, [1, 10, 1, 1]);
    for _ in 0..246 { bv.sym(&gc, 279); bv.write(1023, 10); bv.sym(&dc, 1); }
    bv.sym(&gc, 279); bv.write(0, 10); bv.sym(&dc, 39); bv.write(0x3_6079, 18);
    let vout = run_vec(&padded(&bv.finish(), 20, 0), 2048, target + 3073, &hs).unwrap();
    assert_eq!((vout[target], vout[target + 1]), ([250, 200, 150, 250], [1, 10, 1, 1]));
}

#[test]
fn backref_errors_invalid_group_and_end_to_end_payload() {
    let gl = skewed_lens(280, &[10, 256, 257]);
    let (cl, dl) = (skewed_lens(256, &[1, 2]), skewed_lens(40, &[1, 4]));
    let (gc, cc, dc) = (canonical_codes(&gl), canonical_codes(&cl), canonical_codes(&dl));
    let grp = read_group(&gl, &cl, &cl, &cl, &dl);
    let mk_case = |gsym: usize, dsym: usize, extra: Option<u32>| {
        let mut bw = BitWriter::default();
        bw.lit(&gc, &cc, [1, 10, 1, 2]); bw.sym(&gc, gsym); bw.sym(&dc, dsym);
        if let Some(e) = extra { bw.write(e, 1); }
        bw.finish()
    };
    let cases = [mk_case(256, 1, None), mk_case(256, 4, Some(1)), mk_case(257, 1, None)];
    for hb in [0usize, 2] {
        let hdr = tile_hdr(0, hb, 0, vec![grp.clone()]);
        for pad in [0usize, 20] {
            for src in &cases { assert_eq_ref(&padded(src, pad, 0), 4, 2, &hdr); }
        }
    }
    let over = read_group(&uniform_lens(281, &[280], 1), &cl, &cl, &cl, &dl);
    let bads = [
        tile_hdr(0, 2, 1, vec![grp.clone()]),
        tile_hdr(0, 0, 0, Vec::new()),
        tile_hdr(0, 0, 0, vec![over]),
    ];
    for pad in [0usize, 20] {
        let buf = vec![0u8; 4 + pad];
        for h in &bads { assert_eq!(run_vec(&buf, 4, 1, h), Err(WebpError::InvalidBitstream)); }
    }
    assert_eq!(run_vec(&[0u8; 20], 4, 0, &tile_hdr(0, 2, 0, vec![grp])), Ok(Vec::new()));

    // End-to-end 8x1 multi-group (hb = 2) VP8L payload with cb = 2 + cross-tile backref.
    let mut ep = BitWriter::default();
    ep.write((1 << 1) | (2 << 2) | (1 << 6), 11); // no transform, cb=2, meta hb=2, meta no cache
    ep.simple(0, Some(1));
    for s in [0u8, 0, 255, 0] { ep.simple(s, None); }
    ep.write(0b10, 2);
    let g0l = skewed_lens(284, &[10, 259]);
    let g0c = canonical_codes(&g0l);
    ep.normal(&g0l);
    for s in [2u8, 20, 255, 1, 99, 8, 9, 255, 1] { ep.simple(s, None); }
    for s in [10usize, 10, 259] { ep.sym(&g0c, s); }
    let eb = padded(&ep.finish(), 20, 0);
    let mut exp = [2u8, 10, 20, 255].repeat(6);
    exp.extend_from_slice(&[8u8, 99, 9, 255].repeat(2));
    let mut got_b = vec![0u8; exp.len()];
    decode_payload_rgba_into(&eb, 8, 1, DecodeLimits::default(), &mut got_b).unwrap();
    assert_eq!(decode_payload_rgba(&eb, 8, 1, DecodeLimits::default()), Ok(exp.clone()));
    assert_eq!(got_b, exp);
}

#[test]
fn copy_cached_bulk_and_cache_hit_no_reinsert() {
    for cb in [1u32, 2, 7] {
        let csize = 1usize << cb;
        for dist in 1usize..=16 {
            for len in 0usize..=36 {
                let pos = dist + 3;
                let mut rpx: Vec<[u8; 4]> = (0..pos)
                    .map(|i| [(i * 19) as u8, (i * 37) as u8, (i * 73) as u8, (i * 97) as u8])
                    .collect();
                let mut vpx = rpx.clone(); vpx.reserve(len);
                rpx.resize(pos + len, [0; 4]); rpx.push(SENTINEL);
                let mut spx = rpx.clone();
                let (mut rc, mut vc, mut sc) =
                    (vec![[0u8; 4]; csize], vec![[0u8; 4]; csize], vec![[0u8; 4]; csize]);
                let (mut src, mut dst) = (pos - dist, pos);
                while dst < pos + len {
                    let px = rpx[src];
                    rpx[dst] = px;
                    rc[hash_rgba(px, cb)] = px;
                    src += 1; dst += 1;
                }
                vpx.copy_cached(pos, dist, len, &mut vc, cb);
                spx.as_mut_slice().copy_cached(pos, dist, len, &mut sc, cb);
                assert_eq!((vpx.as_slice(), spx.as_slice()), (&rpx[..pos + len], rpx.as_slice()));
                assert_eq!(vc, rc); assert_eq!(sc, rc);
            }
        }
    }
    // RFC 9649 §3.4.1: hitting slot 1 ([0, 0, 0, 0], hash 0) must not clobber slot 0.
    assert_eq!(hash_rgba([2, 10, 20, 255], 2), 0);
    let gl = skewed_lens(284, &[10, 280, 281]);
    let grp = read_group(
        &gl, &uniform_lens(256, &[2], 1), &uniform_lens(256, &[20], 1),
        &uniform_lens(256, &[255], 1), &uniform_lens(40, &[1], 1),
    );
    let (gc, mut bw) = (canonical_codes(&gl), BitWriter::default());
    for s in [10usize, 281, 280] { bw.sym(&gc, s); }
    let raw = padded(&bw.finish(), 20, 0);
    let exp_nh = vec![[2u8, 10, 20, 255], [0; 4], [2, 10, 20, 255]];
    for hb in [0usize, 2] {
        let hdr = tile_hdr(2, hb, 0, vec![grp.clone()]);
        assert_eq_ref(&raw, 4, 3, &hdr);
        assert_eq!(run_vec(&raw, 4, 3, &hdr), Ok(exp_nh.clone()));
    }
}
