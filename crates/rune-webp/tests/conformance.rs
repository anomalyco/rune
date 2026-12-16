//! Conformance and adversarial tests for `rune-webp`.

use core::num::NonZeroU16;

use rune_webp::{
    AlphaMode, AnimDecoder, BlendOp, DecodeLimits, DisposeOp, LoopCount, WebpError, WebpKind,
    decode_info, decode_premul_rgba8, decode_premul_rgba8_into, decode_rgb8, decode_rgb8_into,
    decode_rgba8, decode_rgba8_into, premultiply_channel,
};

fn unhex(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    assert_eq!(b.len() % 2, 0);
    let mut out = Vec::with_capacity(b.len() / 2);
    for pair in b.chunks_exact(2) {
        let hi = (pair[0] as char).to_digit(16).unwrap() as u8;
        let lo = (pair[1] as char).to_digit(16).unwrap() as u8;
        out.push((hi << 4) | lo);
    }
    out
}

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

fn make_anmf(
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    dur: u32,
    blend_none: bool,
    dispose_bg: bool,
    sub_chunks: &[(&[u8; 4], &[u8])],
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(x / 2).to_le_bytes()[..3]);
    out.extend_from_slice(&(y / 2).to_le_bytes()[..3]);
    out.extend_from_slice(&(w - 1).to_le_bytes()[..3]);
    out.extend_from_slice(&(h - 1).to_le_bytes()[..3]);
    out.extend_from_slice(&dur.to_le_bytes()[..3]);
    out.push(((blend_none as u8) << 1) | (dispose_bg as u8));
    for (cc, data) in sub_chunks {
        push_chunk(&mut out, cc, data);
    }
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
        self.buf |= u64::from(val & ((1u32 << n) - 1)) << self.bits;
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

    fn write_simple_1(&mut self, sym: u8) {
        self.write_bit(true); // simple
        self.write_bit(false); // 1 symbol
        if sym <= 1 {
            self.write_bit(false);
            self.write(u32::from(sym), 1);
        } else {
            self.write_bit(true);
            self.write(u32::from(sym), 8);
        }
    }

    fn write_simple_2(&mut self, s0: u8, s1: u8) {
        self.write_bit(true); // simple
        self.write_bit(true); // 2 symbols
        if s0 <= 1 {
            self.write_bit(false);
            self.write(u32::from(s0), 1);
        } else {
            self.write_bit(true);
            self.write(u32::from(s0), 8);
        }
        self.write(u32::from(s1), 8);
    }

    /// Writes a normal prefix code with fixed `code_len = 8` for all 256 literal symbols.
    fn write_normal_flat_256(&mut self, alphabet_size: usize) {
        self.write_bit(false); // normal
        // num_code_lengths = 4 + 10 = 14 (covers slot 8 at CODE_LEN_ORDER[9])
        // Order: [17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, ...] -> 12 entries cover 8 and 16!
        // Use 1-symbol code-length code for symbol 16 (at index 8 -> num_cl = 9, bits = 5)
        // or 2-symbol: 8 (len 1, code 0) and 16 (len 1, code 1), repeating prev_len=8.
        // Wait: to keep it trivial, just emit symbol 8 = len 1 -> single symbol 8 fills all!
        // When alphabet_size == 256, `use_max_symbol = 0` emits 256 copies of 8.
        // When alphabet_size > 256, `use_max_symbol = 1, max_symbol = 256` emits 256 copies of 8!
        self.write(12 - 4, 4); // num_cl = 12 (indices 0..12, index 11 is sym 8)
        for i in 0..12 {
            self.write(if i == 11 { 1 } else { 0 }, 3);
        }
        if alphabet_size == 256 {
            self.write_bit(false);
        } else {
            self.write_bit(true);
            // length_nbits = 2 + 2 * 3 = 8; max_symbol = 2 + 254 = 256
            self.write(3, 3);
            self.write(254, 8);
        }
    }

    fn write_flat_group(&mut self, green_size: usize) {
        self.write_normal_flat_256(green_size);
        self.write_normal_flat_256(256);
        self.write_normal_flat_256(256);
        self.write_normal_flat_256(256);
        self.write_simple_1(0); // unused distance
    }

    fn write_rev_u8(&mut self, sym: u8) {
        self.write(u32::from(sym.reverse_bits()), 8);
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.bytes.push((self.buf & 0xff) as u8);
        }
        self.bytes
    }
}

fn make_vp8l_chunk(w: u32, h: u32, has_alpha: bool, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + payload.len());
    out.push(0x2f);
    let bits = (w - 1) | ((h - 1) << 14) | (u32::from(has_alpha) << 28);
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

fn encode_vp8l_solid_payload(r: u8, g: u8, b: u8, a: u8) -> Vec<u8> {
    let mut bw = BitWriter::default();
    bw.write_bit(false); // no transforms
    bw.write_bit(false); // no color cache
    bw.write_bit(false); // no meta
    bw.write_simple_1(g);
    bw.write_simple_1(r);
    bw.write_simple_1(b);
    bw.write_simple_1(a);
    bw.write_simple_1(0);
    bw.finish()
}

fn encode_vp8l_flat_rgba(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let mut bw = BitWriter::default();
    bw.write_bit(false); // no transforms
    bw.write_bit(false); // no cache
    bw.write_bit(false); // no meta
    bw.write_flat_group(280);
    for px in rgba.chunks_exact(4) {
        bw.write_rev_u8(px[1]);
        bw.write_rev_u8(px[0]);
        bw.write_rev_u8(px[2]);
        bw.write_rev_u8(px[3]);
    }
    let chunk = make_vp8l_chunk(w, h, true, &bw.finish());
    wrap_riff(&[(b"VP8L", &chunk)])
}

fn make_vp8l_flat_payload_from_rgba(rgba: &[u8]) -> Vec<u8> {
    let mut bw = BitWriter::default();
    bw.write_bit(false); // no transforms
    bw.write_bit(false); // no cache
    bw.write_bit(false); // no meta
    bw.write_flat_group(280);
    for px in rgba.chunks_exact(4) {
        bw.write_rev_u8(px[1]);
        bw.write_rev_u8(px[0]);
        bw.write_rev_u8(px[2]);
        bw.write_rev_u8(px[3]);
    }
    bw.finish()
}

fn write_subimage_single(bw: &mut BitWriter, r: u8, g: u8, b: u8, a: u8) {
    bw.write_bit(false); // no cache
    bw.write_simple_1(g);
    bw.write_simple_1(r);
    bw.write_simple_1(b);
    bw.write_simple_1(a);
    bw.write_simple_1(0);
}

