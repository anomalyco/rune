//! Tests for reduced-size IDCT decoding (`1/2`, `1/4`, `1/8`), edge dimensions, progressive and
//! baseline modes, subsampling fallback, and `1/8` AC stream validation (`#![no_std]` + `alloc`).

use alloc::vec;
use alloc::vec::Vec;

use crate::color::UpsampleFilter;
use crate::decode::{DecodeOptions, decode_info, decode_rgb8_with_options, decode_rgba8_with_options};
use crate::error::{DecodeLimits, JpegError};
use crate::idct::ZIGZAG;
use crate::scale::{IdctScale, decode_rgb8_rows_scaled, decode_rgb8_scaled, decode_rgba8_scaled};

const DC_12_BITS: [u8; 16] = [0, 0, 0, 12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
const DC_12_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const AC_256_BITS: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 255, 1, 0, 0, 0, 0, 0, 0, 0];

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

fn push_sos(out: &mut Vec<u8>, comps: &[(u8, u8)], ss: u8, se: u8, ah: u8, al: u8) {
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

fn cat_bits(v: i32) -> (u32, u32) {
    if v == 0 {
        return (0, 0);
    }
    let abs = v.unsigned_abs();
    let cat = 32 - abs.leading_zeros();
    let bits = if v > 0 { abs } else { ((1u32 << cat) - 1) - abs };
    (cat, bits)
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
            self.put(0x1FE, 9);
        }
    }

    fn put_dc_diff(&mut self, diff: i32) {
        let (cat, bits) = cat_bits(diff);
        self.put(cat, 4);
        self.put(bits, cat);
    }

    fn put_ac_range(&mut self, block_nat: &[i16; 64], ss: usize, se: usize) {
        let mut run = 0u8;
        for &zi in &ZIGZAG[ss..=se] {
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
}

/// Smooth, non-clipping 8×8 DCT block with nonzero DC and low/mid AC energy (plus a late AC
/// coefficient so `ZRL` skipping is exercised in `1/8` mode).
fn smooth_block(ci: usize, bx: usize, by: usize) -> [i16; 64] {
    let mut b = [0i16; 64];
    let (x, y) = (bx as i16, by as i16);
    if ci == 0 {
        b[0] = ((x * 24 + y * 16) % 240) - 120;
        b[1] = 18 - (x % 3) * 12;
        b[8] = -14 + (y % 3) * 10;
        b[2] = 6;
        b[9] = -5;
        b[16] = 4;
        b[24] = -3;
        b[63] = if (bx + by) % 2 == 0 { 2 } else { -2 };
    } else {
        let sign = if ci == 1 { 1 } else { -1 };
        b[0] = sign * (((x * 10 + y * 8) % 60) - 30);
        b[1] = sign * 6;
        b[8] = -sign * 4;
    }
    b
}

fn build_header(w: u16, h: u16, sof: u8, comps: &[(u8, u8, u8, u8)], dri: u16) -> Vec<u8> {
    let mut out = vec![0xFF, 0xD8];
    let q = [1u8; 64];
    push_dqt8(&mut out, 0, &q);
    push_sof(&mut out, sof, w, h, comps);
    let ac_vals: Vec<u8> = (0u8..=255).collect();
    push_dht(&mut out, 0x00, &DC_12_BITS, &DC_12_VALS);
    push_dht(&mut out, 0x10, &AC_256_BITS, &ac_vals);
    if dri > 0 {
        push_seg(&mut out, 0xDD, &dri.to_be_bytes());
    }
    out
}

fn encode_baseline(w: u16, h: u16, comps: &[(u8, u8, u8, u8)], dri: u16) -> Vec<u8> {
    let mut out = build_header(w, h, 0xC0, comps, dri);
    let sos_comps: Vec<(u8, u8)> = comps.iter().map(|c| (c.0, 0x00)).collect();
    push_sos(&mut out, &sos_comps, 0, 63, 0, 0);

    let mut bw = BitWriter::new();
    let mut preds = [0i32; 4];
    let mut rst = 0u8;
    let mut seen = 0usize;

    if comps.len() == 1 {
        let bx_n = (w as usize).div_ceil(8);
        let by_n = (h as usize).div_ceil(8);
        let total = bx_n * by_n;
        for by in 0..by_n {
            for bx in 0..bx_n {
                let blk = smooth_block(0, bx, by);
                bw.put_dc_diff(i32::from(blk[0]) - preds[0]);
                preds[0] = i32::from(blk[0]);
                bw.put_ac_range(&blk, 1, 63);
                seen += 1;
                if dri > 0 && seen % usize::from(dri) == 0 && seen < total {
                    bw.push_marker_raw(0xD0 | (rst & 7));
                    rst = rst.wrapping_add(1);
                    preds = [0; 4];
                }
            }
        }
    } else {
        let max_h = comps.iter().map(|c| usize::from(c.1)).max().unwrap();
        let max_v = comps.iter().map(|c| usize::from(c.2)).max().unwrap();
        let mcus_x = (w as usize).div_ceil(max_h * 8);
        let mcus_y = (h as usize).div_ceil(max_v * 8);
        let total = mcus_x * mcus_y;
        for my in 0..mcus_y {
            for mx in 0..mcus_x {
                for (ci, &(_, hs, vs, _)) in comps.iter().enumerate() {
                    let (hs, vs) = (usize::from(hs), usize::from(vs));
                    for vy in 0..vs {
                        for hx in 0..hs {
                            let blk = smooth_block(ci, mx * hs + hx, my * vs + vy);
                            bw.put_dc_diff(i32::from(blk[0]) - preds[ci]);
                            preds[ci] = i32::from(blk[0]);
                            bw.put_ac_range(&blk, 1, 63);
                        }
                    }
                }
                seen += 1;
                if dri > 0 && seen % usize::from(dri) == 0 && seen < total {
                    bw.push_marker_raw(0xD0 | (rst & 7));
                    rst = rst.wrapping_add(1);
                    preds = [0; 4];
                }
            }
        }
    }
    bw.flush_ones();
    out.extend_from_slice(&bw.buf);
    out.extend_from_slice(&[0xFF, 0xD9]);
    out
}

fn encode_progressive(w: u16, h: u16, comps: &[(u8, u8, u8, u8)]) -> Vec<u8> {
    let mut out = build_header(w, h, 0xC2, comps, 0);
    let max_h = comps.iter().map(|c| usize::from(c.1)).max().unwrap();
    let max_v = comps.iter().map(|c| usize::from(c.2)).max().unwrap();

    // Non-interleaved DC scan + two AC spectral-selection scans per component.
    for (ci, &(id, hs, vs, _)) in comps.iter().enumerate() {
        let cw = (w as usize * usize::from(hs)).div_ceil(max_h);
        let ch = (h as usize * usize::from(vs)).div_ceil(max_v);
        let (bx_n, by_n) = (cw.div_ceil(8), ch.div_ceil(8));

        push_sos(&mut out, &[(id, 0x00)], 0, 0, 0, 0);
        let mut bw = BitWriter::new();
        let mut pred = 0i32;
        for by in 0..by_n {
            for bx in 0..bx_n {
                let dc = i32::from(smooth_block(ci, bx, by)[0]);
                bw.put_dc_diff(dc - pred);
                pred = dc;
            }
        }
        bw.flush_ones();
        out.extend_from_slice(&bw.buf);

        for (ss, se) in [(1u8, 10u8), (11u8, 63u8)] {
            push_sos(&mut out, &[(id, 0x00)], ss, se, 0, 0);
            let mut bw = BitWriter::new();
            for by in 0..by_n {
                for bx in 0..bx_n {
                    let blk = smooth_block(ci, bx, by);
                    bw.put_ac_range(&blk, usize::from(ss), usize::from(se));
                }
            }
            bw.flush_ones();
            out.extend_from_slice(&bw.buf);
        }
    }
    out.extend_from_slice(&[0xFF, 0xD9]);
    out
}

fn box_downsample_rgb(rgb: &[u8], w: usize, h: usize, d: usize) -> Vec<u8> {
    let (sw, sh) = (w / d, h / d);
    let mut out = Vec::with_capacity(sw * sh * 3);
    let area = (d * d) as u32;
    for sy in 0..sh {
        for sx in 0..sw {
            let mut acc = [0u32; 3];
            for dy in 0..d {
                for dx in 0..d {
                    let o = ((sy * d + dy) * w + (sx * d + dx)) * 3;
                    acc[0] += u32::from(rgb[o]);
                    acc[1] += u32::from(rgb[o + 1]);
                    acc[2] += u32::from(rgb[o + 2]);
                }
            }
            for a in acc {
                out.push(((a + area / 2) / area) as u8);
            }
        }
    }
    out
}

#[test]
fn idct_scale_for_target_and_dimensions() {
    assert_eq!(IdctScale::for_target(4000, 3000, 256, 192), IdctScale::Eighth);
    assert_eq!(IdctScale::for_target(2048, 1536, 256, 192), IdctScale::Eighth);
    assert_eq!(IdctScale::for_target(2048, 1536, 257, 192), IdctScale::Quarter);
    assert_eq!(IdctScale::for_target(2048, 1536, 512, 384), IdctScale::Quarter);
    assert_eq!(IdctScale::for_target(2048, 1536, 1024, 768), IdctScale::Half);
    assert_eq!(IdctScale::for_target(2048, 1536, 1025, 768), IdctScale::Full);
    assert_eq!(IdctScale::for_target(16_385, 1, 1, 1), IdctScale::Full);
    assert_eq!(IdctScale::for_target(100, 100, 0, 10), IdctScale::Full);
    assert_eq!(IdctScale::for_target(100, 100, 10, 0), IdctScale::Full);

    assert_eq!(IdctScale::Full.dimensions(17, 9), (17, 9));
    assert_eq!(IdctScale::Half.dimensions(17, 9), (9, 5));
    assert_eq!(IdctScale::Quarter.dimensions(17, 9), (5, 3));
    assert_eq!(IdctScale::Eighth.dimensions(17, 9), (3, 2));
    assert_eq!(IdctScale::Eighth.dimensions(1, 1), (1, 1));
}

#[test]
fn scaled_decode_accuracy_and_parity_across_subsampling_and_modes() {
    let layouts: &[(&str, &[(u8, u8, u8, u8)], bool)] = &[
        ("gray", &[(1, 1, 1, 0)], false),
        ("gray2x2", &[(1, 2, 2, 0)], false),
        ("444", &[(1, 1, 1, 0), (2, 1, 1, 0), (3, 1, 1, 0)], false),
        ("422", &[(1, 2, 1, 0), (2, 1, 1, 0), (3, 1, 1, 0)], true),
        ("420", &[(1, 2, 2, 0), (2, 1, 1, 0), (3, 1, 1, 0)], true),
    ];
    let sizes: &[(u16, u16)] = &[(1, 1), (3, 5), (9, 17), (17, 19), (33, 25), (32, 32), (64, 48)];
    let scales = [IdctScale::Full, IdctScale::Half, IdctScale::Quarter, IdctScale::Eighth];
    let lim = DecodeLimits::default();

    for &(name, comps, subsampled) in layouts {
        for &(w, h) in sizes {
            for progressive in [false, true] {
                let jpg = if progressive {
                    encode_progressive(w, h, comps)
                } else {
                    encode_baseline(w, h, comps, 0)
                };
                let info = decode_info(&jpg, lim).expect("decode_info");
                for filter in [UpsampleFilter::Triangle, UpsampleFilter::Nearest] {
                    let opts = DecodeOptions::new(lim).with_upsample(filter);
                    let ref_rgb = decode_rgb8_with_options(&jpg, opts).expect("ref rgb");
                    let ref_rgba = decode_rgba8_with_options(&jpg, opts).expect("ref rgba");

                    for scale in scales {
                        let (ew, eh) = info.scaled_dimensions(scale);
                        assert_eq!(info.effective_scale(scale), scale);
                        let got_rgb = decode_rgb8_scaled(&jpg, opts, scale).expect("rgb scaled");
                        let got_rgba = decode_rgba8_scaled(&jpg, opts, scale).expect("rgba scaled");
                        assert_eq!((got_rgb.info.width, got_rgb.info.height), (ew, eh));
                        assert_eq!((got_rgba.info.width, got_rgba.info.height), (ew, eh));
                        assert_eq!(got_rgb.pixels.len(), (ew * eh * 3) as usize);
                        assert_eq!(got_rgba.pixels.len(), (ew * eh * 4) as usize);

                        let mut streamed = Vec::new();
                        let mut rows = 0u32;
                        let row_info = decode_rgb8_rows_scaled(&jpg, opts, scale, |row| {
                            assert_eq!(row.len(), ew as usize * 3);
                            streamed.extend_from_slice(row);
                            rows += 1;
                            Ok(())
                        })
                        .expect("rows scaled");
                        assert_eq!(rows, eh);
                        assert_eq!((row_info.width, row_info.height), (ew, eh));
                        assert_eq!(streamed, got_rgb.pixels, "{name} {w}x{h} prog={progressive} {scale:?} {filter:?}");

                        for (rgb, rgba) in got_rgb.pixels.chunks_exact(3).zip(got_rgba.pixels.chunks_exact(4)) {
                            assert_eq!(&rgba[..3], rgb);
                            assert_eq!(rgba[3], 255);
                        }

                        if scale == IdctScale::Full {
                            assert_eq!(got_rgb.pixels, ref_rgb.pixels);
                            assert_eq!(got_rgba.pixels, ref_rgba.pixels);
                        } else if w % 16 == 0 && h % 16 == 0 {
                            let d = scale.denom() as usize;
                            let exp = box_downsample_rgb(&ref_rgb.pixels, w as usize, h as usize, d);
                            let mut max_err = 0u8;
                            let mut sum_err = 0u64;
                            for (&a, &b) in got_rgb.pixels.iter().zip(&exp) {
                                let diff = a.abs_diff(b);
                                max_err = max_err.max(diff);
                                sum_err += u64::from(diff);
                            }
                            let mae = (sum_err as f64) / (exp.len() as f64);
                            let (max_cap, mae_cap) = if subsampled { (8, 2.5) } else { (2, 1.0) };
                            assert!(
                                max_err <= max_cap && mae <= mae_cap,
                                "{name} {w}x{h} prog={progressive} {scale:?} {filter:?}: max={max_err} mae={mae:.2}"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn scaled_decode_restart_markers_and_unsupported_subsampling_fallback() {
    let lim = DecodeLimits::default();
    let opts = DecodeOptions::new(lim);
    let c420 = [(1, 2, 2, 0), (2, 1, 1, 0), (3, 1, 1, 0)];
    let plain = encode_baseline(33, 25, &c420, 0);
    let with_rst = encode_baseline(33, 25, &c420, 1);
    for scale in [IdctScale::Full, IdctScale::Half, IdctScale::Quarter, IdctScale::Eighth] {
        let a = decode_rgb8_scaled(&plain, opts, scale).expect("plain");
        let b = decode_rgb8_scaled(&with_rst, opts, scale).expect("with rst");
        assert_eq!(a.pixels, b.pixels, "restart parity at {scale:?}");
    }

    // Non-dividing 3:2 subsampling falls back to 1/1.
    let c32 = [(1, 3, 1, 0), (2, 2, 1, 0), (3, 2, 1, 0)];
    let jpg32 = encode_baseline(24, 16, &c32, 0);
    let info = decode_info(&jpg32, lim).expect("info 3:2");
    let full = decode_rgb8_with_options(&jpg32, opts).expect("full 3:2");
    for scale in [IdctScale::Half, IdctScale::Quarter, IdctScale::Eighth] {
        assert_eq!(info.effective_scale(scale), IdctScale::Full);
        assert_eq!(info.scaled_dimensions(scale), (24, 16));
        let got = decode_rgb8_scaled(&jpg32, opts, scale).expect("fallback 3:2");
        assert_eq!((got.info.width, got.info.height), (24, 16));
        assert_eq!(got.pixels, full.pixels);
    }
}

#[test]
fn scaled_decode_eighth_validates_ac_stream_limits_and_abort() {
    let lim = DecodeLimits::default();
    let opts = DecodeOptions::new(lim);
    let gray = [(1, 1, 1, 0)];
    let jpg = encode_baseline(32, 32, &gray, 0);

    // Missing EOI and truncated scan are still rejected at 1/8.
    assert_eq!(
        decode_rgb8_scaled(&jpg[..jpg.len() - 2], opts, IdctScale::Eighth).unwrap_err(),
        JpegError::UnexpectedEof
    );
    assert!(decode_rgb8_scaled(&jpg[..jpg.len() - 10], opts, IdctScale::Eighth).is_err());

    // Corrupt AC run (four ZRLs = 64 skipped zeros -> k + 16 > 63) is rejected at 1/8.
    let mut bad = build_header(8, 8, 0xC0, &gray, 0);
    push_sos(&mut bad, &[(1, 0x00)], 0, 63, 0, 0);
    let mut bw = BitWriter::new();
    bw.put_dc_diff(0);
    for _ in 0..4 {
        bw.put_ac256(0xF0);
    }
    bw.flush_ones();
    bad.extend_from_slice(&bw.buf);
    bad.extend_from_slice(&[0xFF, 0xD9]);
    assert_eq!(
        decode_rgb8_scaled(&bad, opts, IdctScale::Eighth).unwrap_err(),
        JpegError::InvalidScanData
    );

    // Source dimensions are still enforced even when scaled output (4x4) would fit.
    let tight = DecodeOptions::new(DecodeLimits::new(16, 16, 256, 65_536));
    assert_eq!(
        decode_rgb8_scaled(&jpg, tight, IdctScale::Eighth).unwrap_err(),
        JpegError::DimensionsExceeded { width: 32, height: 32 }
    );

    // Callback error aborts immediately.
    let mut seen = 0usize;
    let err = decode_rgb8_rows_scaled(&jpg, opts, IdctScale::Eighth, |_| {
        seen += 1;
        Err(JpegError::OutOfMemory)
    })
    .unwrap_err();
    assert_eq!(err, JpegError::OutOfMemory);
    assert_eq!(seen, 1);
}
