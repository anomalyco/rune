//! End-to-end conformance and adversarial tests for `rune-jpeg`.

use std::fs;
use std::path::Path;

use rune_jpeg::{
    AdobeTransform, ColorSpace, DecodeLimits, DecodeOptions, DensityUnit, Encoding, JpegError,
    UpsampleFilter, decode_info, decode_raw, decode_raw_into, decode_raw_with_options, decode_rgb8,
    decode_rgb8_into, decode_rgb8_with_options, decode_rgba8, decode_rgba8_into,
    decode_rgba8_with_options,
};

const ZIGZAG: [usize; 64] = [
     0,  1,  8, 16,  9,  2,  3, 10,
    17, 24, 32, 25, 18, 11,  4,  5,
    12, 19, 26, 33, 40, 48, 41, 34,
    27, 20, 13,  6,  7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36,
    29, 22, 15, 23, 30, 37, 44, 51,
    58, 59, 52, 45, 38, 31, 39, 46,
    53, 60, 61, 54, 47, 55, 62, 63,
];

/// Invalid 257-symbol count array used to verify rejection of oversized DHT segments.
const OVERFLOW_AC_BITS: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 255, 2, 0, 0, 0, 0, 0, 0, 0];
fn uniform_ac_vals() -> Vec<u8> {
    (0u8..=255).collect()
}
const AC_256_BITS: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 255, 1, 0, 0, 0, 0, 0, 0, 0];
// Uniform 12-symbol DC table (categories 0..=11, 4-bit codes 0000..1011).
const DC_12_BITS: [u8; 16] = [0, 0, 0, 12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
const DC_12_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

fn push_seg(out: &mut Vec<u8>, marker: u8, payload: &[u8]) {
    let len = u16::try_from(payload.len() + 2).expect("segment fits u16");
    out.push(0xFF);
    out.push(marker);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(payload);
}

fn push_dqt8(out: &mut Vec<u8>, id: u8, q_natural: &[u8; 64]) {
    let mut p = Vec::with_capacity(65);
    p.push(id);
    for &zi in &ZIGZAG {
        p.push(q_natural[zi]);
    }
    push_seg(out, 0xDB, &p);
}

fn push_dqt16(out: &mut Vec<u8>, id: u8, q_natural: &[u16; 64]) {
    let mut p = Vec::with_capacity(129);
    p.push(0x10 | id);
    for &zi in &ZIGZAG {
        p.extend_from_slice(&q_natural[zi].to_be_bytes());
    }
    push_seg(out, 0xDB, &p);
}

fn push_dht(out: &mut Vec<u8>, class_id: u8, bits: &[u8; 16], vals: &[u8]) {
    let mut p = Vec::with_capacity(17 + vals.len());
    p.push(class_id);
    p.extend_from_slice(bits);
    p.extend_from_slice(vals);
    push_seg(out, 0xC4, &p);
}

fn push_sof(out: &mut Vec<u8>, marker: u8, w: u16, h: u16, comps: &[(u8, u8, u8, u8)]) {
    let mut p = Vec::with_capacity(6 + comps.len() * 3);
    p.push(8);
    p.extend_from_slice(&h.to_be_bytes());
    p.extend_from_slice(&w.to_be_bytes());
    p.push(comps.len() as u8);
    for &(id, hs, vs, qt) in comps {
        p.push(id);
        p.push((hs << 4) | vs);
        p.push(qt);
    }
    push_seg(out, marker, &p);
}

fn push_sos(
    out: &mut Vec<u8>,
    comps: &[(u8, u8)],
    ss: u8,
    se: u8,
    ah: u8,
    al: u8,
) {
    let mut p = Vec::with_capacity(4 + comps.len() * 2);
    p.push(comps.len() as u8);
    for &(cs, td_ta) in comps {
        p.push(cs);
        p.push(td_ta);
    }
    p.push(ss);
    p.push(se);
    p.push((ah << 4) | al);
    push_seg(out, 0xDA, &p);
}

fn push_dri(out: &mut Vec<u8>, interval: u16) {
    push_seg(out, 0xDD, &interval.to_be_bytes());
}

fn push_app0_jfif(out: &mut Vec<u8>, units: u8, xd: u16, yd: u16) {
    let mut p = b"JFIF\0".to_vec();
    p.extend_from_slice(&[1, 2, units]);
    p.extend_from_slice(&xd.to_be_bytes());
    p.extend_from_slice(&yd.to_be_bytes());
    p.extend_from_slice(&[0, 0]);
    push_seg(out, 0xE0, &p);
}

fn push_app14_adobe(out: &mut Vec<u8>, transform: u8) {
    let mut p = b"Adobe".to_vec();
    p.extend_from_slice(&[0, 100, 0, 0, 0, 0, transform]);
    push_seg(out, 0xEE, &p);
}

struct BitWriter {
    buf: Vec<u8>,
    acc: u64,
    bits: u32,
}

impl BitWriter {
    fn new() -> Self {
        Self { buf: Vec::new(), acc: 0, bits: 0 }
    }

    fn put(&mut self, val: u32, n: u32) {
        if n == 0 {
            return;
        }
        self.acc = (self.acc << n) | u64::from(val & ((1u32 << n) - 1));
        self.bits += n;
        while self.bits >= 8 {
            self.bits -= 8;
            let b = ((self.acc >> self.bits) & 0xFF) as u8;
            self.buf.push(b);
            if b == 0xFF {
                self.buf.push(0x00);
            }
        }
        self.acc &= (1u64 << self.bits) - 1;
    }

    fn flush_ones(&mut self) {
        if self.bits > 0 {
            let pad = 8 - self.bits;
            self.put((1u32 << pad) - 1, pad);
        }
    }

    fn push_marker_raw(&mut self, marker: u8) {
        self.flush_ones();
        self.buf.push(0xFF);
        self.buf.push(marker);
    }

    fn put_ac256(&mut self, sym: u8) {
        if sym < 255 {
            self.put(u32::from(sym), 8);
        } else {
            // Code `0b1111_1111_0` (9 bits).
            self.put(0x1FE, 9);
        }
    }

    fn put_dc12(&mut self, cat: u8) {
        self.put(u32::from(cat), 4);
    }

    fn put_dc_diff(&mut self, diff: i32) {
        let (cat, bits) = cat_bits(diff);
        self.put_dc12(cat as u8);
        self.put(bits, cat);
    }

    fn put_seq_block(&mut self, block_nat: &[i16; 64], prev_dc: &mut i32) {
        let dc = i32::from(block_nat[0]);
        self.put_dc_diff(dc - *prev_dc);
        *prev_dc = dc;
        let mut run = 0u8;
        for &zi in &ZIGZAG[1..] {
            let v = i32::from(block_nat[zi]);
            if v == 0 {
                run += 1;
                continue;
            }
            while run >= 16 {
                self.put_ac256(0xF0);
                run -= 16;
            }
            let (cat, bits) = cat_bits(v);
            self.put_ac256((run << 4) | (cat as u8));
            self.put(bits, cat);
            run = 0;
        }
        if run > 0 {
            self.put_ac256(0x00);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        self.flush_ones();
        self.buf
    }
}

fn cat_bits(v: i32) -> (u32, u32) {
    if v == 0 {
        return (0, 0);
    }
    let abs = v.unsigned_abs();
    let cat = 32 - abs.leading_zeros();
    let bits = if v > 0 { abs } else { ((1u32 << cat) - 1) - abs };
    (cat, bits)
}

/// Converts a constant 8-bit sample `s` to a quantized DC coefficient assuming `Q[0] = 1`.
fn dc_for_sample(s: u8) -> i16 {
    (i16::from(s) - 128) * 8
}

fn make_dc_block(s: u8) -> [i16; 64] {
    let mut b = [0i16; 64];
    b[0] = dc_for_sample(s);
    b
}

/// Builds a baseline or extended sequential JPEG from per-component padded block grids.
fn build_seq_jpeg(
    sof_marker: u8,
    w: u16,
    h: u16,
    comps: &[(u8, u8, u8, u8)],
    q1: u8,
    blocks: &[Vec<[i16; 64]>],
    interleaved: bool,
    dri: u16,
    extra_prefix: &[u8],
) -> Vec<u8> {
    let mut out = vec![0xFF, 0xD8];
    out.extend_from_slice(extra_prefix);
    push_dqt8(&mut out, 0, &[q1; 64]);
    push_sof(&mut out, sof_marker, w, h, comps);
    push_dht(&mut out, 0x00, &DC_12_BITS, &DC_12_VALS);
    push_dht(&mut out, 0x10, &AC_256_BITS, &uniform_ac_vals());
    if dri > 0 {
        push_dri(&mut out, dri);
    }

    let max_h = comps.iter().map(|c| usize::from(c.1)).max().unwrap();
    let max_v = comps.iter().map(|c| usize::from(c.2)).max().unwrap();
    let mcus_x = usize::from(w).div_ceil(max_h * 8);
    let mcus_y = usize::from(h).div_ceil(max_v * 8);

    if interleaved {
        let scan_comps: Vec<(u8, u8)> = comps.iter().map(|c| (c.0, 0x00)).collect();
        push_sos(&mut out, &scan_comps, 0, 63, 0, 0);
        let mut bw = BitWriter::new();
        let mut preds = vec![0i32; comps.len()];
        let total = mcus_x * mcus_y;
        let mut seen = 0usize;
        let mut rst = 0u8;
        for my in 0..mcus_y {
            for mx in 0..mcus_x {
                for (ci, &(_, hs, vs, _)) in comps.iter().enumerate() {
                    let (h_i, v_i) = (usize::from(hs), usize::from(vs));
                    let pbx = mcus_x * h_i;
                    for vy in 0..v_i {
                        for hx in 0..h_i {
                            bw.put_seq_block(&blocks[ci][(my * v_i + vy) * pbx + mx * h_i + hx], &mut preds[ci]);
                        }
                    }
                }
                seen += 1;
                if dri > 0 && seen < total && seen % usize::from(dri) == 0 {
                    bw.push_marker_raw(0xD0 | (rst & 7));
                    rst = rst.wrapping_add(1);
                    preds.fill(0);
                }
            }
        }
        out.extend_from_slice(&bw.finish());
    } else {
        for (ci, &(id, hs, vs, _)) in comps.iter().enumerate() {
            push_sos(&mut out, &[(id, 0x00)], 0, 63, 0, 0);
            let mut bw = BitWriter::new();
            let mut pred = 0i32;
            let (h_i, v_i) = (usize::from(hs), usize::from(vs));
            let pbx = mcus_x * h_i;
            let cw = (usize::from(w) * h_i).div_ceil(max_h);
            let ch = (usize::from(h) * v_i).div_ceil(max_v);
            let (bx_n, by_n) = (cw.div_ceil(8), ch.div_ceil(8));
            for by in 0..by_n {
                for bx in 0..bx_n {
                    bw.put_seq_block(&blocks[ci][by * pbx + bx], &mut pred);
                }
            }
            out.extend_from_slice(&bw.finish());
        }
    }
    out.extend_from_slice(&[0xFF, 0xD9]);
    out
}

fn inject_after_soi(jpg: &[u8], marker: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = jpg[..2].to_vec();
    push_seg(&mut out, marker, payload);
    out.extend_from_slice(&jpg[2..]);
    out
}

#[test]
fn decode_repo_fixture_proof_jpg() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("examples")
        .join("web-hello")
        .join("assets")
        .join("proof.jpg");
    let bytes = fs::read(&path).expect("read proof.jpg");
    let info = decode_info(&bytes, DecodeLimits::default()).expect("decode_info proof.jpg");
    assert_eq!((info.width, info.height), (12, 6));
    assert_eq!(info.num_components, 3);
    assert_eq!(info.color_space, ColorSpace::YCbCr);
    assert_eq!(info.encoding, Encoding::Baseline);
    assert_eq!(info.precision, 8);
    assert_eq!(info.rgba8_byte_len(), Some(12 * 6 * 4));
    assert_eq!(info.rgb8_byte_len(), Some(12 * 6 * 3));
    assert_eq!(info.raw_byte_len(), Some(12 * 6 * 3));
    assert!(info.jfif.is_some());

    let rgba = decode_rgba8(&bytes, DecodeLimits::default()).expect("rgba proof.jpg");
    let rgb = decode_rgb8(&bytes, DecodeLimits::default()).expect("rgb proof.jpg");
    let raw = decode_raw(&bytes, DecodeLimits::default()).expect("raw proof.jpg");
    assert_eq!(rgba.pixels.len(), 12 * 6 * 4);
    assert_eq!(rgb.pixels.len(), 12 * 6 * 3);
    assert_eq!(raw.pixels.len(), 12 * 6 * 3);
    for (p4, p3) in rgba.pixels.chunks_exact(4).zip(rgb.pixels.chunks_exact(3)) {
        assert_eq!(&p4[..3], p3);
        assert_eq!(p4[3], 255);
    }

    let mut into_rgba = vec![0u8; 12 * 6 * 4];
    let mut into_rgb = vec![0u8; 12 * 6 * 3];
    let mut into_raw = vec![0u8; 12 * 6 * 3];
    decode_rgba8_into(&bytes, DecodeLimits::default(), &mut into_rgba).unwrap();
    decode_rgb8_into(&bytes, DecodeLimits::default(), &mut into_rgb).unwrap();
    decode_raw_into(&bytes, DecodeLimits::default(), &mut into_raw).unwrap();
    assert_eq!(into_rgba, rgba.pixels);
    assert_eq!(into_rgb, rgb.pixels);
    assert_eq!(into_raw, raw.pixels);
}

#[test]
fn baseline_subsampling_modes_and_upsample_filters() {
    let mut jfif = Vec::new();
    push_app0_jfif(&mut jfif, 1, 72, 72);

    // Grayscale 1x1.
    let gray = build_seq_jpeg(0xC0, 8, 8, &[(1, 1, 1, 0)], 1, &[vec![make_dc_block(200)]], true, 0, &jfif);
    let dg = decode_raw(&gray, DecodeLimits::default()).unwrap();
    assert_eq!(dg.info.color_space, ColorSpace::Gray);
    assert!(dg.pixels.iter().all(|&v| v == 200));
    let dg4 = decode_rgba8(&gray, DecodeLimits::default()).unwrap();
    assert!(dg4.pixels.chunks_exact(4).all(|p| p == [200, 200, 200, 255]));

    // 4:2:2 (32x8): Cr block 0 = 100, block 1 = 200 -> boundary at x=15/16.
    let cr_pair = vec![make_dc_block(100), make_dc_block(200)];
    let cb_pair = vec![make_dc_block(128); 2];
    let jpg422 = build_seq_jpeg(
        0xC0, 32, 8, &[(1, 2, 1, 0), (2, 1, 1, 0), (3, 1, 1, 0)], 1,
        &[vec![make_dc_block(128); 4], cb_pair.clone(), cr_pair.clone()], true, 0, &jfif,
    );
    let near_opts = DecodeOptions::new(DecodeLimits::default()).with_upsample(UpsampleFilter::Nearest);
    let near = decode_raw_with_options(&jpg422, near_opts).unwrap();
    let tri = decode_raw(&jpg422, DecodeLimits::default()).unwrap();
    assert_eq!((near.pixels[15 * 3 + 2], near.pixels[16 * 3 + 2]), (100, 200));
    // Libjpeg h2v1_fancy_upsample: (3*100 + 200 + 2) >> 2 = 125, (3*200 + 100 + 1) >> 2 = 175.
    assert_eq!((tri.pixels[15 * 3 + 2], tri.pixels[16 * 3 + 2]), (125, 175));

    // 4:4:0 (8x32) crossing MCU row boundary at y=15/16.
    let jpg440 = build_seq_jpeg(
        0xC0, 8, 32, &[(1, 1, 2, 0), (2, 1, 1, 0), (3, 1, 1, 0)], 1,
        &[vec![make_dc_block(128); 4], cb_pair.clone(), cr_pair.clone()], true, 0, &jfif,
    );
    let tri440 = decode_raw(&jpg440, DecodeLimits::default()).unwrap();
    assert_eq!((tri440.pixels[(15 * 8) * 3 + 2], tri440.pixels[(16 * 8) * 3 + 2]), (125, 175));

    // 4:2:0 (16x32) crossing MCU row boundary at y=15/16 (rolling 2-strip seam blending).
    let jpg420 = build_seq_jpeg(
        0xC0, 16, 32, &[(1, 2, 2, 0), (2, 1, 1, 0), (3, 1, 1, 0)], 1,
        &[vec![make_dc_block(128); 8], cb_pair, cr_pair], true, 0, &jfif,
    );
    let tri420 = decode_raw(&jpg420, DecodeLimits::default()).unwrap();
    assert_eq!((tri420.pixels[(15 * 16) * 3 + 2], tri420.pixels[(16 * 16) * 3 + 2]), (125, 175));
}

#[test]
fn general_sampling_factors_and_odd_dimensions() {
    // 4:1:1 (32x8): Y=4x1, Cb=1x1, Cr=1x1 (sum = 6 <= 10).
    let jpg411 = build_seq_jpeg(
        0xC0,
        32,
        8,
        &[(1, 4, 1, 0), (2, 1, 1, 0), (3, 1, 1, 0)],
        1,
        &[vec![make_dc_block(180); 4], vec![make_dc_block(128)], vec![make_dc_block(128)]],
        true,
        0,
        &[],
    );
    let d411 = decode_rgb8(&jpg411, DecodeLimits::default()).unwrap();
    assert!(d411.pixels.iter().all(|&v| v == 180));

    // Non-dividing sampling factors 3:2 (24x16): Y=3x2, Cb=2x1, Cr=2x1 (non-interleaved since 6+2+2=10).
    let jpg32 = build_seq_jpeg(
        0xC0,
        19,
        11,
        &[(1, 3, 2, 0), (2, 2, 1, 0), (3, 2, 1, 0)],
        1,
        &[vec![make_dc_block(90); 6], vec![make_dc_block(128); 2], vec![make_dc_block(128); 2]],
        false,
        0,
        &[],
    );
    let d32_tri = decode_rgba8(&jpg32, DecodeLimits::default()).unwrap();
    let d32_near = decode_rgba8_with_options(
        &jpg32,
        DecodeOptions::new(DecodeLimits::default()).with_upsample(UpsampleFilter::Nearest),
    )
    .unwrap();
    assert_eq!(d32_tri.pixels.len(), 19 * 11 * 4);
    assert!(d32_tri.pixels.chunks_exact(4).all(|p| p == [90, 90, 90, 255]));
    assert_eq!(d32_tri.pixels, d32_near.pixels);

    // Odd dimensions (1x1, 7x13, 17x19, 33x15) in 4:4:4 and 4:2:0.
    for &(w, h) in &[(1u16, 1u16), (7, 13), (17, 19), (33, 15)] {
        let mx = usize::from(w).div_ceil(16);
        let my = usize::from(h).div_ceil(16);
        let jpg = build_seq_jpeg(
            0xC0,
            w,
            h,
            &[(1, 2, 2, 0), (2, 1, 1, 0), (3, 1, 1, 0)],
            1,
            &[vec![make_dc_block(140); mx * my * 4], vec![make_dc_block(128); mx * my], vec![make_dc_block(128); mx * my]],
            true,
            0,
            &[],
        );
        let dec = decode_rgb8_with_options(&jpg, DecodeOptions::new(DecodeLimits::default())).unwrap();
        assert_eq!((dec.info.width, dec.info.height), (u32::from(w), u32::from(h)));
        assert_eq!(dec.pixels.len(), usize::from(w) * usize::from(h) * 3);
        assert!(dec.pixels.iter().all(|&v| v == 140));
    }

    // 1x1 baseline 4:4:4 succeeds with exact 4-byte budget (zero scratch heap allocations).
    let j1 = build_seq_jpeg(
        0xC0,
        1,
        1,
        &[(1, 1, 1, 0), (2, 1, 1, 0), (3, 1, 1, 0)],
        1,
        &[vec![make_dc_block(77)], vec![make_dc_block(128)], vec![make_dc_block(128)]],
        true,
        0,
        &[],
    );
    let tight = DecodeLimits::new(1, 1, 1, 4);
    assert_eq!(decode_rgba8(&j1, tight).unwrap().pixels, vec![77, 77, 77, 255]);
    assert!(matches!(
        decode_rgba8(&j1, DecodeLimits::new(1, 1, 1, 3)),
        Err(JpegError::MemoryLimitExceeded { needed: Some(4), max: 3 })
    ));
}

#[test]
fn extended_sequential_16bit_dqt_and_16bit_huffman_and_restarts() {
    // 16-bit DQT with Q[0] = 300, DC = 0 -> 128; Q[0] = 256, DC = -1 -> -32 + 128 = 96.
    let mut out = vec![0xFF, 0xD8, 0xFF, 0xFF]; // repeated fill bytes
    push_seg(&mut out, 0xFE, b"hello comment");
    push_seg(&mut out, 0xE7, b"unknown app7");
    let mut q16 = [1u16; 64];
    q16[0] = 256;
    push_dqt16(&mut out, 0, &q16);
    push_sof(&mut out, 0xC1, 8, 8, &[(1, 1, 1, 0)]);
    // DC table with a 16-bit code for symbol 1 (`0xFFFE`), exercising `decode_slow`.
    // 15 codes of lengths 1..=15 (`0`, `10`, ..., `111111111111110`), then length 16 (`1111111111111110`).
    let bits = [1u8; 16]; // sym 1 gets 16-bit code 0xFFFE (exercises decode_slow + 0xFF 0x00 stuffing)
    let vals = [0u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 1];
    push_dht(&mut out, 0x00, &bits, &vals);
    push_dht(&mut out, 0x10, &AC_256_BITS, &uniform_ac_vals());
    push_sos(&mut out, &[(1, 0x00)], 0, 63, 0, 0);
    let mut bw = BitWriter::new();
    bw.put(0xFFFE, 16); // sym 1 (16-bit code, with 0xFF stuffing!)
    bw.put(0, 1); // diff = -1
    bw.put_ac256(0x00); // EOB
    out.extend_from_slice(&bw.finish());
    push_seg(&mut out, 0xDC, &[0x00, 0x08]); // matching DNL skipped when height > 0
    out.extend_from_slice(&[0xFF, 0xD9]);
    let dec = decode_raw(&out, DecodeLimits::default()).unwrap();
    assert_eq!(dec.info.encoding, Encoding::ExtendedSequential);
    assert!(dec.pixels.iter().all(|&v| v == 96));

    // Restart markers cycling RST0..RST7 and wrapping back to RST0 (10 MCUs, DRI=1).
    let mut blocks = Vec::new();
    for i in 0..10u8 {
        blocks.push(make_dc_block(40 + i * 20));
    }
    let j_rst = build_seq_jpeg(0xC0, 80, 8, &[(1, 1, 1, 0)], 1, &blocks_wrap(blocks), true, 1, &[]);
    let d_rst = decode_raw(&j_rst, DecodeLimits::default()).unwrap();
    assert_eq!(d_rst.info.restart_interval, 1);
    for i in 0..10usize {
        assert_eq!(d_rst.pixels[i * 8], 40 + (i as u8) * 20);
    }

    // Wrong restart marker returns InvalidRestartMarker.
    let mut bad_rst = j_rst.clone();
    let pos = bad_rst.windows(2).position(|w| w == [0xFF, 0xD0]).unwrap();
    bad_rst[pos + 1] = 0xD2;
    assert_eq!(
        decode_raw(&bad_rst, DecodeLimits::default()).unwrap_err(),
        JpegError::InvalidRestartMarker { expected: 0xD0, found: Some(0xD2) }
    );
}

fn blocks_wrap(v: Vec<[i16; 64]>) -> Vec<Vec<[i16; 64]>> {
    vec![v]
}

#[test]
fn progressive_sof2_dc_ac_refinement_and_eobn_and_odd_420() {
    // 17x17 4:2:0 progressive JPEG:
    // - Y has 4x4 padded MCU blocks (2x2 MCUs), but only 3x3 actual blocks in non-interleaved AC scans!
    // - Cb/Cr have 2x2 actual blocks.
    // We encode Y block (0,0) with target DCT coeffs:
    //   DC = -40 (so Al=1 -> dc>>1 = -20, refine bit 0 = 0; wait use -41 -> dc>>1 = -21, refine bit 0 = 1 -> -42 + 1 = -41!)
    //   AC[ZIGZAG[1]] = +37 (Al=1 -> +18, refine bit = 1 -> +37)
    //   AC[ZIGZAG[2]] = -19 (Al=1 -> -9 (sign-mag), refine bit = 1 -> -19)
    //   AC[ZIGZAG[3]] = -1  (newly nonzero during AC refine scan!)
    //   AC[ZIGZAG[5]] = +1  (newly nonzero during AC refine scan!)
    // And Y block (1,0) uses AC refine EOBn run (`EOB1` covering blocks (1,0) and (2,0)) while
    // refining its already-nonzero AC[ZIGZAG[1]] = +20 -> +21!
    let mut target_y00 = [0i16; 64];
    target_y00[0] = -41;
    target_y00[ZIGZAG[1]] = 37;
    target_y00[ZIGZAG[2]] = -19;
    target_y00[ZIGZAG[3]] = -1;
    target_y00[ZIGZAG[5]] = 1;

    let mut target_y10 = [0i16; 64];
    target_y10[0] = 63; // Al=1 -> 31, refine bit = 1 -> 63
    target_y10[ZIGZAG[1]] = 21; // Al=1 -> 10, refine bit = 1 -> 21

    // Build progressive bitstream.
    let mut prog = vec![0xFF, 0xD8];
    push_dqt8(&mut prog, 0, &[1u8; 64]);
    push_sof(&mut prog, 0xC2, 17, 17, &[(1, 2, 2, 0), (2, 1, 1, 0), (3, 1, 1, 0)]);
    push_dht(&mut prog, 0x00, &DC_12_BITS, &DC_12_VALS);
    push_dht(&mut prog, 0x10, &AC_256_BITS, &uniform_ac_vals());

    // Scan 1: Interleaved DC first (Ah=0, Al=1) across 4 MCUs.
    // MCU (0,0) Y blocks: (0,0)=-21, (1,0)=31, (0,1)=0, (1,1)=0. Remaining MCUs: all 0.
    push_sos(&mut prog, &[(1, 0x00), (2, 0x00), (3, 0x00)], 0, 0, 0, 1);
    let mut bw = BitWriter::new();
    let y_dc_order = [
        -21, 31, 0, 0, // MCU (0,0)
        0, 0, 0, 0,    // MCU (1,0)
        0, 0, 0, 0,    // MCU (0,1)
        0, 0, 0, 0,    // MCU (1,1)
    ];
    let mut py = 0i32;
    let mut pcb = 0i32;
    let mut pcr = 0i32;
    for m in 0..4 {
        for b in 0..4 {
            let v = y_dc_order[m * 4 + b];
            bw.put_dc_diff(v - py);
            py = v;
        }
        bw.put_dc_diff(-pcb);
        pcb = 0;
        bw.put_dc_diff(-pcr);
        pcr = 0;
    }
    prog.extend_from_slice(&bw.finish());

    // Scan 2: Interleaved DC refine (Ah=1, Al=0) — 1 raw bit per block.
    push_sos(&mut prog, &[(1, 0x00), (2, 0x00), (3, 0x00)], 0, 0, 1, 0);
    let mut bw = BitWriter::new();
    for m in 0..4 {
        for b in 0..4 {
            let bit = u32::from(m == 0 && (b == 0 || b == 1));
            bw.put(bit, 1);
        }
        bw.put(0, 1); // Cb
        bw.put(0, 1); // Cr
    }
    prog.extend_from_slice(&bw.finish());

    // Scan 3: Non-interleaved Y AC first (Ss=1, Se=10, Ah=0, Al=1) with 3x3 = 9 blocks!
    push_sos(&mut prog, &[(1, 0x00)], 1, 10, 0, 1);
    let mut bw = BitWriter::new();
    // Block 0 (0,0): k=1 -> +18, k=2 -> -9, EOB.
    let (c1, b1) = cat_bits(18);
    bw.put_ac256(c1 as u8);
    bw.put(b1, c1);
    let (c2, b2) = cat_bits(-9);
    bw.put_ac256(c2 as u8);
    bw.put(b2, c2);
    bw.put_ac256(0x00);
    // Block 1 (1,0): k=1 -> +10, EOB.
    let (c3, b3) = cat_bits(10);
    bw.put_ac256(c3 as u8);
    bw.put(b3, c3);
    bw.put_ac256(0x00);
    // Remaining 7 blocks (2..=8): EOB2 (`0x20`) + 2 extra bits (`3` -> 4 + 3 = 7 blocks!).
    bw.put_ac256(0x20);
    bw.put(3, 2);
    prog.extend_from_slice(&bw.finish());

    // Scan 4: Non-interleaved Y AC refine (Ss=1, Se=10, Ah=1, Al=0) across 3x3 = 9 blocks!
    push_sos(&mut prog, &[(1, 0x00)], 1, 10, 1, 0);
    let mut bw = BitWriter::new();
    // Block 0 (0,0): k=1 is +36 (refine bit 1 -> +37), k=2 is -18 (refine bit 1 -> -19),
    // k=3 is first zero (r=0, s=1, sign=0 -> -1), k=4 zero skipped (r=1), k=5 (s=1, sign=1 -> +1),
    // then EOB2 (`0x20`) + extra `3` (run=7, wait: 7 includes block 0 + blocks 1..=6 -> leaves 7,8).
    // Even simpler: EOB3 (`0x30`) + extra `1` (run = 8 + 1 = 9 blocks: covers block 0..=8!).
    bw.put_ac256(0x01); bw.put(0, 1); bw.put(1, 1); bw.put(1, 1); // k=3:-1, refine k=1,2
    bw.put_ac256(0x11); bw.put(1, 1); // k=5:+1
    bw.put_ac256(0x30); bw.put(1, 3); // EOB3 + 1 -> run of 9 blocks (0..=8)
    bw.put(1, 1); // block 1 (1,0) correction bit for k=1 (+20 -> +21)
    prog.extend_from_slice(&bw.finish());
    prog.extend_from_slice(&[0xFF, 0xD9]);

    let mut y_blocks = vec![[0i16; 64]; 16];
    y_blocks[0] = target_y00;
    y_blocks[1] = target_y10;
    let base = build_seq_jpeg(
        0xC0, 17, 17, &[(1, 2, 2, 0), (2, 1, 1, 0), (3, 1, 1, 0)], 1,
        &[y_blocks, vec![[0i16; 64]; 4], vec![[0i16; 64]; 4]], true, 0, &[],
    );
    let dp = decode_rgba8(&prog, DecodeLimits::default()).expect("progressive decode");
    let db = decode_rgba8(&base, DecodeLimits::default()).expect("baseline decode");
    assert_eq!(dp.info.encoding, Encoding::Progressive);
    assert_eq!(dp.pixels, db.pixels);
}

#[test]
fn progressive_restart_resets_eob_run_and_dc_predictor() {
    // 16x8 grayscale progressive JPEG with DRI=1: block 0 has DC=80, AC=EOB (clamped by RST0);
    // block 1 has DC=0 (reset predictor -> sample 128), AC[1]=40 (must NOT be swallowed by EOB run).
    let mut p = vec![0xFF, 0xD8];
    push_dqt8(&mut p, 0, &[1u8; 64]);
    push_sof(&mut p, 0xC2, 16, 8, &[(1, 1, 1, 0)]);
    push_dht(&mut p, 0x00, &DC_12_BITS, &DC_12_VALS);
    push_dht(&mut p, 0x10, &AC_256_BITS, &uniform_ac_vals());
    push_dri(&mut p, 1);
    push_sos(&mut p, &[(1, 0x00)], 0, 0, 0, 0);
    let mut bw = BitWriter::new();
    bw.put_dc_diff(80); bw.push_marker_raw(0xD0); bw.put_dc_diff(0);
    p.extend_from_slice(&bw.finish());
    push_sos(&mut p, &[(1, 0x00)], 1, 63, 0, 0);
    let mut bw = BitWriter::new();
    bw.put_ac256(0x20); bw.put(3, 2); // EOB run = 7, reset at RST0!
    bw.push_marker_raw(0xD0);
    let (c, b) = cat_bits(40);
    bw.put_ac256(c as u8); bw.put(b, c); bw.put_ac256(0x00);
    p.extend_from_slice(&bw.finish());
    p.extend_from_slice(&[0xFF, 0xD9]);

    let mut b0 = [0i16; 64]; b0[0] = 80;
    let mut b1 = [0i16; 64]; b1[1] = 40;
    let base = build_seq_jpeg(0xC0, 16, 8, &[(1, 1, 1, 0)], 1, &[vec![b0, b1]], true, 0, &[]);
    assert_eq!(decode_raw(&p, DecodeLimits::default()).unwrap().pixels, decode_raw(&base, DecodeLimits::default()).unwrap().pixels);
}

#[test]
fn metadata_exif_multichunk_icc_and_adobe_colorspaces() {
    let base = build_seq_jpeg(
        0xC0,
        8,
        8,
        &[(1, 1, 1, 0), (2, 1, 1, 0), (3, 1, 1, 0)],
        1,
        &[vec![make_dc_block(100)], vec![make_dc_block(128)], vec![make_dc_block(128)]],
        true,
        0,
        &[],
    );

    // Non-Exif XMP APP1 + valid Exif APP1 + out-of-order 3-chunk ICC_PROFILE APP2.
    let mut with_meta = inject_after_soi(&base, 0xE1, b"http://ns.adobe.com/xap/1.0/\0<xmp/>");
    let tiff = b"II*\0\x08\x00\x00\x00\x00\x00";
    let mut exif = b"Exif\0\0".to_vec();
    exif.extend_from_slice(tiff);
    with_meta = inject_after_soi(&with_meta, 0xE1, &exif);

    for &(seq, data) in &[(3u8, &b"CCC"[..]), (1, &b"AAA"[..]), (2, &b"BBB"[..])] {
        let mut p = b"ICC_PROFILE\0".to_vec();
        p.push(seq);
        p.push(3);
        p.extend_from_slice(data);
        with_meta = inject_after_soi(&with_meta, 0xE2, &p);
    }

    let info = decode_info(&with_meta, DecodeLimits::default()).unwrap();
    assert_eq!(info.exif.as_deref(), Some(&tiff[..]));
    assert_eq!(info.icc_profile.as_deref(), Some(&b"AAABBBCCC"[..]));
    assert_eq!(info.jfif, None);

    // `*_into` skips metadata allocation while still decoding identical pixels.
    let mut buf = vec![0u8; 8 * 8 * 4];
    let into_info = decode_rgba8_into(&with_meta, DecodeLimits::default(), &mut buf).unwrap();
    assert_eq!(into_info.exif, None);
    assert_eq!(into_info.icc_profile, None);

    // Invalid ICC sequences (seq=0, seq>total, missing chunk, duplicate seq, mismatched total) yield None cleanly.
    let bad_icc_cases: &[&[(u8, u8, &[u8])]] = &[
        &[(0, 1, b"X")],
        &[(2, 1, b"X")],
        &[(1, 0, b"X")],
        &[(1, 2, b"A")],
        &[(1, 2, b"A"), (1, 2, b"B")],
        &[(1, 2, b"A"), (2, 3, b"B")],
    ];
    for chunks in bad_icc_cases {
        let mut img = base.clone();
        for &(seq, total, data) in *chunks {
            let mut p = b"ICC_PROFILE\0".to_vec();
            p.push(seq);
            p.push(total);
            p.extend_from_slice(data);
            img = inject_after_soi(&img, 0xE2, &p);
        }
        assert_eq!(decode_info(&img, DecodeLimits::default()).unwrap().icc_profile, None);
    }

    // JFIF metadata parsing.
    let mut jfif = Vec::new();
    push_app0_jfif(&mut jfif, 2, 118, 118);
    let mut j_jfif = base[..2].to_vec();
    j_jfif.extend_from_slice(&jfif);
    j_jfif.extend_from_slice(&base[2..]);
    let ji = decode_info(&j_jfif, DecodeLimits::default()).unwrap().jfif.unwrap();
    assert_eq!((ji.version_major, ji.version_minor, ji.units, ji.x_density, ji.y_density), (1, 2, DensityUnit::DotsPerCm, 118, 118));

    // Adobe APP14 transform=0 on 3 components -> RGB.
    let mut app14_0 = Vec::new();
    push_app14_adobe(&mut app14_0, 0);
    let j_rgb = build_seq_jpeg(
        0xC0,
        8,
        8,
        &[(1, 1, 1, 0), (2, 1, 1, 0), (3, 1, 1, 0)],
        1,
        &[vec![make_dc_block(10)], vec![make_dc_block(20)], vec![make_dc_block(30)]],
        true,
        0,
        &app14_0,
    );
    let d_rgb = decode_rgba8(&j_rgb, DecodeLimits::default()).unwrap();
    assert_eq!(d_rgb.info.color_space, ColorSpace::Rgb);
    assert_eq!(d_rgb.info.adobe_transform, Some(AdobeTransform::Unknown));
    assert_eq!(&d_rgb.pixels[..4], &[10, 20, 30, 255]);

    // RGB via component IDs 'R', 'G', 'B' without APP14 or JFIF.
    let j_rgb_id = build_seq_jpeg(
        0xC0,
        8,
        8,
        &[(b'R', 1, 1, 0), (b'G', 1, 1, 0), (b'B', 1, 1, 0)],
        1,
        &[vec![make_dc_block(50)], vec![make_dc_block(60)], vec![make_dc_block(70)]],
        true,
        0,
        &[],
    );
    assert_eq!(decode_info(&j_rgb_id, DecodeLimits::default()).unwrap().color_space, ColorSpace::Rgb);

    // Adobe CMYK (transform=0): inverted `(C=255, M=128, Y=0, K=200)`.
    let j_cmyk = build_seq_jpeg(
        0xC0,
        8,
        8,
        &[(1, 1, 1, 0), (2, 1, 1, 0), (3, 1, 1, 0), (4, 1, 1, 0)],
        1,
        &[vec![make_dc_block(255)], vec![make_dc_block(128)], vec![make_dc_block(0)], vec![make_dc_block(200)]],
        true,
        0,
        &app14_0,
    );
    let raw_cmyk = decode_raw(&j_cmyk, DecodeLimits::default()).unwrap();
    assert_eq!(raw_cmyk.info.color_space, ColorSpace::Cmyk);
    assert_eq!(&raw_cmyk.pixels[..4], &[255, 128, 0, 200]);
    let rgba_cmyk = decode_rgba8(&j_cmyk, DecodeLimits::default()).unwrap();
    let rgb_cmyk = decode_rgb8(&j_cmyk, DecodeLimits::default()).unwrap();
    assert_eq!(&rgba_cmyk.pixels[..4], &[200, 100, 0, 255]);
    assert_eq!(&rgb_cmyk.pixels[..3], &[200, 100, 0]);

    // Adobe YCCK (transform=2): white is `(Y=0, Cb=128, Cr=128, K=255)` -> CMYK `(255,255,255,255)` -> RGB `(255,255,255)`.
    let mut app14_2 = Vec::new();
    push_app14_adobe(&mut app14_2, 2);
    let j_ycck = build_seq_jpeg(
        0xC0,
        8,
        8,
        &[(1, 1, 1, 0), (2, 1, 1, 0), (3, 1, 1, 0), (4, 1, 1, 0)],
        1,
        &[vec![make_dc_block(0)], vec![make_dc_block(128)], vec![make_dc_block(128)], vec![make_dc_block(255)]],
        true,
        0,
        &app14_2,
    );
    let raw_ycck = decode_raw(&j_ycck, DecodeLimits::default()).unwrap();
    assert_eq!(raw_ycck.info.color_space, ColorSpace::Ycck);
    assert_eq!(&raw_ycck.pixels[..4], &[255, 255, 255, 255]);
    let rgba_ycck = decode_rgba8(&j_ycck, DecodeLimits::default()).unwrap();
    let rgb_ycck = decode_rgb8(&j_ycck, DecodeLimits::default()).unwrap();
    assert_eq!(&rgba_ycck.pixels[..4], &[255, 255, 255, 255]);
    assert_eq!(&rgb_ycck.pixels[..3], &[255, 255, 255]);
}

#[test]
fn adversarial_and_error_cases() {
    let lim = DecodeLimits::default();
    assert_eq!(decode_info(&[], lim), Err(JpegError::UnexpectedEof));
    assert_eq!(decode_info(&[0xFF], lim), Err(JpegError::UnexpectedEof));
    assert_eq!(decode_info(b"\x89PNG\r\n\x1a\n", lim), Err(JpegError::InvalidSignature));
    assert_eq!(decode_info(&[0xFF, 0xD8, 0xFF, 0xD9], lim), Err(JpegError::MissingFrameHeader));

    // Missing scan data (SOF + EOI).
    let mut no_scan = vec![0xFF, 0xD8];
    push_sof(&mut no_scan, 0xC0, 8, 8, &[(1, 1, 1, 0)]);
    no_scan.extend_from_slice(&[0xFF, 0xD9]);
    assert_eq!(decode_rgba8(&no_scan, lim), Err(JpegError::MissingScanData));

    // Duplicate SOF.
    let mut dup_sof = vec![0xFF, 0xD8];
    push_sof(&mut dup_sof, 0xC0, 8, 8, &[(1, 1, 1, 0)]);
    push_sof(&mut dup_sof, 0xC0, 8, 8, &[(1, 1, 1, 0)]);
    assert_eq!(decode_info(&dup_sof, lim), Err(JpegError::DuplicateFrameHeader));

    // Zero dimensions.
    let mut zero_w = vec![0xFF, 0xD8];
    push_sof(&mut zero_w, 0xC0, 0, 8, &[(1, 1, 1, 0)]);
    assert_eq!(decode_info(&zero_w, lim), Err(JpegError::InvalidDimensions));
    let mut zero_h = vec![0xFF, 0xD8];
    push_sof(&mut zero_h, 0xC0, 8, 0, &[(1, 1, 1, 0)]);
    assert_eq!(decode_info(&zero_h, lim), Err(JpegError::InvalidDimensions));

    // Unsupported SOF markers (lossless, differential, arithmetic, DHP).
    for &m in &[0xC3u8, 0xC5, 0xC9, 0xCA, 0xDE] {
        let mut s = vec![0xFF, 0xD8];
        push_sof(&mut s, m, 8, 8, &[(1, 1, 1, 0)]);
        assert_eq!(decode_info(&s, lim), Err(JpegError::UnsupportedEncoding(m)));
    }

    // 12-bit precision.
    let mut p12 = vec![0xFF, 0xD8];
    push_seg(&mut p12, 0xC1, &[12, 0, 8, 0, 8, 1, 1, 0x11, 0]);
    assert_eq!(decode_info(&p12, lim), Err(JpegError::UnsupportedPrecision(12)));

    // Unsupported component count (2).
    let mut c2 = vec![0xFF, 0xD8];
    push_sof(&mut c2, 0xC0, 8, 8, &[(1, 1, 1, 0), (2, 1, 1, 0)]);
    assert_eq!(decode_info(&c2, lim), Err(JpegError::UnsupportedComponentCount(2)));

    // Invalid sampling factors and MCU block count > 10.
    let mut bad_sf = vec![0xFF, 0xD8];
    push_sof(&mut bad_sf, 0xC0, 8, 8, &[(1, 0, 1, 0)]);
    assert_eq!(decode_info(&bad_sf, lim), Err(JpegError::InvalidSamplingFactor));
    let mut big_mcu = vec![0xFF, 0xD8];
    push_sof(&mut big_mcu, 0xC0, 32, 32, &[(1, 4, 4, 0), (2, 1, 1, 0), (3, 1, 1, 0)]);
    push_dht(&mut big_mcu, 0x00, &DC_12_BITS, &DC_12_VALS);
    push_dht(&mut big_mcu, 0x10, &AC_256_BITS, &uniform_ac_vals());
    push_sos(&mut big_mcu, &[(1, 0x00), (2, 0x00), (3, 0x00)], 0, 63, 0, 0);
    assert_eq!(decode_info(&big_mcu, lim), Err(JpegError::InvalidSamplingFactor));

    // Oversubscribed Huffman table (3 codes of length 1) and >256 symbols.
    let mut over_huff = vec![0xFF, 0xD8];
    let mut bits = [0u8; 16];
    bits[0] = 3;
    push_dht(&mut over_huff, 0x00, &bits, &[0, 1, 2]);
    assert_eq!(decode_info(&over_huff, lim), Err(JpegError::InvalidHuffmanTable));

    let mut huge_huff = vec![0xFF, 0xD8];
    push_dht(&mut huge_huff, 0x10, &OVERFLOW_AC_BITS, &[0u8; 257]);
    assert_eq!(decode_info(&huge_huff, lim), Err(JpegError::InvalidHuffmanTable));

    // Bomb dimensions rejected before allocation (both baseline and progressive).
    let mut bomb = vec![0xFF, 0xD8];
    push_sof(&mut bomb, 0xC2, 65_535, 65_535, &[(1, 1, 1, 0), (2, 1, 1, 0), (3, 1, 1, 0)]);
    assert!(matches!(decode_info(&bomb, lim), Err(JpegError::DimensionsExceeded { .. })));
    let wide_lim = DecodeLimits::new(65_535, 65_535, 1_000_000, usize::MAX);
    assert!(matches!(decode_info(&bomb, wide_lim), Err(JpegError::PixelsExceeded { .. })));

    // Progressive coefficient buffer exceeds `max_bytes` while output RGBA fits (32x32 4:4:4 RGBA = 4096,
    // coeffs = 3 * 16 * 128 = 6144).
    let mut prog_tight = vec![0xFF, 0xD8];
    push_dqt8(&mut prog_tight, 0, &[1u8; 64]);
    push_sof(&mut prog_tight, 0xC2, 32, 32, &[(1, 1, 1, 0), (2, 1, 1, 0), (3, 1, 1, 0)]);
    push_dht(&mut prog_tight, 0x00, &DC_12_BITS, &DC_12_VALS);
    push_sos(&mut prog_tight, &[(1, 0x00)], 0, 0, 0, 0);
    prog_tight.extend_from_slice(&[0x00, 0xFF, 0xD9]);
    assert!(matches!(
        decode_rgba8(&prog_tight, DecodeLimits::new(64, 64, 4096, 5000)),
        Err(JpegError::MemoryLimitExceeded { needed: Some(6144), max: 5000 })
    ));

    // Excessive scans rejected by `max_scans`.
    let mut many = vec![0xFF, 0xD8];
    push_dqt8(&mut many, 0, &[1u8; 64]);
    push_sof(&mut many, 0xC2, 8, 8, &[(1, 1, 1, 0)]);
    push_dht(&mut many, 0x00, &DC_12_BITS, &DC_12_VALS);
    push_dht(&mut many, 0x10, &AC_256_BITS, &uniform_ac_vals());
    push_sos(&mut many, &[(1, 0x00)], 0, 0, 0, 0);
    many.push(0x00); // DC = 0
    for k in 1u8..=6 {
        push_sos(&mut many, &[(1, 0x00)], k, k, 0, 0);
        many.push(0x00); // EOB
    }
    many.extend_from_slice(&[0xFF, 0xD9]);
    assert_eq!(
        decode_rgba8(&many, lim.with_max_scans(3)),
        Err(JpegError::TooManyScans { max: 3 })
    );
    assert!(decode_rgba8(&many, lim.with_max_scans(7)).is_ok());

    // Wrong `*_into` buffer length.
    let valid = build_seq_jpeg(0xC0, 8, 8, &[(1, 1, 1, 0)], 1, &[vec![make_dc_block(128)]], true, 0, &[]);
    let mut short = vec![0u8; 10];
    assert_eq!(
        decode_rgba8_into(&valid, lim, &mut short),
        Err(JpegError::InvalidBufferLength { expected: 256, actual: 10 })
    );

    // Invalid progressive scan header combinations.
    let mut bad_psos = vec![0xFF, 0xD8];
    push_sof(&mut bad_psos, 0xC2, 8, 8, &[(1, 1, 1, 0), (2, 1, 1, 0), (3, 1, 1, 0)]);
    push_dht(&mut bad_psos, 0x00, &DC_12_BITS, &DC_12_VALS);
    push_dht(&mut bad_psos, 0x10, &AC_256_BITS, &uniform_ac_vals());
    for &(comps, ss, se, ah, al) in &[
        (&[(1u8, 0u8)][..], 5, 3, 0, 0),
        (&[(1, 0)][..], 0, 5, 0, 0),
        (&[(1, 0), (2, 0)][..], 1, 5, 0, 0),
        (&[(1, 0)][..], 0, 0, 3, 0),
    ] {
        let mut s = bad_psos.clone();
        push_sos(&mut s, comps, ss, se, ah, al);
        assert_eq!(decode_info(&s, lim), Err(JpegError::InvalidScanHeader));
    }

    // Truncation sweep over a valid JPEG never panics, and mid-stream truncation returns Err.
    for cut in 0..(valid.len() - 3) {
        drop(decode_rgba8(&valid[..cut], lim));
        drop(decode_info(&valid[..cut], lim));
    }
    assert!(decode_rgba8(&valid[..valid.len() - 4], lim).is_err());

    // Missing quant table & Display / Error / io::Error conversions.
    let mut no_q = vec![0xFF, 0xD8];
    push_sof(&mut no_q, 0xC0, 8, 8, &[(1, 1, 1, 0)]);
    push_dht(&mut no_q, 0x00, &DC_12_BITS, &DC_12_VALS);
    push_dht(&mut no_q, 0x10, &AC_256_BITS, &uniform_ac_vals());
    push_sos(&mut no_q, &[(1, 0x00)], 0, 63, 0, 0);
    no_q.extend_from_slice(&[0x00, 0x00, 0xFF, 0xD9]);
    assert_eq!(decode_rgba8(&no_q, lim), Err(JpegError::MissingQuantTable(0)));
    let err = JpegError::TooManyScans { max: 4 };
    assert!(!err.to_string().is_empty());
    let _: &dyn core::error::Error = &err;
    #[cfg(feature = "std")]
    {
        let io_err: std::io::Error = JpegError::UnexpectedEof.into();
        assert_eq!(io_err.kind(), std::io::ErrorKind::UnexpectedEof);
    }
}