fn write_subimage_flat(bw: &mut BitWriter, rgba: &[u8]) {
    bw.write_bit(false); // no cache
    bw.write_flat_group(280);
    for px in rgba.chunks_exact(4) {
        bw.write_rev_u8(px[1]);
        bw.write_rev_u8(px[0]);
        bw.write_rev_u8(px[2]);
        bw.write_rev_u8(px[3]);
    }
}

#[path = "conformance/regressions.rs"]
mod regressions;
#[path = "conformance/vectors.rs"]
mod vectors;
use vectors::*;

#[test]
fn real_libwebp_lossless_vectors_are_bit_exact() {
    let limits = DecodeLimits::default();

    // 33x29 textured (predictor + transforms + LZ77 + cache)
    let mut expected_tex = Vec::with_capacity(33 * 29 * 4);
    for y in 0..29usize {
        for x in 0..33usize {
            let v = ((x * 37) ^ (y * 53) ^ ((x * y) * 11)) & 255;
            let r = if (x / 4 + y / 4) % 2 == 0 { v } else { 255 - v } as u8;
            let g = ((x * 7 + y * 13) + (v >> 2)) as u8;
            let b = (x * 11).wrapping_sub(y * 5) as u8;
            expected_tex.extend_from_slice(&[r, g, b, 255]);
        }
    }
    let tex_bytes = unhex(VEC_VP8L_TEX);
    let dec = decode_rgba8(&tex_bytes, limits).unwrap();
    assert_eq!(dec.info.dimensions(), (33, 29));
    assert_eq!(dec.info.kind, WebpKind::Lossless);
    assert_eq!(dec.pixels, expected_tex);

    // 17x5 2-color (1-bit bundling)
    let mut exp2 = Vec::new();
    for y in 0..5usize {
        for x in 0..17usize {
            exp2.extend_from_slice(if (x + y) % 2 == 0 { &[10, 20, 30, 255] } else { &[240, 200, 50, 128] });
        }
    }
    let pal2_bytes = unhex(VEC_VP8L_PAL2);
    let d2 = decode_rgba8(&pal2_bytes, limits).unwrap();
    assert!(d2.info.has_alpha);
    assert_eq!(d2.pixels, exp2);

    // Premultiplied + `_into` + RGB8 entrypoints on pal2
    let p2 = decode_premul_rgba8(&pal2_bytes, limits).unwrap();
    for (s, p) in d2.pixels.chunks_exact(4).zip(p2.pixels.chunks_exact(4)) {
        assert_eq!(p[3], s[3]);
        assert_eq!(p[0], premultiply_channel(s[0], s[3]));
        assert_eq!(p[1], premultiply_channel(s[1], s[3]));
        assert_eq!(p[2], premultiply_channel(s[2], s[3]));
    }
    let mut into = vec![0u8; exp2.len()];
    decode_premul_rgba8_into(&pal2_bytes, &mut into, limits).unwrap();
    assert_eq!(into, p2.pixels);
    let rgb = decode_rgb8(&pal2_bytes, limits).unwrap();
    assert_eq!(rgb.pixels.len(), 17 * 5 * 3);
    assert_eq!(&rgb.pixels[..3], &[10, 20, 30]);

    // 13x5 4-color (2-bit bundling); libwebp defaults to `-exact 0` which zeroes RGB at alpha=0.
    let pal4 = [[10, 20, 30, 255], [200, 10, 50, 200], [30, 220, 40, 100], [0, 0, 0, 0]];
    let mut exp4 = Vec::new();
    for y in 0..5usize {
        for x in 0..13usize {
            exp4.extend_from_slice(&pal4[(x * 3 + y) % 4]);
        }
    }
    assert_eq!(decode_rgba8(&unhex(VEC_VP8L_PAL4), limits).unwrap().pixels, exp4);

    // 11x5 12-color (4-bit bundling)
    let mut exp12 = Vec::new();
    for y in 0..5usize {
        for x in 0..11usize {
            let i = (x + y * 5) % 12;
            let px = if i == 0 { [0, 0, 0, 0] } else { [(i * 21) as u8, (255 - i * 19) as u8, (i * 37 + 13) as u8, (i * 23) as u8] };
            exp12.extend_from_slice(&px);
        }
    }
    assert_eq!(decode_rgba8(&unhex(VEC_VP8L_PAL12), limits).unwrap().pixels, exp12);
}

