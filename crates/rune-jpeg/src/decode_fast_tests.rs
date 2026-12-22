//! Unit tests for zero-prezero row-sink decoding, YCbCr chunk conversion, and mid-scan error
//! handling in `rune-jpeg` (strictly `#![no_std]` + `alloc`).

use alloc::vec;
use alloc::vec::Vec;

use crate::color::{
    OutputFormat, ROW_TILE_PIXELS, UpsampleFilter, append_row, convert_row, ycbcr_to_rgb,
};
use crate::decode::{
    DecodeOptions, decode_raw, decode_raw_into_with_options, decode_raw_with_options, decode_rgb8,
    decode_rgb8_into_with_options, decode_rgb8_rows, decode_rgb8_with_options, decode_rgba8,
    decode_rgba8_into_with_options, decode_rgba8_pixels, decode_rgba8_with_options, decode_rows,
};
use crate::error::{DecodeLimits, JpegError};
use crate::idct::{ZIGZAG, idct_8x8};
use crate::info::ColorSpace;

const DC_12_BITS: [u8; 16] = [0, 0, 0, 12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
const DC_12_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const AC_256_BITS: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 255, 1, 0, 0, 0, 0, 0, 0, 0];

fn uniform_ac_vals() -> Vec<u8> {
    (0u8..=255).collect()
}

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

fn push_dri(out: &mut Vec<u8>, interval: u16) {
    push_seg(out, 0xDD, &interval.to_be_bytes());
}