#[test]
fn real_libwebp_lossy_vp8_and_alpha_match_reference() {
    let limits = DecodeLimits::default();

    let cases: &[(&str, &str, u32, u32)] = &[
        ("vp8_solid", VEC_VP8_SOLID, 16, 16),
        ("vp8_grad_odd", VEC_VP8_GRAD_ODD, 17, 13),
        ("vp8_tex", VEC_VP8_TEX, 33, 29),
        ("vp8_tex_hiq", VEC_VP8_TEX_HIQ, 16, 16),
    ];
    for &(name, hex, w, h) in cases {
        let bytes = unhex(hex);
        let info = decode_info(&bytes, limits).unwrap();
        assert_eq!(info.dimensions(), (w, h), "{name}");
        assert_eq!(info.kind, WebpKind::Lossy, "{name}");
        assert!(!info.has_alpha, "{name}");
        assert!(!info.is_animated, "{name}");
        assert_eq!(info.num_frames, 1, "{name}");

        let rgba = decode_rgba8(&bytes, limits).unwrap();
        assert_eq!(rgba.pixels.len(), (w * h * 4) as usize);
        assert!(rgba.pixels.chunks_exact(4).all(|p| p[3] == 255));

        let mut rgb = vec![0u8; (w * h * 3) as usize];
        decode_rgb8_into(&bytes, &mut rgb, limits).unwrap();
        for (p4, p3) in rgba.pixels.chunks_exact(4).zip(rgb.chunks_exact(3)) {
            assert_eq!(&p4[..3], p3);
        }
    }

    // Solid [40, 180, 90, 255] stays close across all 256 pixels.
    let solid = decode_rgba8(&unhex(VEC_VP8_SOLID), limits).unwrap();
    for px in solid.pixels.chunks_exact(4) {
        assert!((px[0] as i32 - 40).abs() <= 4, "px={px:?}");
        assert!((px[1] as i32 - 180).abs() <= 4, "px={px:?}");
        assert!((px[2] as i32 - 90).abs() <= 4, "px={px:?}");
        assert_eq!(px[3], 255);
    }

    // VP8X + ALPH + VP8: exact lossless alpha channel from libwebp!
    let va_bytes = unhex(VEC_VP8_ALPHA);
    let va = decode_rgba8(&va_bytes, limits).unwrap();
    assert_eq!(va.info.kind, WebpKind::Extended);
    assert!(va.info.has_alpha);
    assert_eq!(va.info.dimensions(), (16, 16));
    for y in 0..16usize {
        for x in 0..16usize {
            let px = &va.pixels[(y * 16 + x) * 4..][..4];
            let exp_a = (x * 16 + y) as u8;
            assert_eq!(px[3], exp_a, "alpha mismatch at ({x},{y})");
            if exp_a > 16 {
                assert!((px[0] as i32 - (x * 16) as i32).abs() <= 28, "r at ({x},{y}): {px:?}");
                assert!((px[2] as i32 - (y * 16) as i32).abs() <= 28, "b at ({x},{y}): {px:?}");
            }
        }
    }

    // Compare `vp8_grad_odd` against reference corners & monotonicity.
    let grad = decode_rgba8(&unhex(VEC_VP8_GRAD_ODD), limits).unwrap();
    let tl = &grad.pixels[0..4];
    let tr = &grad.pixels[16 * 4..16 * 4 + 4];
    let bl = &grad.pixels[12 * 17 * 4..12 * 17 * 4 + 4];
    assert!(tr[0] > tl[0] + 150, "tl={tl:?} tr={tr:?}");
    assert!(bl[1] > tl[1] + 150, "tl={tl:?} bl={bl:?}");

    // Bit-exact comparison against ffmpeg's decoded RFC 6386 `yuv420p` reference planes
    // (converted to RGBA8 with limited-range BT.601). Avoids libswscale's odd-width chroma shift.
    let yuv_to_rgba = |w: usize, h: usize, yuv: &[u8]| -> Vec<u8> {
        let uw = w.div_ceil(2);
        let uh = h.div_ceil(2);
        let (yp, rest) = yuv.split_at(w * h);
        let (up, vp) = rest.split_at(uw * uh);
        let mut out = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                let luma = (i32::from(yp[y * w + x]) - 16) * 19077;
                let u = i32::from(up[(y >> 1) * uw + (x >> 1)]) - 128;
                let v = i32::from(vp[(y >> 1) * uw + (x >> 1)]) - 128;
                out.push(((luma + 26149 * v + 8192) >> 14).clamp(0, 255) as u8);
                out.push(((luma - 6419 * u - 13320 * v + 8192) >> 14).clamp(0, 255) as u8);
                out.push(((luma + 33050 * u + 8192) >> 14).clamp(0, 255) as u8);
                out.push(255);
            }
        }
        out
    };
    for &(name, vhex, yhex, w, h) in &[
        ("vp8_solid", VEC_VP8_SOLID, REF_YUV_SOLID, 16usize, 16usize),
        ("vp8_grad_odd", VEC_VP8_GRAD_ODD, REF_YUV_GRAD_ODD, 17, 13),
        ("vp8_tex", VEC_VP8_TEX, REF_YUV_TEX, 33, 29),
        ("vp8_tex_hiq", VEC_VP8_TEX_HIQ, REF_YUV_TEX_HIQ, 16, 16),
    ] {
        let got = decode_rgba8(&unhex(vhex), limits).unwrap().pixels;
        let exp = yuv_to_rgba(w, h, &unhex(yhex));
        assert_eq!(got, exp, "{name} must match ffmpeg yuv420p reference bit-for-bit");
    }
}

#[test]
fn vp8l_simple_unsorted_two_symbol_and_all_14_predictors() {
    let limits = DecodeLimits::default();
    // Simple 2-symbol with s0 = 200 > s1 = 10: bit 0 -> 200, bit 1 -> 10 (NOT sorted!).
    let mut bw = BitWriter::default();
    bw.write_bit(false);
    bw.write_bit(false);
    bw.write_bit(false);
    bw.write_simple_2(200, 10); // green
    bw.write_simple_1(5);
    bw.write_simple_1(6);
    bw.write_simple_1(255);
    bw.write_simple_1(0);
    bw.write_bit(false); // px 0 -> 200
    bw.write_bit(true); // px 1 -> 10
    let webp = wrap_riff(&[(b"VP8L", &make_vp8l_chunk(2, 1, false, &bw.finish()))]);
    let dec = decode_rgba8(&webp, limits).unwrap();
    assert_eq!(dec.pixels, [5, 200, 6, 255, 5, 10, 6, 255]);

    // Test every predictor mode 0..=13 on a 2x2 image where residuals are chosen directly.
    // (0,0)=[10,20,30,255], (1,0)=[10,20,30,255] (same as L), (0,1)=[20,20,40,255].
    // For (1,1): L=[20,20,40,255], T=[10,20,30,255], TL=[10,20,30,255], TR=wraps to (0,1)=L!
    // Wait: use 3x2 so (1,1) has distinct L, T, TL, TR and (2,1) wraps TR to (0,1)!
    let expected_11 = |mode: u8, l: [u8; 4], t: [u8; 4], tl: [u8; 4], tr: [u8; 4]| -> [u8; 4] {
        let avg2 = |a: [u8; 4], b: [u8; 4]| -> [u8; 4] {
            core::array::from_fn(|i| ((u16::from(a[i]) + u16::from(b[i])) >> 1) as u8)
        };
        match mode {
            0 => [0, 0, 0, 255],
            1 => l,
            2 => t,
            3 => tr,
            4 => tl,
            5 => avg2(avg2(l, tr), t),
            6 => avg2(l, tl),
            7 => avg2(l, t),
            8 => avg2(tl, t),
            9 => avg2(t, tr),
            10 => avg2(avg2(l, tl), avg2(t, tr)),
            11 => {
                let mut diff = 0i32;
                for i in 0..4 {
                    diff += (i32::from(t[i]) - i32::from(tl[i])).abs()
                        - (i32::from(l[i]) - i32::from(tl[i])).abs();
                }
                if diff < 0 { l } else { t }
            }
            12 => core::array::from_fn(|i| (i32::from(l[i]) + i32::from(t[i]) - i32::from(tl[i])).clamp(0, 255) as u8),
            13 => {
                let a = avg2(l, t);
                core::array::from_fn(|i| {
                    let ca = i32::from(a[i]);
                    let cb = i32::from(tl[i]);
                    (ca + (ca - cb) / 2).clamp(0, 255) as u8
                })
            }
            _ => unreachable!(),
        }
    };
    let tl = [11u8, 21, 31, 255];
    let t = [10u8, 20, 30, 255]; // avg2(l,t) - tl = -1 for mode 13 truncation test!
    let tr = [45u8, 55, 65, 250];
    let l = [10u8, 20, 30, 255];
    for mode in 0..=13u8 {
        let mut bw = BitWriter::default();
        bw.write_bit(true); // transform
        bw.write(0, 2); // Predictor
        bw.write(0, 3); // size_bits = 2 -> 1x1 block for 3x2
        write_subimage_single(&mut bw, 0, mode, 0, 255);
        bw.write_bit(false); // end transforms
        bw.write_bit(false); // no cache
        bw.write_bit(false); // no meta
        bw.write_flat_group(280);
        let sub = |a: [u8; 4], b: [u8; 4]| -> [u8; 4] { core::array::from_fn(|i| a[i].wrapping_sub(b[i])) };
        let res = [
            sub(tl, [0, 0, 0, 255]),
            sub(t, tl),
            sub(tr, t),
            sub(l, tl),
            [1, 2, 3, 0], // residual at (1,1)
            [0, 0, 0, 0], // residual at (2,1) (tests TR wrap to l!)
        ];
        for px in res {
            bw.write_rev_u8(px[1]);
            bw.write_rev_u8(px[0]);
            bw.write_rev_u8(px[2]);
            bw.write_rev_u8(px[3]);
        }
        let webp = wrap_riff(&[(b"VP8L", &make_vp8l_chunk(3, 2, true, &bw.finish()))]);
        let dec = decode_rgba8(&webp, limits).unwrap();
        let p11 = expected_11(mode, l, t, tl, tr);
        let exp11: [u8; 4] = [p11[0].wrapping_add(1), p11[1].wrapping_add(2), p11[2].wrapping_add(3), p11[3]];
        let exp21 = expected_11(mode, exp11, tr, t, l);
        assert_eq!(&dec.pixels[16..20], &exp11, "mode {mode} (1,1)");
        assert_eq!(&dec.pixels[20..24], &exp21, "mode {mode} (2,1)");
    }

    // Mode 11 select tie-break (RFC 9649 Section 3.5.1): pL == pT -> picks T (top).
    let mut bw = BitWriter::default();
    bw.write_bit(true);
    bw.write(0, 2);
    bw.write(0, 3);
    write_subimage_single(&mut bw, 0, 11, 0, 255);
    bw.write_bit(false);
    bw.write_bit(false);
    bw.write_bit(false);
    bw.write_flat_group(280);
    // (0,0)=[50,50,50,255], (1,0)=[60,50,50,255] (|T-TL|=10), (0,1)=[40,50,50,255] (|L-TL|=10)
    for px in [[50u8, 50, 50, 0], [10, 0, 0, 0], [246, 0, 0, 0], [0, 0, 0, 0]] {
        bw.write_rev_u8(px[1]);
        bw.write_rev_u8(px[0]);
        bw.write_rev_u8(px[2]);
        bw.write_rev_u8(px[3]);
    }
    let dec = decode_rgba8(&wrap_riff(&[(b"VP8L", &make_vp8l_chunk(2, 2, false, &bw.finish()))]), limits).unwrap();
    assert_eq!(&dec.pixels[12..16], &[60, 50, 50, 255]);
}