fn push_app14_adobe(out: &mut Vec<u8>, transform: u8) {
    let mut p = Vec::with_capacity(12);
    p.extend_from_slice(b"Adobe");
    p.extend_from_slice(&[0, 100, 0, 0, 0, 0, transform]);
    push_seg(out, 0xEE, &p);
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

struct TestBitWriter {
    buf: Vec<u8>,
    acc: u64,
    bits: u32,
}

impl TestBitWriter {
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

    fn put_ac_all(&mut self, block_nat: &[i16; 64]) {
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

    fn put_seq_block(&mut self, block_nat: &[i16; 64], prev_dc: &mut i32) {
        let dc = i32::from(block_nat[0]);
        self.put_dc_diff(dc - *prev_dc);
        *prev_dc = dc;
        self.put_ac_all(block_nat);
    }

    fn finish(mut self) -> Vec<u8> {
        self.flush_ones();
        self.buf
    }
}

fn next_u32(seed: &mut u32) -> u32 {
    *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    *seed
}

fn make_blocks(seed: &mut u32, w: u16, h: u16, comps: &[(u8, u8, u8, u8)]) -> Vec<Vec<[i16; 64]>> {
    let max_h = comps.iter().map(|c| usize::from(c.1)).max().unwrap();
    let max_v = comps.iter().map(|c| usize::from(c.2)).max().unwrap();
    let mcus_x = usize::from(w).div_ceil(max_h * 8);
    let mcus_y = usize::from(h).div_ceil(max_v * 8);
    let mut all = Vec::with_capacity(comps.len());
    for &(_, hs, vs, _) in comps {
        let count = mcus_x * usize::from(hs) * mcus_y * usize::from(vs);
        let mut grid = Vec::with_capacity(count);
        for _ in 0..count {
            let mut b = [0i16; 64];
            let sample = (next_u32(seed) >> 24) as u8;
            b[0] = (i16::from(sample) - 128) * 8;
            b[ZIGZAG[1]] = ((next_u32(seed) % 41) as i16) - 20;
            b[ZIGZAG[2]] = ((next_u32(seed) % 41) as i16) - 20;
            grid.push(b);
        }
        all.push(grid);
    }
    all
}

fn build_seq_jpeg(
    sof_marker: u8,
    w: u16,
    h: u16,
    comps: &[(u8, u8, u8, u8)],
    blocks: &[Vec<[i16; 64]>],
    interleaved: bool,
    dri: u16,
    prefix: &[u8],
) -> Vec<u8> {
    let mut out = vec![0xFF, 0xD8];
    out.extend_from_slice(prefix);
    push_dqt8(&mut out, 0, &[1u8; 64]);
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
        let mut bw = TestBitWriter::new();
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
                            let idx = (my * v_i + vy) * pbx + mx * h_i + hx;
                            bw.put_seq_block(&blocks[ci][idx], &mut preds[ci]);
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
            let mut bw = TestBitWriter::new();
            let mut pred = 0i32;
            let (h_i, v_i) = (usize::from(hs), usize::from(vs));
            let pbx = mcus_x * h_i;
            let bx_n = (usize::from(w) * h_i).div_ceil(max_h).div_ceil(8);
            let by_n = (usize::from(h) * v_i).div_ceil(max_v).div_ceil(8);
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

fn build_prog_jpeg(
    w: u16,
    h: u16,
    comps: &[(u8, u8, u8, u8)],
    blocks: &[Vec<[i16; 64]>],
    prefix: &[u8],
) -> Vec<u8> {
    let mut out = vec![0xFF, 0xD8];
    out.extend_from_slice(prefix);
    push_dqt8(&mut out, 0, &[1u8; 64]);
    push_sof(&mut out, 0xC2, w, h, comps);
    push_dht(&mut out, 0x00, &DC_12_BITS, &DC_12_VALS);
    push_dht(&mut out, 0x10, &AC_256_BITS, &uniform_ac_vals());

    let max_h = comps.iter().map(|c| usize::from(c.1)).max().unwrap();
    let max_v = comps.iter().map(|c| usize::from(c.2)).max().unwrap();
    let mcus_x = usize::from(w).div_ceil(max_h * 8);
    let mcus_y = usize::from(h).div_ceil(max_v * 8);

    // Interleaved DC-first scan (Ss=0, Se=0, Ah=0, Al=0).
    let scan_comps: Vec<(u8, u8)> = comps.iter().map(|c| (c.0, 0x00)).collect();
    push_sos(&mut out, &scan_comps, 0, 0, 0, 0);
    let mut bw = TestBitWriter::new();
    let mut preds = vec![0i32; comps.len()];
    for my in 0..mcus_y {
        for mx in 0..mcus_x {
            for (ci, &(_, hs, vs, _)) in comps.iter().enumerate() {
                let (h_i, v_i) = (usize::from(hs), usize::from(vs));
                let pbx = mcus_x * h_i;
                for vy in 0..v_i {
                    for hx in 0..h_i {
                        let dc = i32::from(blocks[ci][(my * v_i + vy) * pbx + mx * h_i + hx][0]);
                        bw.put_dc_diff(dc - preds[ci]);
                        preds[ci] = dc;
                    }
                }
            }
        }
    }
    out.extend_from_slice(&bw.finish());

    // Per-component non-interleaved AC-first scans (Ss=1, Se=63, Ah=0, Al=0).
    for (ci, &(id, hs, vs, _)) in comps.iter().enumerate() {
        push_sos(&mut out, &[(id, 0x00)], 1, 63, 0, 0);
        let mut bw = TestBitWriter::new();
        let (h_i, v_i) = (usize::from(hs), usize::from(vs));
        let pbx = mcus_x * h_i;
        let bx_n = (usize::from(w) * h_i).div_ceil(max_h).div_ceil(8);
        let by_n = (usize::from(h) * v_i).div_ceil(max_v).div_ceil(8);
        for by in 0..by_n {
            for bx in 0..bx_n {
                bw.put_ac_all(&blocks[ci][by * pbx + bx]);
            }
        }
        out.extend_from_slice(&bw.finish());
    }
    out.extend_from_slice(&[0xFF, 0xD9]);
    out
}

fn find_first_scan_start(jpg: &[u8]) -> usize {
    let mut pos = 2usize;
    while pos + 4 <= jpg.len() {
        assert_eq!(jpg[pos], 0xFF);
        let marker = jpg[pos + 1];
        let seg_len = u16::from_be_bytes([jpg[pos + 2], jpg[pos + 3]]) as usize;
        pos += 2 + seg_len;
        if marker == 0xDA {
            return pos;
        }
    }
    panic!("SOS marker not found");
}

fn assert_alloc_matches_into(jpg: &[u8], expected_cs: ColorSpace) {
    for filter in [UpsampleFilter::Triangle, UpsampleFilter::Nearest] {
        let opts = DecodeOptions::new(DecodeLimits::default()).with_upsample(filter);

        let dec_rgba = decode_rgba8_with_options(jpg, opts).expect("decode_rgba8");
        assert_eq!(dec_rgba.info.color_space, expected_cs);
        let mut into_rgba = vec![0xA5u8; dec_rgba.pixels.len()];
        let info_rgba = decode_rgba8_into_with_options(jpg, opts, &mut into_rgba)
            .expect("decode_rgba8_into");
        assert_eq!((info_rgba.width, info_rgba.height), (dec_rgba.info.width, dec_rgba.info.height));
        assert_eq!(dec_rgba.pixels, into_rgba, "rgba8 parity mismatch (filter={filter:?})");

        let dec_rgb = decode_rgb8_with_options(jpg, opts).expect("decode_rgb8");
        let mut into_rgb = vec![0xA5u8; dec_rgb.pixels.len()];
        decode_rgb8_into_with_options(jpg, opts, &mut into_rgb).expect("decode_rgb8_into");
        assert_eq!(dec_rgb.pixels, into_rgb, "rgb8 parity mismatch (filter={filter:?})");

        let dec_raw = decode_raw_with_options(jpg, opts).expect("decode_raw");
        let mut into_raw = vec![0xA5u8; dec_raw.pixels.len()];
        decode_raw_into_with_options(jpg, opts, &mut into_raw).expect("decode_raw_into");
        assert_eq!(dec_raw.pixels, into_raw, "raw parity mismatch (filter={filter:?})");
    }
}

#[test]
fn color_convert_and_append_row_parity_across_formats_and_widths() {
    let mut seed = 0x5A17_C0DEu32;
    let max_w = 257usize;
    let mut p0 = vec![0u8; max_w];
    let mut p1 = vec![0u8; max_w];
    let mut p2 = vec![0u8; max_w];
    let mut p3 = vec![0u8; max_w];
    for i in 0..max_w {
        p0[i] = (next_u32(&mut seed) >> 24) as u8;
        p1[i] = (next_u32(&mut seed) >> 24) as u8;
        p2[i] = (next_u32(&mut seed) >> 24) as u8;
        p3[i] = (next_u32(&mut seed) >> 24) as u8;
    }
    // Pin clamping extremes at the start of the planes.
    let extremes: [(u8, u8, u8); 5] = [
        (0, 0, 0),
        (0, 255, 255),
        (255, 0, 255),
        (255, 255, 0),
        (255, 255, 255),
    ];
    for (i, &(y, cb, cr)) in extremes.iter().enumerate() {
        p0[i] = y;
        p1[i] = cb;
        p2[i] = cr;
    }

    let widths = [0, 1, 2, 3, 7, 8, 63, 64, 65, 127, 128, 129, 255, 257];
    let mut tile = [0xCCu8; ROW_TILE_PIXELS * 4];
    for cs in [
        ColorSpace::Gray,
        ColorSpace::Rgb,
        ColorSpace::YCbCr,
        ColorSpace::Cmyk,
        ColorSpace::Ycck,
    ] {
        let active = cs.channels();
        let planes: [&[u8]; 4] = [
            p0.as_slice(),
            if active > 1 { p1.as_slice() } else { &[] },
            if active > 2 { p2.as_slice() } else { &[] },
            if active > 3 { p3.as_slice() } else { &[] },
        ];
        for fmt in [OutputFormat::Rgba8, OutputFormat::Rgb8, OutputFormat::Raw] {
            let bpp = fmt.channels(cs);
            for &w in &widths {
                let mut slice_out = vec![0x5Au8; w * bpp];
                convert_row(cs, fmt, &planes, w, &mut slice_out);

                let mut vec_out = Vec::with_capacity(w * bpp);
                append_row(cs, fmt, &planes, w, &mut tile, &mut vec_out);
                assert_eq!(vec_out, slice_out, "cs={cs:?} fmt={fmt:?} w={w}");

                if cs == ColorSpace::YCbCr && fmt == OutputFormat::Rgb8 {
                    for i in 0..w {
                        assert_eq!(&slice_out[i * 3..i * 3 + 3], &ycbcr_to_rgb(p0[i], p1[i], p2[i]));
                    }
                } else if cs == ColorSpace::YCbCr && fmt == OutputFormat::Rgba8 {
                    for i in 0..w {
                        let [r, g, b] = ycbcr_to_rgb(p0[i], p1[i], p2[i]);
                        assert_eq!(&slice_out[i * 4..i * 4 + 4], &[r, g, b, 255]);
                    }
                }
            }
        }
    }
}

#[test]
fn decode_alloc_matches_decode_into_across_modes_subsampling_and_odd_sizes() {
    let mut seed = 0xDEAD_BEEFu32;
    let ycbcr_444: &[(u8, u8, u8, u8)] = &[(1, 1, 1, 0), (2, 1, 1, 0), (3, 1, 1, 0)];
    let ycbcr_422: &[(u8, u8, u8, u8)] = &[(1, 2, 1, 0), (2, 1, 1, 0), (3, 1, 1, 0)];
    let ycbcr_440: &[(u8, u8, u8, u8)] = &[(1, 1, 2, 0), (2, 1, 1, 0), (3, 1, 1, 0)];
    let ycbcr_420: &[(u8, u8, u8, u8)] = &[(1, 2, 2, 0), (2, 1, 1, 0), (3, 1, 1, 0)];
    let gray_1x1: &[(u8, u8, u8, u8)] = &[(1, 1, 1, 0)];
    let general_32: &[(u8, u8, u8, u8)] = &[(1, 3, 2, 0), (2, 2, 1, 0), (3, 2, 1, 0)];

    // Baseline SOF0 interleaved across 4:4:4, 4:2:2, 4:4:0, 4:2:0, Gray, and odd sizes.
    for &(w, h) in &[(1u16, 1u16), (7, 9), (9, 7), (15, 17), (17, 15), (65, 17)] {
        for &(comps, cs) in &[
            (ycbcr_444, ColorSpace::YCbCr),
            (ycbcr_422, ColorSpace::YCbCr),
            (ycbcr_440, ColorSpace::YCbCr),
            (ycbcr_420, ColorSpace::YCbCr),
            (gray_1x1, ColorSpace::Gray),
        ] {
            let blocks = make_blocks(&mut seed, w, h, comps);
            let jpg = build_seq_jpeg(0xC0, w, h, comps, &blocks, true, 0, &[]);
            assert_alloc_matches_into(&jpg, cs);
        }
    }

    // Extended sequential SOF1 with DRI restart markers and non-interleaved multi-scan SOF0.
    let blocks_420 = make_blocks(&mut seed, 33, 33, ycbcr_420);
    let sof1_dri = build_seq_jpeg(0xC1, 33, 33, ycbcr_420, &blocks_420, true, 2, &[]);
    assert_alloc_matches_into(&sof1_dri, ColorSpace::YCbCr);
    let sof0_planar = build_seq_jpeg(0xC0, 33, 33, ycbcr_420, &blocks_420, false, 0, &[]);
    assert_alloc_matches_into(&sof0_planar, ColorSpace::YCbCr);

    // Progressive SOF2 across 4:4:4, 4:2:2, and 4:2:0 at odd dimensions crossing 64-px tile.
    for &comps in &[ycbcr_444, ycbcr_422, ycbcr_420] {
        let blocks = make_blocks(&mut seed, 65, 19, comps);
        let prog = build_prog_jpeg(65, 19, comps, &blocks, &[]);
        assert_alloc_matches_into(&prog, ColorSpace::YCbCr);
    }

    // Non-dividing sampling factor 3:2 (exercises render_coeffs_general).
    let blocks_32 = make_blocks(&mut seed, 19, 13, general_32);
    let jpg_32 = build_seq_jpeg(0xC0, 19, 13, general_32, &blocks_32, false, 0, &[]);
    assert_alloc_matches_into(&jpg_32, ColorSpace::YCbCr);

    // CMYK and YCCK (both 1x1 stack path and 2x2:1x1:1x1:2x2 rolling-strip path, 10 blocks/MCU).
    let mut app14_0 = Vec::new();
    push_app14_adobe(&mut app14_0, 0);
    let mut app14_2 = Vec::new();
    push_app14_adobe(&mut app14_2, 2);
    let cmyk_1x1: &[(u8, u8, u8, u8)] = &[(1, 1, 1, 0), (2, 1, 1, 0), (3, 1, 1, 0), (4, 1, 1, 0)];
    let cmyk_4204: &[(u8, u8, u8, u8)] = &[(1, 2, 2, 0), (2, 1, 1, 0), (3, 1, 1, 0), (4, 2, 2, 0)];
    for &comps in &[cmyk_1x1, cmyk_4204] {
        let blocks = make_blocks(&mut seed, 17, 17, comps);
        let cmyk_jpg = build_seq_jpeg(0xC0, 17, 17, comps, &blocks, true, 0, &app14_0);
        assert_alloc_matches_into(&cmyk_jpg, ColorSpace::Cmyk);
        let ycck_jpg = build_seq_jpeg(0xC0, 17, 17, comps, &blocks, true, 0, &app14_2);
        assert_alloc_matches_into(&ycck_jpg, ColorSpace::Ycck);
    }

    // Adobe RGB (1x1 and 4:2:0).
    let rgb_blocks = make_blocks(&mut seed, 17, 17, ycbcr_420);
    let rgb_jpg = build_seq_jpeg(0xC0, 17, 17, ycbcr_420, &rgb_blocks, true, 0, &app14_0);
    assert_alloc_matches_into(&rgb_jpg, ColorSpace::Rgb);
}

#[test]
fn mid_scan_error_returns_err_and_respects_max_bytes() {
    let mut seed = 0x1357_9BDFu32;
    let lim = DecodeLimits::default();
    let ycbcr_420: &[(u8, u8, u8, u8)] = &[(1, 2, 2, 0), (2, 1, 1, 0), (3, 1, 1, 0)];

    // 33x33 4:2:0 (3x3 MCUs, 3 MCU rows) with DRI=1 so rows are appended before later MCUs fail.
    let blocks = make_blocks(&mut seed, 33, 33, ycbcr_420);
    let jpg = build_seq_jpeg(0xC0, 33, 33, ycbcr_420, &blocks, true, 1, &[]);
    let scan_start = find_first_scan_start(&jpg);
    let scan_len = jpg.len() - 2 - scan_start;

    // Truncated mid-scan (passes check_min_scan_bytes, fails during later MCU rows).
    let mid = &jpg[..scan_start + (scan_len * 3) / 4];
    assert!(decode_rgba8(mid, lim).is_err());
    assert!(decode_rgb8(mid, lim).is_err());
    assert!(decode_raw(mid, lim).is_err());

    // Missing trailing EOI after complete scan data.
    let no_eoi = &jpg[..jpg.len() - 2];
    assert_eq!(decode_rgba8(no_eoi, lim), Err(JpegError::UnexpectedEof));
    assert_eq!(decode_rgb8(no_eoi, lim), Err(JpegError::UnexpectedEof));
    assert_eq!(decode_raw(no_eoi, lim), Err(JpegError::UnexpectedEof));

    // Corrupted restart marker RST6 (after MCU 7 of 9, well past emitted MCU row 0).
    let mut bad_rst = jpg.clone();
    let rel = bad_rst[scan_start..bad_rst.len() - 2]
        .windows(2)
        .position(|pair| pair == [0xFF, 0xD6])
        .expect("RST6 marker present");
    bad_rst[scan_start + rel + 1] = 0xD7;
    for filter in [UpsampleFilter::Triangle, UpsampleFilter::Nearest] {
        let opts = DecodeOptions::new(lim).with_upsample(filter);
        assert!(matches!(
            decode_rgba8_with_options(&bad_rst, opts),
            Err(JpegError::InvalidRestartMarker { expected: 0xD6, found: Some(0xD7) })
        ));
    }

    // Truncated progressive SOF2 stream.
    let prog = build_prog_jpeg(33, 33, ycbcr_420, &blocks, &[]);
    assert!(decode_rgba8(&prog[..prog.len() - 4], lim).is_err());

    // Exact output max_bytes boundary for 65x33 4:2:0 RGBA8 (8580 B > 4130 B strip pool).
    let blocks_65 = make_blocks(&mut seed, 65, 33, ycbcr_420);
    let jpg_65 = build_seq_jpeg(0xC0, 65, 33, ycbcr_420, &blocks_65, true, 0, &[]);
    let out_len = 65 * 33 * 4;
    assert_eq!(
        decode_rgba8(&jpg_65, DecodeLimits::new(65, 33, 65 * 33, out_len - 1)),
        Err(JpegError::MemoryLimitExceeded { needed: Some(out_len), max: out_len - 1 })
    );
    let ok = decode_rgba8(&jpg_65, DecodeLimits::new(65, 33, 65 * 33, out_len))
        .expect("exact max_bytes succeeds");
    assert_eq!(ok.pixels.len(), out_len);
}

fn assert_streaming_parity(jpg: &[u8], expected_cs: ColorSpace) {
    let lim = DecodeLimits::default();
    let expected_rgb = decode_rgb8(jpg, lim).expect("decode_rgb8");
    let stride = expected_rgb.info.width as usize * 3;
    let mut streamed = Vec::with_capacity(expected_rgb.pixels.len());
    let mut row_count = 0usize;
    let row_info = decode_rgb8_rows(jpg, lim, |row| {
        assert_eq!(row.len(), stride);
        streamed.extend_from_slice(row);
        row_count += 1;
        Ok(())
    })
    .expect("decode_rgb8_rows");
    assert_eq!(row_count, expected_rgb.info.height as usize);
    assert_eq!(streamed, expected_rgb.pixels);
    assert_eq!(
        (row_info.width, row_info.height, row_info.color_space),
        (expected_rgb.info.width, expected_rgb.info.height, expected_cs)
    );
    assert_eq!(row_info.icc_profile, None);
    assert_eq!(row_info.exif, None);

    let near_opts = DecodeOptions::new(lim).with_upsample(UpsampleFilter::Nearest);
    let expected_near = decode_rgb8_with_options(jpg, near_opts).expect("decode_rgb8 nearest");
    let mut near_streamed = Vec::with_capacity(expected_near.pixels.len());
    decode_rows(jpg, near_opts, OutputFormat::Rgb8, |row| {
        assert_eq!(row.len(), stride);
        near_streamed.extend_from_slice(row);
        Ok(())
    })
    .expect("decode_rows nearest");
    assert_eq!(near_streamed, expected_near.pixels);

    let expected_rgba = decode_rgba8(jpg, lim).expect("decode_rgba8");
    let pixels = decode_rgba8_pixels(jpg, lim).expect("decode_rgba8_pixels");
    assert_eq!(pixels, expected_rgba.pixels);
}

#[test]
fn decode_rgb8_rows_and_rgba8_pixels_match_full_decode_across_modes_and_sizes() {
    let mut seed = 0xCAFE_BABEu32;
    let ycbcr_444: &[(u8, u8, u8, u8)] = &[(1, 1, 1, 0), (2, 1, 1, 0), (3, 1, 1, 0)];
    let ycbcr_422: &[(u8, u8, u8, u8)] = &[(1, 2, 1, 0), (2, 1, 1, 0), (3, 1, 1, 0)];
    let ycbcr_420: &[(u8, u8, u8, u8)] = &[(1, 2, 2, 0), (2, 1, 1, 0), (3, 1, 1, 0)];
    let gray_1x1: &[(u8, u8, u8, u8)] = &[(1, 1, 1, 0)];
    let general_32: &[(u8, u8, u8, u8)] = &[(1, 3, 2, 0), (2, 2, 1, 0), (3, 2, 1, 0)];

    // Cover exact multiples, partial MCU rows/cols, and the 256-byte row-tile/heap threshold (85 vs 86).
    for &(w, h) in &[(1u16, 1u16), (8, 8), (13, 11), (17, 9), (16, 16), (85, 9), (86, 11)] {
        for &(comps, cs) in &[
            (ycbcr_444, ColorSpace::YCbCr),
            (ycbcr_422, ColorSpace::YCbCr),
            (ycbcr_420, ColorSpace::YCbCr),
            (gray_1x1, ColorSpace::Gray),
        ] {
            let blocks = make_blocks(&mut seed, w, h, comps);
            let jpg = build_seq_jpeg(0xC0, w, h, comps, &blocks, true, 0, &[]);
            assert_streaming_parity(&jpg, cs);
        }
    }

    for &comps in &[ycbcr_444, ycbcr_422, ycbcr_420] {
        let blocks = make_blocks(&mut seed, 86, 19, comps);
        let prog = build_prog_jpeg(86, 19, comps, &blocks, &[]);
        assert_streaming_parity(&prog, ColorSpace::YCbCr);
    }

    let blocks_32 = make_blocks(&mut seed, 19, 13, general_32);
    let jpg_32 = build_seq_jpeg(0xC0, 19, 13, general_32, &blocks_32, false, 0, &[]);
    assert_streaming_parity(&jpg_32, ColorSpace::YCbCr);

    let mut app14_0 = Vec::new();
    push_app14_adobe(&mut app14_0, 0);
    let mut app14_2 = Vec::new();
    push_app14_adobe(&mut app14_2, 2);
    let cmyk_1x1: &[(u8, u8, u8, u8)] = &[(1, 1, 1, 0), (2, 1, 1, 0), (3, 1, 1, 0), (4, 1, 1, 0)];
    let cmyk_blocks = make_blocks(&mut seed, 13, 11, cmyk_1x1);
    let cmyk_jpg = build_seq_jpeg(0xC0, 13, 11, cmyk_1x1, &cmyk_blocks, true, 0, &app14_0);
    assert_streaming_parity(&cmyk_jpg, ColorSpace::Cmyk);
    let ycck_jpg = build_seq_jpeg(0xC0, 13, 11, cmyk_1x1, &cmyk_blocks, true, 0, &app14_2);
    assert_streaming_parity(&ycck_jpg, ColorSpace::Ycck);

    // Tight 1x1 byte budgets succeed because 1x1 band allocates min(h, 8) rows.
    let one_blocks = make_blocks(&mut seed, 1, 1, ycbcr_444);
    let one_jpg = build_seq_jpeg(0xC0, 1, 1, ycbcr_444, &one_blocks, true, 0, &[]);
    let one_px = decode_rgba8_pixels(&one_jpg, DecodeLimits::new(1, 1, 1, 4)).expect("1x1 rgba8");
    assert_eq!(one_px.len(), 4);
    let mut one_seen = 0usize;
    decode_rgb8_rows(&one_jpg, DecodeLimits::new(1, 1, 1, 3), |_| {
        one_seen += 1;
        Ok(())
    })
    .expect("1x1 rgb8 rows");
    assert_eq!(one_seen, 1);

    // Embedded EXIF/ICC is skipped by `decode_rgb8_rows` while retained by `decode_rgb8`.
    let mut meta = Vec::new();
    push_seg(&mut meta, 0xE1, b"Exif\0\0II*\0");
    let mut icc_seg = b"ICC_PROFILE\0".to_vec();
    icc_seg.extend_from_slice(&[1, 1, 0xAA, 0xBB]);
    push_seg(&mut meta, 0xE2, &icc_seg);
    let meta_blocks = make_blocks(&mut seed, 13, 11, ycbcr_444);
    let meta_jpg = build_seq_jpeg(0xC0, 13, 11, ycbcr_444, &meta_blocks, true, 0, &meta);
    let full = decode_rgb8(&meta_jpg, DecodeLimits::default()).expect("full meta decode");
    assert!(full.info.exif.is_some() && full.info.icc_profile.is_some());
    assert_streaming_parity(&meta_jpg, ColorSpace::YCbCr);
}

#[test]
fn decode_rgb8_rows_aborts_immediately_on_callback_error_and_propagates_eof() {
    let mut seed = 0x0BAD_F00Du32;
    let lim = DecodeLimits::default();
    let ycbcr_444: &[(u8, u8, u8, u8)] = &[(1, 1, 1, 0), (2, 1, 1, 0), (3, 1, 1, 0)];
    let ycbcr_420: &[(u8, u8, u8, u8)] = &[(1, 2, 2, 0), (2, 1, 1, 0), (3, 1, 1, 0)];
    let general_32: &[(u8, u8, u8, u8)] = &[(1, 3, 2, 0), (2, 2, 1, 0), (3, 2, 1, 0)];

    let jpg_1x1 = build_seq_jpeg(0xC0, 13, 25, ycbcr_444, &make_blocks(&mut seed, 13, 25, ycbcr_444), true, 0, &[]);
    let jpg_420 = build_seq_jpeg(0xC0, 86, 49, ycbcr_420, &make_blocks(&mut seed, 86, 49, ycbcr_420), true, 0, &[]);
    let jpg_prog = build_prog_jpeg(17, 25, ycbcr_420, &make_blocks(&mut seed, 17, 25, ycbcr_420), &[]);
    let jpg_32 = build_seq_jpeg(0xC0, 19, 13, general_32, &make_blocks(&mut seed, 19, 13, general_32), false, 0, &[]);

    let cases: [(&[u8], &[usize]); 4] = [
        (jpg_1x1.as_slice(), &[0, 3, 10]),
        (jpg_420.as_slice(), &[0, 5, 17]),
        (jpg_prog.as_slice(), &[0, 4]),
        (jpg_32.as_slice(), &[0, 2]),
    ];
    for (jpg, stop_rows) in cases {
        for &stop_at in stop_rows {
            let mut seen = 0usize;
            let err = decode_rgb8_rows(jpg, lim, |_| {
                let idx = seen;
                seen += 1;
                if idx == stop_at { Err(JpegError::OutOfMemory) } else { Ok(()) }
            })
            .expect_err("callback abort must return Err");
            assert_eq!(err, JpegError::OutOfMemory);
            assert_eq!(seen, stop_at + 1, "decoder must stop immediately after row {stop_at}");
        }
    }

    for jpg in [&jpg_1x1, &jpg_420] {
        let no_eoi = &jpg[..jpg.len() - 2];
        assert_eq!(decode_rgba8_pixels(no_eoi, lim), Err(JpegError::UnexpectedEof));
        assert_eq!(decode_rgb8_rows(no_eoi, lim, |_| Ok(())), Err(JpegError::UnexpectedEof));
    }
}

fn make_mixed_blocks(seed: &mut u32, w: u16, h: u16, comps: &[(u8, u8, u8, u8)]) -> Vec<Vec<[i16; 64]>> {
    let mut all = make_blocks(seed, w, h, comps);
    for grid in &mut all {
        for (idx, block) in grid.iter_mut().enumerate() {
            if idx % 3 == 0 {
                block[1..].fill(0);
            }
        }
    }
    all
}

fn ref_general_raw(
    w: u16,
    h: u16,
    comps: &[(u8, u8, u8, u8)],
    blocks: &[Vec<[i16; 64]>],
    filter: UpsampleFilter,
) -> Vec<u8> {
    let (w, h, nc) = (usize::from(w), usize::from(h), comps.len());
    let max_h = comps.iter().map(|c| usize::from(c.1)).max().unwrap();
    let max_v = comps.iter().map(|c| usize::from(c.2)).max().unwrap();
    let (mcus_x, mcus_y) = (w.div_ceil(max_h * 8), h.div_ceil(max_v * 8));
    let q = [1u16; 64];
    let (mut planes, mut strides, mut sizes) = (Vec::new(), Vec::new(), Vec::new());
    for (ci, &(_, hs, vs, _)) in comps.iter().enumerate() {
        let (pbx, pby) = (mcus_x * usize::from(hs), mcus_y * usize::from(vs));
        let stride = pbx * 8;
        let mut plane = vec![0u8; stride * pby * 8];
        for by in 0..pby {
            for bx in 0..pbx {
                let dst = &mut plane[by * 8 * stride + bx * 8..];
                idct_8x8(&blocks[ci][by * pbx + bx], &q, dst, stride);
            }
        }
        planes.push(plane);
        strides.push(stride);
        sizes.push(((w * usize::from(hs)).div_ceil(max_h), (h * usize::from(vs)).div_ceil(max_v)));
    }
    let tap = |pos: usize, samp: usize, max_s: usize, len: usize| -> (usize, usize, u64) {
        let (den, num) = ((2 * max_s) as i64, (2 * pos as i64 + 1) * (samp as i64) - (max_s as i64));
        if num <= 0 {
            return (0, 0, 0);
        }
        let i0 = (num / den) as usize;
        (i0.min(len - 1), (i0 + 1).min(len - 1), (num % den) as u64)
    };
    let (den_x, den_y) = ((2 * max_h) as u64, (2 * max_v) as u64);
    let (denom, half) = (den_x * den_y, (den_x * den_y) / 2);
    let mut out = Vec::with_capacity(w * h * nc);
    let mut row_vals = vec![vec![0u8; w]; nc];
    for y in 0..h {
        for (ci, &(_, hs, vs, _)) in comps.iter().enumerate() {
            let (hi, vi) = (usize::from(hs), usize::from(vs));
            let ((cw, ch), stride, plane) = (sizes[ci], strides[ci], &planes[ci]);
            if filter == UpsampleFilter::Nearest {
                let row = &plane[(y * vi / max_v).min(ch - 1) * stride..][..cw];
                for x in 0..w {
                    row_vals[ci][x] = row[(x * hi / max_h).min(cw - 1)];
                }
                continue;
            }
            let (y0, y1, fy) = tap(y, vi, max_v, ch);
            let (wy0, r0, r1) = (den_y - fy, &plane[y0 * stride..][..cw], &plane[y1 * stride..][..cw]);
            for x in 0..w {
                let (x0, x1, fx) = tap(x, hi, max_h, cw);
                let wx0 = den_x - fx;
                let top = u64::from(r0[x0]) * wx0 + u64::from(r0[x1]) * fx;
                let bot = u64::from(r1[x0]) * wx0 + u64::from(r1[x1]) * fx;
                row_vals[ci][x] = ((top * wy0 + bot * fy + half) / denom) as u8;
            }
        }
        for x in 0..w {
            for row in &row_vals {
                out.push(row[x]);
            }
        }
    }
    out
}

#[test]
fn general_ratio_streaming_matches_full_plane_reference_and_sinks() {
    let mut seed = 0x2468_ACE1u32;
    let ratios: [&[(u8, u8, u8, u8)]; 7] = [
        &[(1, 3, 2, 0), (2, 2, 1, 0), (3, 2, 1, 0)],
        &[(1, 3, 3, 0), (2, 2, 2, 0), (3, 2, 2, 0)],
        &[(1, 4, 4, 0), (2, 3, 3, 0), (3, 3, 3, 0)],
        &[(1, 3, 1, 0), (2, 2, 2, 0), (3, 2, 2, 0)],
        &[(1, 4, 2, 0), (2, 3, 1, 0), (3, 3, 1, 0)],
        &[(1, 1, 3, 0), (2, 2, 2, 0), (3, 2, 2, 0)],
        &[(1, 3, 2, 0), (2, 3, 2, 0), (3, 2, 1, 0)],
    ];
    for comps in ratios {
        for &(w, h) in &[(1u16, 1u16), (7, 9), (8, 8), (9, 17), (15, 16), (17, 33)] {
            let blocks = make_mixed_blocks(&mut seed, w, h, comps);
            let jpg = build_seq_jpeg(0xC0, w, h, comps, &blocks, false, 0, &[]);
            for filter in [UpsampleFilter::Triangle, UpsampleFilter::Nearest] {
                let opts = DecodeOptions::new(DecodeLimits::default()).with_upsample(filter);
                let got = decode_raw_with_options(&jpg, opts).expect("general raw").pixels;
                assert_eq!(got, ref_general_raw(w, h, comps, &blocks, filter), "{w}x{h} {filter:?}");
            }
            assert_alloc_matches_into(&jpg, ColorSpace::YCbCr);
            assert_streaming_parity(&jpg, ColorSpace::YCbCr);
        }
    }
    // Progressive SOF2 (sum(h*v) <= 10 for interleaved DC-first) across 64x64 and 86x29 callback.
    let prog_ratios: [&[(u8, u8, u8, u8)]; 3] = [
        &[(1, 3, 2, 0), (2, 2, 1, 0), (3, 2, 1, 0)],
        &[(1, 3, 1, 0), (2, 2, 1, 0), (3, 1, 1, 0)],
        &[(1, 1, 3, 0), (2, 1, 2, 0), (3, 1, 1, 0)],
    ];
    for comps in prog_ratios {
        for &(w, h) in &[(64u16, 64u16), (86, 29)] {
            let blocks = make_mixed_blocks(&mut seed, w, h, comps);
            let prog = build_prog_jpeg(w, h, comps, &blocks, &[]);
            for filter in [UpsampleFilter::Triangle, UpsampleFilter::Nearest] {
                let opts = DecodeOptions::new(DecodeLimits::default()).with_upsample(filter);
                let got = decode_raw_with_options(&prog, opts).expect("prog general raw").pixels;
                assert_eq!(got, ref_general_raw(w, h, comps, &blocks, filter));
            }
            assert_streaming_parity(&prog, ColorSpace::YCbCr);
        }
    }
    // 4-component CMYK/YCCK 3x2:2x1:2x1:3x2 and tight coefficient budget boundary.
    let (mut app14_0, mut app14_2) = (Vec::new(), Vec::new());
    push_app14_adobe(&mut app14_0, 0);
    push_app14_adobe(&mut app14_2, 2);
    let cmyk_32: &[(u8, u8, u8, u8)] = &[(1, 3, 2, 0), (2, 2, 1, 0), (3, 2, 1, 0), (4, 3, 2, 0)];
    let cb = make_mixed_blocks(&mut seed, 17, 25, cmyk_32);
    let cmyk_jpg = build_seq_jpeg(0xC0, 17, 25, cmyk_32, &cb, false, 0, &app14_0);
    let raw_cmyk = decode_raw(&cmyk_jpg, DecodeLimits::default()).expect("cmyk 3:2").pixels;
    assert_eq!(raw_cmyk, ref_general_raw(17, 25, cmyk_32, &cb, UpsampleFilter::Triangle));
    assert_streaming_parity(&cmyk_jpg, ColorSpace::Cmyk);
    assert_streaming_parity(&build_seq_jpeg(0xC0, 17, 25, cmyk_32, &cb, false, 0, &app14_2), ColorSpace::Ycck);
    // 49x49 3x2:2x1:2x1 coeff buffer = (9*8 + 6*4 + 6*4) * 128 = 15,360 B (out = 7,203 B).
    let g32 = ratios[0];
    let jpg49 = build_seq_jpeg(0xC0, 49, 49, g32, &make_mixed_blocks(&mut seed, 49, 49, g32), false, 0, &[]);
    assert_eq!(
        decode_raw(&jpg49, DecodeLimits::new(49, 49, 49 * 49, 15_359)),
        Err(JpegError::MemoryLimitExceeded { needed: Some(15_360), max: 15_359 })
    );
    assert!(decode_raw(&jpg49, DecodeLimits::new(49, 49, 49 * 49, 15_360)).is_ok());
    assert!(decode_rgb8_rows(&jpg49, DecodeLimits::new(49, 49, 49 * 49, 15_360), |_| Ok(())).is_ok());
}

#[test]
fn sequential_1x1_unzeroed_band_and_row_scratch_callback_parity() {
    let (mut seed, lim, empty): (u32, DecodeLimits, &[u8]) = (0x9E37_79B9, DecodeLimits::default(), &[]);
    let gray: &[(u8, u8, u8, u8)] = &[(1, 1, 1, 0)];
    let y444: &[(u8, u8, u8, u8)] = &[(1, 1, 1, 0), (2, 1, 1, 0), (3, 1, 1, 0)];
    let cmyk: &[(u8, u8, u8, u8)] = &[(1, 1, 1, 0), (2, 1, 1, 0), (3, 1, 1, 0), (4, 1, 1, 0)];
    let y420: &[(u8, u8, u8, u8)] = &[(1, 2, 2, 0), (2, 1, 1, 0), (3, 1, 1, 0)];
    let y422: &[(u8, u8, u8, u8)] = &[(1, 2, 1, 0), (2, 1, 1, 0), (3, 1, 1, 0)];
    let y440: &[(u8, u8, u8, u8)] = &[(1, 1, 2, 0), (2, 1, 1, 0), (3, 1, 1, 0)];
    let (mut app14_0, mut app14_2) = (Vec::new(), Vec::new());
    push_app14_adobe(&mut app14_0, 0);
    push_app14_adobe(&mut app14_2, 2);

    // h == 1 exercises direct-append (`band_rows == 0`) for Append and 1-row band for Callback.
    for &w in &[1u16, 7, 8, 9, 17, 65, 86, 257] {
        for &(comps, cs, pfx) in &[
            (gray, ColorSpace::Gray, empty),
            (y444, ColorSpace::YCbCr, empty),
            (y444, ColorSpace::Rgb, app14_0.as_slice()),
            (cmyk, ColorSpace::Cmyk, app14_0.as_slice()),
            (cmyk, ColorSpace::Ycck, app14_2.as_slice()),
        ] {
            let jpg = build_seq_jpeg(0xC0, w, 1, comps, &make_mixed_blocks(&mut seed, w, 1, comps), true, 0, pfx);
            assert_alloc_matches_into(&jpg, cs);
            assert_streaming_parity(&jpg, cs);
        }
    }
    // Multi-row 1x1 crossing band 0 -> band 1+ and partial bottom bands.
    for &(w, h) in &[(1u16, 2u16), (7, 7), (8, 8), (9, 9), (17, 15), (16, 16), (17, 17), (86, 33)] {
        for &(comps, cs) in &[(gray, ColorSpace::Gray), (y444, ColorSpace::YCbCr)] {
            let jpg = build_seq_jpeg(0xC0, w, h, comps, &make_mixed_blocks(&mut seed, w, h, comps), true, 0, empty);
            assert_alloc_matches_into(&jpg, cs);
            assert_streaming_parity(&jpg, cs);
        }
    }
    // RowScratch unzeroed callback row crossing the 256-byte tile threshold across formats.
    for &(w, fmt, comps, prog) in &[
        (64u16, OutputFormat::Rgba8, y420, false),
        (65, OutputFormat::Rgba8, y420, false),
        (85, OutputFormat::Rgb8, y422, false),
        (86, OutputFormat::Rgb8, y422, false),
        (86, OutputFormat::Rgb8, y440, false),
        (256, OutputFormat::Raw, gray, true),
        (257, OutputFormat::Raw, gray, true),
    ] {
        let b = make_mixed_blocks(&mut seed, w, 9, comps);
        let jpg = if prog { build_prog_jpeg(w, 9, comps, &b, empty) } else { build_seq_jpeg(0xC0, w, 9, comps, &b, true, 0, empty) };
        let mut streamed = Vec::new();
        decode_rows(&jpg, DecodeOptions::new(lim), fmt, |row| { streamed.extend_from_slice(row); Ok(()) }).expect("decode_rows");
        let expected = match fmt {
            OutputFormat::Rgba8 => decode_rgba8(&jpg, lim).unwrap().pixels,
            OutputFormat::Rgb8 => decode_rgb8(&jpg, lim).unwrap().pixels,
            OutputFormat::Raw => decode_raw(&jpg, lim).unwrap().pixels,
        };
        assert_eq!(streamed, expected, "w={w} fmt={fmt:?}");
    }
    // Exact max_bytes boundaries, bad restart marker, truncation, and callback abort across bands.
    let j86x1 = build_seq_jpeg(0xC0, 86, 1, y444, &make_mixed_blocks(&mut seed, 86, 1, y444), true, 0, empty);
    assert_eq!(decode_rgba8(&j86x1, DecodeLimits::new(86, 1, 86, 343)), Err(JpegError::MemoryLimitExceeded { needed: Some(344), max: 343 }));
    assert_eq!(decode_rgba8(&j86x1, DecodeLimits::new(86, 1, 86, 344)).unwrap().pixels.len(), 344);
    assert!(decode_rgba8(&j86x1[..j86x1.len() - 4], lim).is_err());
    let mut seen = 0usize;
    assert_eq!(decode_rgb8_rows(&j86x1, lim, |_| { seen += 1; Err(JpegError::OutOfMemory) }), Err(JpegError::OutOfMemory));
    assert_eq!(seen, 1);
    let mut bad = build_seq_jpeg(0xC0, 17, 17, y444, &make_mixed_blocks(&mut seed, 17, 17, y444), true, 2, empty);
    let start = find_first_scan_start(&bad);
    let rel = bad[start..bad.len() - 2].windows(2).position(|p| p == [0xFF, 0xD0]).unwrap();
    bad[start + rel + 1] = 0xD1;
    assert!(matches!(decode_rgba8(&bad, lim), Err(JpegError::InvalidRestartMarker { expected: 0xD0, found: Some(0xD1) })));
    let g32: &[(u8, u8, u8, u8)] = &[(1, 3, 2, 0), (2, 2, 1, 0), (3, 2, 1, 0)];
    let j32 = build_seq_jpeg(0xC0, 17, 25, g32, &make_mixed_blocks(&mut seed, 17, 25, g32), false, 0, empty);
    for &stop in &[0usize, 7, 8, 9, 15, 16] {
        let mut count = 0usize;
        let err = decode_rgb8_rows(&j32, lim, |_| { let i = count; count += 1; if i == stop { Err(JpegError::OutOfMemory) } else { Ok(()) } }).unwrap_err();
        assert_eq!((err, count), (JpegError::OutOfMemory, stop + 1));
    }
}