#[test]
fn vp8l_cross_color_subtract_green_palette_oob_cache_lz77_and_meta() {
    let limits = DecodeLimits::default();

    // 1. CrossColor (negative i8 multipliers + updated red) + SubtractGreen combined
    // cte: blue=g_to_r (-16), green=g_to_b (32), red=r_to_b (16)
    let mut bw_full = BitWriter::default();
    bw_full.write_bit(true);
    bw_full.write(1, 2);
    bw_full.write(0, 3);
    write_subimage_single(&mut bw_full, 16u8, 32u8, (-16i8) as u8, 255);
    bw_full.write_bit(true);
    bw_full.write(2, 2);
    bw_full.write_bit(false);
    bw_full.write_bit(false); // no cache
    bw_full.write_bit(false); // no meta
    bw_full.write_simple_1(20);
    bw_full.write_simple_1(10);
    bw_full.write_simple_1(30);
    bw_full.write_simple_1(255);
    bw_full.write_simple_1(0);
    let dec = decode_rgba8(&wrap_riff(&[(b"VP8L", &make_vp8l_chunk(1, 1, false, &bw_full.finish()))]), limits).unwrap();
    // Inverse SubtractGreen: r=30, g=20, b=50.
    // Inverse CrossColor: g=20; r += (-16*20)>>5 = -10 -> 20; b += (32*20)>>5 = 20 -> 70;
    // b += (16*updated_r=20)>>5 = 10 -> 80!
    assert_eq!(dec.pixels, [20, 20, 80, 255]);

    // 2. ColorIndexing 3-entry palette (2-bit bundling) with out-of-range index 3 -> [0,0,0,0]
    let mut bw = BitWriter::default();
    bw.write_bit(true);
    bw.write(3, 2); // ColorIndexing
    bw.write(2, 8); // table_size = 3
    // Delta-coded: [10,20,30,255], [+5,+5,+5,0], [+5,+5,+5,0]
    write_subimage_flat(&mut bw, &[10, 20, 30, 255, 5, 5, 5, 0, 5, 5, 5, 0]);
    bw.write_bit(false);
    bw.write_bit(false); // no cache
    bw.write_bit(false); // no meta
    // 4 pixels packed into 1 green byte: idx 0, 1, 2, 3 -> 0 | (1<<2) | (2<<4) | (3<<6) = 0b11_10_01_00 = 228
    bw.write_simple_1(228);
    bw.write_simple_1(0);
    bw.write_simple_1(0);
    bw.write_simple_1(255);
    bw.write_simple_1(0);
    let dec = decode_rgba8(&wrap_riff(&[(b"VP8L", &make_vp8l_chunk(4, 1, true, &bw.finish()))]), limits).unwrap();
    assert_eq!(dec.pixels, [10, 20, 30, 255, 15, 25, 35, 255, 20, 30, 40, 255, 0, 0, 0, 0]);

    // 3. Meta-prefix entropy image (8x1, huffman_bits=2 -> 2 tiles: group 0 = red, group 1 = blue)
    let mut bw = BitWriter::default();
    bw.write_bit(false); // no transforms
    bw.write_bit(false); // no cache
    bw.write_bit(true); // use_meta
    bw.write(0, 3); // huffman_bits = 2 -> meta 2x1
    write_subimage_flat(&mut bw, &[0, 0, 0, 255, 0, 1, 0, 255]); // group 0, group 1
    // Group 0: red
    bw.write_simple_1(0);
    bw.write_simple_1(255);
    bw.write_simple_1(0);
    bw.write_simple_1(255);
    bw.write_simple_1(0);
    // Group 1: blue
    bw.write_simple_1(0);
    bw.write_simple_1(0);
    bw.write_simple_1(255);
    bw.write_simple_1(255);
    bw.write_simple_1(0);
    let dec = decode_rgba8(&wrap_riff(&[(b"VP8L", &make_vp8l_chunk(8, 1, false, &bw.finish()))]), limits).unwrap();
    for x in 0..8 {
        let exp = if x < 4 { [255, 0, 0, 255] } else { [0, 0, 255, 255] };
        assert_eq!(&dec.pixels[x * 4..x * 4 + 4], &exp);
    }

    // 4. Color cache (cache_bits = 1) + LZ77 2D distance map (overlapping RLE + above copy)
    // 2x2 image: px0 = [10,20,30,255] (literal, cached), px1 = cache hit, px2..3 = backref len=2, dist=above (plane_code=1 -> dist_sym=0).
    let argb0: u32 = (255 << 24) | (10 << 16) | (20 << 8) | 30;
    let key0 = (argb0.wrapping_mul(0x1e35_a7bd) >> 31) as usize;
    let cache_sym = 280 + key0;
    // Build normal green tree with 3 symbols: 20 (len 1, code 0), len2_sym (len 2, code 10), cache_sym (len 2, code 11).
    let mut bw = BitWriter::default();
    bw.write_bit(false); // no transforms
    bw.write_bit(true); // use_color_cache
    bw.write(1, 4); // cache_bits = 1 (green alphabet = 282)
    bw.write_bit(false); // no meta
    bw.write_bit(false); // normal green tree
    // Code-length alphabet: 0(len 1, code 0), 1(len 2, code 10), 2(len 3, code 110), 18(len 3, code 111)
    // Order: [17, 18, 0, 1, 2, ...] -> num_cl = 5 (bits = 1)
    bw.write(1, 4);
    bw.write(0, 3); // 17
    bw.write(3, 3); // 18 -> 111 (rev 111)
    bw.write(1, 3); // 0  -> 0   (rev 0)
    bw.write(2, 3); // 1  -> 10  (rev 01)
    bw.write(3, 3); // 2  -> 110 (rev 011)
    bw.write_bit(false); // no max_symbol
    // 20 zeros: 18 + (20-11=9)
    bw.write(0b111, 3);
    bw.write(9, 7);
    // sym 20 = len 1
    bw.write(0b01, 2);
    // 236 zeros (21..257): 128 zeros (18+117) + 108 zeros (18+97)
    bw.write(0b111, 3);
    bw.write(117, 7);
    bw.write(0b111, 3);
    bw.write(97, 7);
    // sym 257 = len 2
    bw.write(0b011, 3);
    // zeros between 258 and cache_sym
    let gap = cache_sym - 258;
    bw.write(0b111, 3);
    bw.write((gap - 11) as u32, 7);
    // cache_sym = len 2
    bw.write(0b011, 3);
    // trailing zeros to 282
    for _ in (cache_sym + 1)..282 {
        bw.write(0, 1);
    }
    bw.write_simple_1(10); // red
    bw.write_simple_1(30); // blue
    bw.write_simple_1(255); // alpha
    bw.write_simple_1(0); // dist_sym 0 -> plane_code 1 -> (0,1) above
    // Stream: sym 20 (0), cache_sym (11), len2_sym (10 rev 01)
    bw.write(0, 1);
    bw.write(0b11, 2);
    bw.write(0b01, 2);
    let dec = decode_rgba8(&wrap_riff(&[(b"VP8L", &make_vp8l_chunk(2, 2, false, &bw.finish()))]), limits).unwrap();
    assert_eq!(dec.pixels, [10, 20, 30, 255].repeat(4));
}

#[test]
fn vp8x_alph_all_filters_and_metadata_odd_padding() {
    let limits = DecodeLimits::default();
    let solid_vp8 = unhex(VEC_VP8_SOLID);
    // Extract raw VP8 chunk payload from simple RIFF wrapper
    let vp8_len = u32::from_le_bytes(solid_vp8[16..20].try_into().unwrap()) as usize;
    let vp8_payload = &solid_vp8[20..20 + vp8_len];

    // 16x16 alpha plane with gradient + edges
    let mut alpha = vec![0u8; 256];
    for y in 0..16usize {
        for x in 0..16usize {
            alpha[y * 16 + x] = ((x * 13 + y * 29 + 7) & 255) as u8;
        }
    }

    for filter in 0..=3u8 {
        let mut filtered = vec![0u8; 256];
        for y in 0..16usize {
            for x in 0..16usize {
                let pred = match filter {
                    0 => 0,
                    1 => if x == 0 { if y == 0 { 0 } else { alpha[(y - 1) * 16] } } else { alpha[y * 16 + x - 1] },
                    2 => if y == 0 { if x == 0 { 0 } else { alpha[x - 1] } } else { alpha[(y - 1) * 16 + x] },
                    3 => {
                        if x == 0 && y == 0 { 0 }
                        else if y == 0 { alpha[x - 1] }
                        else if x == 0 { alpha[(y - 1) * 16] }
                        else {
                            (i32::from(alpha[y * 16 + x - 1])
                                + i32::from(alpha[(y - 1) * 16 + x])
                                - i32::from(alpha[(y - 1) * 16 + x - 1]))
                            .clamp(0, 255) as u8
                        }
                    }
                    _ => unreachable!(),
                };
                filtered[y * 16 + x] = alpha[y * 16 + x].wrapping_sub(pred);
            }
        }
        // Test both raw (method=0) and VP8L (method=1)
        for method in 0..=1u8 {
            let mut alph = vec![method | (filter << 2)];
            if method == 0 {
                alph.extend_from_slice(&filtered);
            } else {
                let rgba: Vec<u8> = filtered.iter().flat_map(|&g| [0, g, 0, 255]).collect();
                alph.extend_from_slice(&make_vp8l_flat_payload_from_rgba(&rgba));
            }
            let vp8x = make_vp8x((1 << 5) | (1 << 4) | (1 << 3), 16, 16);
            let icc = b"ICC_ODD"; // 7 bytes (odd!)
            let exif = b"II*\x00\x08\x00\x00\x00\x01"; // 9 bytes (odd!)
            let webp = wrap_riff(&[
                (b"VP8X", &vp8x),
                (b"ICCP", icc),
                (b"JUNK", b"abc"), // unknown odd chunk
                (b"ALPH", &alph),
                (b"VP8 ", vp8_payload),
                (b"EXIF", exif),
            ]);
            let dec = decode_rgba8(&webp, limits).unwrap();
            assert_eq!(dec.info.icc_profile.as_deref(), Some(icc.as_slice()));
            assert_eq!(dec.info.exif.as_deref(), Some(exif.as_slice()));
            let got_alpha: Vec<u8> = dec.pixels.chunks_exact(4).map(|p| p[3]).collect();
            assert_eq!(got_alpha, alpha, "filter={filter} method={method}");

            let mut buf = vec![0u8; 256 * 4];
            let info_into = decode_rgba8_into(&webp, &mut buf, limits).unwrap();
            assert!(info_into.icc_profile.is_none());
            assert!(info_into.exif.is_none());
        }
    }

    // VP8X without ICC/EXIF flags ignores stray metadata chunks.
    let vp8x = make_vp8x(0, 16, 16);
    let webp = wrap_riff(&[(b"VP8X", &vp8x), (b"ICCP", b"abc"), (b"VP8 ", vp8_payload), (b"EXIF", b"xyz")]);
    let info = decode_info(&webp, limits).unwrap();
    assert!(info.icc_profile.is_none());
    assert!(info.exif.is_none());
}

#[test]
fn anim_streaming_blend_dispose_and_alph_vp8_frame() {
    let limits = DecodeLimits::default();
    // 4x4 canvas, wire BGRA = [10, 20, 30, 255] -> RGBA [30, 20, 10, 255], loop_count = 3.
    let vp8x = make_vp8x((1 << 4) | (1 << 1), 4, 4);
    let anim = [10u8, 20, 30, 255, 3, 0];
    // Frame 0: 4x4 solid red [200, 0, 0, 255], offset (0,0), dur=100, blend=None, dispose=None.
    let f0_vp8l = make_vp8l_chunk(4, 4, true, &encode_vp8l_solid_payload(200, 0, 0, 255));
    let f0 = make_anmf(0, 0, 4, 4, 100, true, false, &[(b"VP8L", &f0_vp8l)]);
    // Frame 1: 2x2 semi-transparent blue [0, 0, 200, 128], offset (2,2), dur=250, blend=Alpha, dispose=Background.
    let f1_vp8l = make_vp8l_chunk(2, 2, true, &encode_vp8l_solid_payload(0, 0, 200, 128));
    let f1 = make_anmf(2, 2, 2, 2, 250, false, true, &[(b"VP8L", &f1_vp8l)]);
    // Frame 2: 2x2 overwrite green [0, 255, 0, 100], offset (0,0), dur=50, blend=None, dispose=None.
    let f2_vp8l = make_vp8l_chunk(2, 2, true, &encode_vp8l_solid_payload(0, 255, 0, 100));
    let f2 = make_anmf(0, 0, 2, 2, 50, true, false, &[(b"VP8L", &f2_vp8l)]);

    let webp = wrap_riff(&[(b"VP8X", &vp8x), (b"ANIM", &anim), (b"ANMF", &f0), (b"ANMF", &f1), (b"ANMF", &f2)]);
    let info = decode_info(&webp, limits).unwrap();
    assert!(info.is_animated);
    assert_eq!(info.num_frames, 3);
    assert_eq!(info.loop_count, LoopCount::Times(NonZeroU16::new(3).unwrap()));
    assert_eq!(info.background_color, [30, 20, 10, 255]);

    // Still decode returns frame 0.
    assert_eq!(decode_rgba8(&webp, limits).unwrap().pixels, [200, 0, 0, 255].repeat(16));

    // Raw sub-frame iteration.
    let mut raw_dec = AnimDecoder::new(&webp, limits).unwrap();
    let rf0 = raw_dec.next_frame().unwrap().unwrap();
    let rf1 = raw_dec.next_frame().unwrap().unwrap();
    let rf2 = raw_dec.next_frame().unwrap().unwrap();
    assert!(raw_dec.next_frame().is_none());
    assert_eq!((rf0.info.duration_ms, rf0.info.blend, rf0.info.dispose), (100, BlendOp::None, DisposeOp::None));
    assert_eq!((rf1.info.x, rf1.info.y, rf1.info.blend, rf1.info.dispose), (2, 2, BlendOp::Alpha, DisposeOp::Background));
    assert_eq!(rf2.pixels.len(), 16);

    // Composited iteration with background override to transparent black [0,0,0,0].
    let mut comp = AnimDecoder::new(&webp, limits).unwrap();
    comp.set_background_color([0, 0, 0, 0]);
    let cf0 = comp.next_composited(AlphaMode::Straight).unwrap().unwrap();
    assert_eq!(cf0.pixels, [200, 0, 0, 255].repeat(16));
    let cf1 = comp.next_composited(AlphaMode::Straight).unwrap().unwrap();
    // (0,0) untouched red; (2,2) blended [0,0,200,128] over [200,0,0,255] -> ~[100,0,100,255].
    assert_eq!(&cf1.pixels[0..4], &[200, 0, 0, 255]);
    let bpx = &cf1.pixels[(2 * 4 + 2) * 4..][..4];
    assert_eq!(bpx[3], 255);
    assert!((bpx[0] as i32 - 100).abs() <= 1 && (bpx[2] as i32 - 100).abs() <= 1, "bpx={bpx:?}");
    let cf2 = comp.next_composited(AlphaMode::Premultiplied).unwrap().unwrap();
    // (2,2) was disposed to [0,0,0,0]; (3,0) still red [200,0,0,255]; (0,0) green overwritten & premul.
    assert_eq!(&cf2.pixels[(2 * 4 + 2) * 4..][..4], &[0, 0, 0, 0]);
    assert_eq!(&cf2.pixels[3 * 4..3 * 4 + 4], &[200, 0, 0, 255]);
    assert_eq!(&cf2.pixels[0..4], &[0, premultiply_channel(255, 100), 0, 100]);
    assert!(comp.next_composited(AlphaMode::Straight).is_none());

    // Forever loop count (0) + ALPH + VP8 inside ANMF.
    let solid_vp8 = unhex(VEC_VP8_SOLID);
    let vp8_len = u32::from_le_bytes(solid_vp8[16..20].try_into().unwrap()) as usize;
    let vp8_payload = &solid_vp8[20..20 + vp8_len];
    let mut alph = vec![0u8]; // raw, none
    alph.extend(core::iter::repeat_n(77u8, 256));
    let anmf = make_anmf(0, 0, 16, 16, 40, true, false, &[(b"ALPH", &alph), (b"VP8 ", vp8_payload)]);
    let webp_forever = wrap_riff(&[
        (b"VP8X", &make_vp8x((1 << 4) | (1 << 1), 16, 16)),
        (b"ANIM", &[0, 0, 0, 0, 0, 0]),
        (b"ANMF", &anmf),
    ]);
    let mut ad = AnimDecoder::new(&webp_forever, limits).unwrap();
    assert_eq!(ad.info().loop_count, LoopCount::Forever);
    let fr = ad.next_frame().unwrap().unwrap();
    assert!(fr.pixels.chunks_exact(4).all(|p| p[3] == 77));
}

#[test]
fn adversarial_and_limits_reject_without_panicking() {
    let lim = DecodeLimits::default();
    assert_eq!(decode_info(&[], lim), Err(WebpError::UnexpectedEof));
    assert_eq!(decode_info(b"NOPE0000WEBP", lim), Err(WebpError::InvalidSignature));
    assert_eq!(decode_info(b"RIFF\x04\x00\x00\x00NOPE", lim), Err(WebpError::InvalidSignature));
    assert_eq!(decode_info(b"RIFF\x02\x00\x00\x00WEBP", lim), Err(WebpError::InvalidChunk));
    assert_eq!(decode_info(b"RIFF\xff\x00\x00\x00WEBP", lim), Err(WebpError::UnexpectedEof));
    assert_eq!(decode_info(&wrap_riff(&[]), lim), Err(WebpError::MissingData));
    assert_eq!(decode_info(&wrap_riff(&[(b"XXXX", b"1234")]), lim), Err(WebpError::InvalidChunk));
    assert_eq!(decode_info(&wrap_riff(&[(b"VP8X", &[0; 9])]), lim), Err(WebpError::InvalidHeader));

    // Oversubscribed VP8L prefix tree (cl_table: 3 symbols of length 1).
    let mut bw = BitWriter::default();
    bw.write_bit(false); // no transforms
    bw.write_bit(false); // no cache
    bw.write_bit(false); // no meta
    bw.write_bit(false); // normal
    bw.write(0, 4); // num_cl = 4
    bw.write(1, 3);
    bw.write(1, 3);
    bw.write(1, 3);
    bw.write(0, 3);
    let over = wrap_riff(&[(b"VP8L", &make_vp8l_chunk(1, 1, false, &bw.finish()))]);
    assert_eq!(decode_rgba8(&over, lim), Err(WebpError::InvalidHuffmanTable));

    // Incomplete VP8L prefix tree (cl_table: 2 symbols of length 2).
    let mut bw = BitWriter::default();
    bw.write_bit(false);
    bw.write_bit(false);
    bw.write_bit(false);
    bw.write_bit(false);
    bw.write(0, 4);
    bw.write(2, 3);
    bw.write(2, 3);
    bw.write(0, 3);
    bw.write(0, 3);
    assert_eq!(
        decode_rgba8(&wrap_riff(&[(b"VP8L", &make_vp8l_chunk(1, 1, false, &bw.finish()))]), lim),
        Err(WebpError::InvalidHuffmanTable)
    );

    // Invalid VP8L signature, version, duplicate transform, cache_bits = 12, bad predictor 14, OOB LZ77.
    assert_eq!(decode_info(&wrap_riff(&[(b"VP8L", &[0x00, 0, 0, 0, 0])]), lim), Err(WebpError::InvalidHeader));
    assert_eq!(decode_info(&wrap_riff(&[(b"VP8L", &[0x2f, 0, 0, 0, 0x20])]), lim), Err(WebpError::UnsupportedFormat));
    let mut bw = BitWriter::default();
    bw.write_bit(true);
    bw.write(2, 2);
    bw.write_bit(true);
    bw.write(2, 2); // duplicate SubtractGreen
    assert_eq!(
        decode_rgba8(&wrap_riff(&[(b"VP8L", &make_vp8l_chunk(1, 1, false, &bw.finish()))]), lim),
        Err(WebpError::InvalidBitstream)
    );
    let mut bw = BitWriter::default();
    bw.write_bit(false);
    bw.write_bit(true);
    bw.write(12, 4); // cache_bits > 11
    assert_eq!(
        decode_rgba8(&wrap_riff(&[(b"VP8L", &make_vp8l_chunk(1, 1, false, &bw.finish()))]), lim),
        Err(WebpError::InvalidBitstream)
    );
    let mut bw = BitWriter::default();
    bw.write_bit(true);
    bw.write(0, 2);
    bw.write(0, 3);
    write_subimage_single(&mut bw, 0, 14, 0, 255); // mode 14 invalid
    bw.write_bit(false);
    bw.write_bit(false);
    bw.write_bit(false);
    bw.write_simple_1(0);
    bw.write_simple_1(0);
    bw.write_simple_1(0);
    bw.write_simple_1(255);
    bw.write_simple_1(0);
    assert_eq!(
        decode_rgba8(&wrap_riff(&[(b"VP8L", &make_vp8l_chunk(2, 2, false, &bw.finish()))]), lim),
        Err(WebpError::InvalidBitstream)
    );

    // Out-of-bounds ANMF rect (normal & widened u24*2).
    let f_bad = make_anmf(4, 0, 2, 2, 10, true, false, &[]);
    let anim_oob = wrap_riff(&[
        (b"VP8X", &make_vp8x(1 << 1, 4, 4)),
        (b"ANIM", &[0; 6]),
        (b"ANMF", &f_bad),
    ]);
    assert_eq!(decode_info(&anim_oob, lim), Err(WebpError::InvalidAnimation));

    let mut f_huge = [0u8; 16];
    f_huge[0..3].copy_from_slice(&[0xff, 0xff, 0xff]); // x = 0x1ff_fffe
    let anim_huge = wrap_riff(&[
        (b"VP8X", &make_vp8x(1 << 1, 4, 4)),
        (b"ANIM", &[0; 6]),
        (b"ANMF", &f_huge),
    ]);
    assert_eq!(decode_info(&anim_huge, lim), Err(WebpError::InvalidAnimation));

    // VP8 interframe, bad start code, zero dimensions, truncated partition.
    let mut vp8_inter = [0u8; 16];
    vp8_inter[0] = 1; // interframe
    assert_eq!(decode_info(&wrap_riff(&[(b"VP8 ", &vp8_inter)]), lim), Err(WebpError::UnsupportedFormat));
    let mut vp8_bad = [0u8; 16];
    vp8_bad[0] = (2 << 5) | (1 << 4);
    vp8_bad[3..6].copy_from_slice(&[0x9d, 0x01, 0x00]);
    assert_eq!(decode_info(&wrap_riff(&[(b"VP8 ", &vp8_bad)]), lim), Err(WebpError::InvalidHeader));
    let mut vp8_zero = [0u8; 16];
    vp8_zero[0] = (2 << 5) | (1 << 4);
    vp8_zero[3..6].copy_from_slice(&[0x9d, 0x01, 0x2a]);
    assert_eq!(decode_info(&wrap_riff(&[(b"VP8 ", &vp8_zero)]), lim), Err(WebpError::InvalidDimensions));

    // Limits bombs: dimensions, pixels, bytes, chunks, buffer length.
    let bomb = wrap_riff(&[(b"VP8L", &make_vp8l_chunk(16_384, 16_384, true, &encode_vp8l_solid_payload(0, 0, 0, 0)))]);
    assert!(matches!(decode_info(&bomb, lim), Err(WebpError::PixelsExceeded { .. })));
    assert!(matches!(
        decode_info(&bomb, DecodeLimits::new(100, 100, u64::MAX, usize::MAX)),
        Err(WebpError::DimensionsExceeded { width: 16_384, height: 16_384 })
    ));
    let small = encode_vp8l_flat_rgba(4, 4, &[0u8; 64]);
    assert!(matches!(
        decode_rgba8(&small, DecodeLimits::new(16, 16, 256, 32)),
        Err(WebpError::MemoryLimitExceeded { .. })
    ));
    let mut short_buf = [0u8; 12];
    assert!(matches!(
        decode_rgba8_into(&small, &mut short_buf, lim),
        Err(WebpError::InvalidBufferLength { expected: 64, actual: 12 })
    ));
    assert!(AnimDecoder::new(&small, lim).is_err());

    // Meta-prefix group bomb: 2x1 meta image requests group 65535 on a 64 KiB budget.
    let mut bw = BitWriter::default();
    bw.write_bit(false);
    bw.write_bit(false);
    bw.write_bit(true);
    bw.write(0, 3);
    write_subimage_single(&mut bw, 0xff, 0xff, 0, 255); // group_idx = 65535
    let meta_bomb = wrap_riff(&[(b"VP8L", &make_vp8l_chunk(4, 4, false, &bw.finish()))]);
    assert!(matches!(
        decode_rgba8(&meta_bomb, DecodeLimits::new(64, 64, 4096, 65_536)),
        Err(WebpError::MemoryLimitExceeded { .. })
    ));

    // Extra container / ALPH / VP8L edge checks.
    assert_eq!(decode_info(&wrap_riff(&[(b"VP8X", &make_vp8x(0, 100_000, 100_000))]), DecodeLimits::unlimited()), Err(WebpError::InvalidDimensions));
    let small_vp8l = make_vp8l_chunk(1, 1, false, &encode_vp8l_solid_payload(1, 2, 3, 255));
    assert_eq!(decode_info(&wrap_riff(&[(b"VP8X", &make_vp8x(0, 2, 1)), (b"VP8L", &small_vp8l)]), lim), Err(WebpError::InvalidDimensions));
    assert_eq!(decode_info(&wrap_riff(&[(b"VP8X", &make_vp8x(1 << 4, 1, 1)), (b"ALPH", &[0, 255]), (b"VP8L", &small_vp8l)]), lim), Err(WebpError::InvalidChunk));
    let solid_vp8 = unhex(VEC_VP8_SOLID);
    let vp8_len = u32::from_le_bytes(solid_vp8[16..20].try_into().unwrap()) as usize;
    let vp8_payload = &solid_vp8[20..20 + vp8_len];
    assert_eq!(decode_rgba8(&wrap_riff(&[(b"VP8X", &make_vp8x(1 << 4, 16, 16)), (b"ALPH", &[]), (b"VP8 ", vp8_payload)]), lim), Err(WebpError::UnexpectedEof));
    assert_eq!(decode_rgba8(&wrap_riff(&[(b"VP8X", &make_vp8x(1 << 4, 16, 16)), (b"ALPH", &[2; 257]), (b"VP8 ", vp8_payload)]), lim), Err(WebpError::UnsupportedFormat));
    assert_eq!(decode_rgba8(&wrap_riff(&[(b"VP8X", &make_vp8x(1 << 4, 16, 16)), (b"ALPH", &[0; 10]), (b"VP8 ", vp8_payload)]), lim), Err(WebpError::UnexpectedEof));
    assert!(matches!(decode_info(&wrap_riff(&[(b"VP8X", &make_vp8x(0, 1, 1)), (b"JUNK", b"aa"), (b"JUNK", b"aa"), (b"VP8L", &small_vp8l)]), DecodeLimits::default().with_max_chunks(2)), Err(WebpError::TooManyChunks { .. })));

    // Truncated inner VP8L payload (with matching RIFF & chunk sizes) and VP8 payload.
    let vp8l_tex = unhex(VEC_VP8L_TEX);
    let vp8l_len = u32::from_le_bytes(vp8l_tex[16..20].try_into().unwrap()) as usize;
    let vp8l_pay = &vp8l_tex[20..20 + vp8l_len];
    for cut in [0, 4, 5, 10, 50, vp8l_pay.len() / 2] {
        assert!(decode_rgba8(&wrap_riff(&[(b"VP8L", &vp8l_pay[..cut])]), lim).is_err());
    }
    let vp8_tex = unhex(VEC_VP8_TEX);
    let vp8t_len = u32::from_le_bytes(vp8_tex[16..20].try_into().unwrap()) as usize;
    let vp8t_pay = &vp8_tex[20..20 + vp8t_len];
    for cut in 0..vp8t_pay.len() {
        let _res = decode_rgba8(&wrap_riff(&[(b"VP8 ", &vp8t_pay[..cut])]), lim);
    }

    // Truncation sweep on real VP8 & VP8L vectors (must never panic).
    for hex in [VEC_VP8_TEX, VEC_VP8L_TEX, VEC_VP8_ALPHA] {
        let full = unhex(hex);
        for cut in 0..full.len() {
            assert!(decode_rgba8(&full[..cut], lim).is_err());
        }
    }
}