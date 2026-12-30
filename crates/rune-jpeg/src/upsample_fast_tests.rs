//! Bit-exact unit tests for fused `4:2:0`/`4:2:2` `YCbCr` upsampling, division-free general
//! integer upsampling, `RECIP_U32`, and hoisted Huffman-table resolution in
//! `decode_scan_into_coeffs` (strictly `#![no_std]` + `alloc`).

use alloc::vec;
use alloc::vec::Vec;

use super::{
    FUSED_TILE_PIXELS, FusedYCbCr, OutputFormat, RECIP_U32, UpsampleFilter, YCbCrH2Row,
    append_ycbcr_h2_row, clamp_u8, convert_row, convert_ycbcr_h2_row, sample_general_row,
    upsample_integer_general_fancy, upsample_row_integer, ycbcr_chroma_deltas, ycbcr_to_rgb,
};
use crate::error::{DecodeLimits, JpegError};
use crate::huffman::{BitReader, HuffmanTable};
use crate::info::{
    ColorSpace, ComponentInfo, Encoding, FrameHeader, MAX_COMPONENTS, ScanComponent, ScanHeader,
};
use crate::render::{RowSink, StripBuffers, run_rolling_strips};
use crate::scan::decode_scan_into_coeffs;

fn next_u64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn fill_random(state: &mut u64, buf: &mut [u8]) {
    for slot in buf {
        *slot = (next_u64(state) >> 24) as u8;
    }
}

fn make_frame(w: u32, h: u32, comps: &[(u8, u8, u8)], encoding: Encoding) -> FrameHeader {
    let mut arr = [ComponentInfo::default(); MAX_COMPONENTS];
    let (mut max_h, mut max_v) = (1usize, 1usize);
    for (slot, &(id, hs, vs)) in arr.iter_mut().zip(comps) {
        *slot = ComponentInfo { id, h_samp: hs, v_samp: vs, quant_table: 0 };
        max_h = max_h.max(usize::from(hs));
        max_v = max_v.max(usize::from(vs));
    }
    FrameHeader {
        encoding,
        precision: 8,
        width: w,
        height: h,
        num_components: comps.len(),
        components: arr,
        max_h,
        max_v,
        mcus_x: (w as usize).div_ceil(max_h * 8),
        mcus_y: (h as usize).div_ceil(max_v * 8),
    }
}

fn fill_deterministic_strip(my: usize, frame: &FrameHeader, strip: &mut StripBuffers, seed: u64) {
    for ci in 0..frame.num_components {
        let mut st = seed ^ ((my as u64 + 1) << 32) ^ (ci as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let len = strip.strides[ci] * strip.heights[ci];
        fill_random(&mut st, &mut strip.planes[ci][..len]);
    }
}

fn ref_general_fancy(cur: &[u8], near: &[u8], cw: usize, w: usize, rx: usize, ry: usize, y: usize) -> Vec<u8> {
    let den_y = (2 * ry) as u32;
    let w_near = if ry <= 1 { 0u32 } else { (2 * (y % ry) as u32 + 1).abs_diff(ry as u32) };
    let w_cur = den_y - w_near;
    let vs = |ix: usize| u32::from(cur[ix]) * w_cur + u32::from(near[ix]) * w_near;
    let (last_x, den_x) = (cw - 1, (2 * rx) as i64);
    let denom = u64::from(den_y) * (den_x as u64);
    let half = denom / 2;
    let mut out = vec![0u8; w];
    for (x, slot) in out.iter_mut().enumerate() {
        let num = (2 * x as i64 + 1) - (rx as i64);
        let (x0, x1, fx) = if num <= 0 {
            (0usize, 0usize, 0u64)
        } else {
            let i0 = (num / den_x) as usize;
            (i0.min(last_x), (i0 + 1).min(last_x), (num % den_x) as u64)
        };
        let acc = u64::from(vs(x0)) * ((den_x as u64) - fx) + u64::from(vs(x1)) * fx;
        *slot = ((acc + half) / denom) as u8;
    }
    out
}

fn ref_sample_general(
    r0: &[u8],
    r1: &[u8],
    fy: u64,
    cw: usize,
    hs: usize,
    mh: usize,
    mv: usize,
    w: usize,
    filter: UpsampleFilter,
) -> Vec<u8> {
    let last_x = cw - 1;
    let mut out = vec![0u8; w];
    if filter == UpsampleFilter::Nearest {
        for (x, slot) in out.iter_mut().enumerate() {
            *slot = r0[(x * hs / mh).min(last_x)];
        }
        return out;
    }
    let (den_x, den_y) = ((2 * mh) as i64, (2 * mv) as u64);
    let (wy0, denom) = (den_y - fy, (den_x as u64) * den_y);
    let half = denom / 2;
    for (x, slot) in out.iter_mut().enumerate() {
        let num_x = (2 * x as i64 + 1) * (hs as i64) - (mh as i64);
        let (x0, x1, fx) = if num_x <= 0 {
            (0usize, 0usize, 0u64)
        } else {
            let i0 = (num_x / den_x) as usize;
            (i0.min(last_x), (i0 + 1).min(last_x), (num_x % den_x) as u64)
        };
        let wx0 = (den_x as u64) - fx;
        let top = u64::from(r0[x0]) * wx0 + u64::from(r0[x1]) * fx;
        let bot = u64::from(r1[x0]) * wx0 + u64::from(r1[x1]) * fx;
        *slot = ((top * wy0 + bot * fy + half) / denom) as u8;
    }
    out
}

#[test]
fn ycbcr_chroma_deltas_matches_bt601_reference() {
    for cb in 0u8..=255 {
        for cr in 0u8..=255 {
            let (cbi, cri) = (i32::from(cb) - 128, i32::from(cr) - 128);
            let (dr, dg, db) = ycbcr_chroma_deltas(cb, cr);
            for y in [0u8, 1, 16, 63, 127, 128, 191, 235, 254, 255] {
                let yi = i32::from(y);
                let exp = [
                    (yi + ((91_881 * cri + 32_768) >> 16)).clamp(0, 255) as u8,
                    (yi + ((-22_554 * cbi - 46_802 * cri + 32_768) >> 16)).clamp(0, 255) as u8,
                    (yi + ((116_130 * cbi + 32_768) >> 16)).clamp(0, 255) as u8,
                ];
                let got = [clamp_u8(yi + dr), clamp_u8(yi + dg), clamp_u8(yi + db)];
                assert_eq!(got, exp, "y={y} cb={cb} cr={cr}");
                assert_eq!(ycbcr_to_rgb(y, cb, cr), exp, "y={y} cb={cb} cr={cr}");
            }
        }
    }
}

#[test]
fn recip_u32_exact_for_all_denoms_and_accumulators() {
    for d in 1usize..=64 {
        let (r, du) = (RECIP_U32[d], d as u64);
        let half = du / 2;
        for acc in 0u64..=(255 * du) {
            let n = acc + half;
            let got = n.checked_mul(r).expect("no u64 overflow") >> 32;
            assert_eq!(got, n / du, "d={d} acc={acc}");
            assert!(got <= 255, "d={d} acc={acc} got={got}");
        }
    }
}

#[test]
fn fused_h2_matches_unfused_all_widths_and_modes() {
    let mut rng = 0x5234_3441_CAFE_BABEu64;
    let widths = [1usize, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 63, 64, 65, 255, 256, 257, 258, 513];
    let modes = [
        (FusedYCbCr::H2Nearest, UpsampleFilter::Nearest, 2usize),
        (FusedYCbCr::H2V1Triangle, UpsampleFilter::Triangle, 1usize),
        (FusedYCbCr::H2V2Triangle, UpsampleFilter::Triangle, 2usize),
    ];

    let empty = YCbCrH2Row { y: &[], cb_cur: &[], cb_near: &[], cr_cur: &[], cr_near: &[], comp_w: 0 };
    let mut sentinel = [0xEEu8; 8];
    let mut appended = vec![0x11u8, 0x22];
    let mut tile = [0xA5u8; FUSED_TILE_PIXELS * 4];
    for (mode, _, _) in modes {
        convert_ycbcr_h2_row(mode, true, empty, 0, &mut sentinel);
        append_ycbcr_h2_row(mode, false, empty, 0, &mut tile, &mut appended);
    }
    assert_eq!(sentinel, [0xEEu8; 8]);
    assert_eq!(appended, [0x11u8, 0x22]);

    // `comp_w == 1` (`w = 1, 2`) rounding bias (+8 on both pixels for h2v2, hitting `v0 % 4 == 2`).
    for near in 0u8..=3 {
        let (cb_c, cb_n, cr_c, cr_n, yr) = ([1u8], [near], [0u8], [near], [100u8, 180u8]);
        let row = YCbCrH2Row { y: &yr, cb_cur: &cb_c, cb_near: &cb_n, cr_cur: &cr_c, cr_near: &cr_n, comp_w: 1 };
        for w in [1usize, 2] {
            let (mut ucb, mut ucr, mut exp, mut got) = ([0u8; 2], [0u8; 2], [0u8; 8], [0x5Au8; 8]);
            upsample_row_integer(&cb_c, &cb_n, 1, w, 2, 2, 0, UpsampleFilter::Triangle, &mut ucb);
            upsample_row_integer(&cr_c, &cr_n, 1, w, 2, 2, 0, UpsampleFilter::Triangle, &mut ucr);
            convert_row(ColorSpace::YCbCr, OutputFormat::Rgba8, &[&yr[..w], &ucb[..w], &ucr[..w], &[]], w, &mut exp[..w * 4]);
            convert_ycbcr_h2_row(FusedYCbCr::H2V2Triangle, true, row, w, &mut got[..w * 4]);
            assert_eq!(&got[..w * 4], &exp[..w * 4], "near={near} w={w}");
        }
    }

    for w in widths {
        let comp_w = w.div_ceil(2);
        let (y_stride, c_stride) = (w.div_ceil(16) * 16, comp_w.div_ceil(8) * 8);
        let (mut y_row, mut cb_cur, mut cb_near) = (vec![0u8; y_stride], vec![0u8; c_stride], vec![0u8; c_stride]);
        let (mut cr_cur, mut cr_near) = (vec![0u8; c_stride], vec![0u8; c_stride]);
        for pat in 0..3 {
            if pat == 0 {
                fill_random(&mut rng, &mut y_row);
                fill_random(&mut rng, &mut cb_cur);
                fill_random(&mut rng, &mut cb_near);
                fill_random(&mut rng, &mut cr_cur);
                fill_random(&mut rng, &mut cr_near);
            } else if pat == 1 {
                cb_near.copy_from_slice(&cb_cur);
                cr_near.copy_from_slice(&cr_cur);
            } else {
                for (i, s) in y_row.iter_mut().enumerate() {
                    *s = if i & 1 == 0 { 0 } else { 255 };
                }
                for i in 0..c_stride {
                    cb_cur[i] = [0, 128, 255][i % 3];
                    cb_near[i] = [255, 1, 127][i % 3];
                    cr_cur[i] = [255, 0, 128][i % 3];
                    cr_near[i] = [1, 254, 127][i % 3];
                }
            }
            for (mode, filter, ry) in modes {
                let (mut ucb, mut ucr) = (vec![0u8; w], vec![0u8; w]);
                upsample_row_integer(&cb_cur, &cb_near, comp_w, w, 2, ry, 0, filter, &mut ucb);
                upsample_row_integer(&cr_cur, &cr_near, comp_w, w, 2, ry, 0, filter, &mut ucr);
                let planes: [&[u8]; 4] = [&y_row[..w], &ucb, &ucr, &[]];
                let row = YCbCrH2Row {
                    y: &y_row,
                    cb_cur: &cb_cur,
                    cb_near: if mode == FusedYCbCr::H2V2Triangle { &cb_near } else { &[] },
                    cr_cur: &cr_cur,
                    cr_near: if mode == FusedYCbCr::H2V2Triangle { &cr_near } else { &[] },
                    comp_w,
                };
                for (fmt, rgba, bpp) in [(OutputFormat::Rgba8, true, 4usize), (OutputFormat::Rgb8, false, 3)] {
                    let (mut exp, mut got_s) = (vec![0u8; w * bpp], vec![0x5Au8; w * bpp]);
                    convert_row(ColorSpace::YCbCr, fmt, &planes, w, &mut exp);
                    convert_ycbcr_h2_row(mode, rgba, row, w, &mut got_s);
                    assert_eq!(got_s, exp, "slice w={w} pat={pat} mode={mode:?} rgba={rgba}");
                    tile.fill(0xA5);
                    let mut got_a = Vec::with_capacity(w * bpp);
                    append_ycbcr_h2_row(mode, rgba, row, w, &mut tile, &mut got_a);
                    assert_eq!(got_a, exp, "append w={w} pat={pat} mode={mode:?} rgba={rgba}");
                }
            }
        }
    }
}

#[test]
fn rolling_strips_fused_matches_callback_across_mcu_boundaries() {
    let lim = DecodeLimits::default();
    let cases: &[(&[(u8, u8, u8)], ColorSpace)] = &[
        (&[(1, 2, 2), (2, 1, 1), (3, 1, 1)], ColorSpace::YCbCr),
        (&[(1, 2, 1), (2, 1, 1), (3, 1, 1)], ColorSpace::YCbCr),
        (&[(1, 4, 2), (2, 2, 1), (3, 2, 1)], ColorSpace::YCbCr),
        (&[(1, 1, 2), (2, 1, 1), (3, 1, 1)], ColorSpace::YCbCr),
        (&[(1, 2, 2), (2, 1, 1), (3, 1, 1)], ColorSpace::Rgb),
        (&[(1, 1, 1)], ColorSpace::Gray),
        (&[(1, 2, 2), (2, 1, 1), (3, 1, 1), (4, 2, 2)], ColorSpace::Ycck),
    ];
    let dims = [(1u32, 1u32), (2, 2), (3, 3), (7, 15), (8, 16), (9, 17), (17, 33), (63, 9), (65, 18), (257, 17)];
    for (ci, &(comps, cs)) in cases.iter().enumerate() {
        let seed = 0x1000_0001u64 + (ci as u64) * 17;
        for &(w, h) in &dims {
            if ci >= 2 && w > 65 {
                continue;
            }
            let frame = make_frame(w, h, comps, Encoding::Baseline);
            for filter in [UpsampleFilter::Triangle, UpsampleFilter::Nearest] {
                for format in [OutputFormat::Rgba8, OutputFormat::Rgb8, OutputFormat::Raw] {
                    if ci >= 3 && format == OutputFormat::Rgb8 {
                        continue;
                    }
                    let total = (w as usize) * (h as usize) * format.channels(cs);
                    let mut ref_cb = Vec::with_capacity(total);
                    let mut cb = |row: &[u8]| {
                        ref_cb.extend_from_slice(row);
                        Ok(())
                    };
                    let fill = |my: usize, s: &mut StripBuffers| {
                        fill_deterministic_strip(my, &frame, s, seed);
                        Ok(())
                    };
                    run_rolling_strips(&frame, 8, cs, format, filter, lim, RowSink::Callback(&mut cb), fill)
                        .expect("callback strip render");
                    let mut got_s = vec![0x5Au8; total];
                    run_rolling_strips(&frame, 8, cs, format, filter, lim, RowSink::Slice(&mut got_s), fill)
                        .expect("slice strip render");
                    assert_eq!(got_s, ref_cb, "slice ci={ci} {w}x{h} {filter:?} {format:?}");
                    let mut got_a = Vec::with_capacity(total);
                    run_rolling_strips(&frame, 8, cs, format, filter, lim, RowSink::Append(&mut got_a), fill)
                        .expect("append strip render");
                    assert_eq!(got_a, ref_cb, "append ci={ci} {w}x{h} {filter:?} {format:?}");
                }
            }
        }
    }
}

#[test]
fn general_integer_and_sample_general_match_division_reference() {
    let mut rng = 0xDEAD_BEEF_1234_5678u64;
    let mut empty = [0u8; 0];
    upsample_integer_general_fancy(&[10], &[20], 1, 0, 3, 2, 0, &mut empty);
    sample_general_row(&[10], &[20], 0, 1, 2, 3, 2, 0, UpsampleFilter::Nearest, &mut empty);
    sample_general_row(&[10], &[20], 1, 1, 2, 3, 2, 0, UpsampleFilter::Triangle, &mut empty);

    let widths = [1usize, 2, 3, 4, 5, 7, 8, 9, 17, 33];
    for rx in 1usize..=4 {
        for ry in 1usize..=4 {
            for w in widths {
                for cw in [1usize, w.div_ceil(rx)] {
                    let (mut cur, mut near) = (vec![0u8; cw], vec![0u8; cw]);
                    fill_random(&mut rng, &mut cur);
                    fill_random(&mut rng, &mut near);
                    for y in 0..=(ry * 2) {
                        let exp = ref_general_fancy(&cur, &near, cw, w, rx, ry, y);
                        let mut got = vec![0x5Au8; w];
                        upsample_integer_general_fancy(&cur, &near, cw, w, rx, ry, y, &mut got);
                        assert_eq!(got, exp, "rx={rx} ry={ry} w={w} cw={cw} y={y}");
                    }
                }
            }
        }
    }
    for mh in 1usize..=4 {
        for hs in 1usize..=4 {
            for mv in 1usize..=4 {
                for w in widths {
                    for cw in [1usize, (w * hs).div_ceil(mh)] {
                        let (mut r0, mut r1) = (vec![0u8; cw], vec![0u8; cw]);
                        fill_random(&mut rng, &mut r0);
                        fill_random(&mut rng, &mut r1);
                        let exp_n = ref_sample_general(&r0, &r1, 0, cw, hs, mh, mv, w, UpsampleFilter::Nearest);
                        let mut got_n = vec![0x5Au8; w];
                        sample_general_row(&r0, &r1, 0, cw, hs, mh, mv, w, UpsampleFilter::Nearest, &mut got_n);
                        assert_eq!(got_n, exp_n, "nearest mh={mh} hs={hs} w={w}");
                        for fy in 0..(2 * mv as u64) {
                            let exp_t = ref_sample_general(&r0, &r1, fy, cw, hs, mh, mv, w, UpsampleFilter::Triangle);
                            let mut got_t = vec![0x5Au8; w];
                            sample_general_row(&r0, &r1, fy, cw, hs, mh, mv, w, UpsampleFilter::Triangle, &mut got_t);
                            assert_eq!(got_t, exp_t, "tri mh={mh} hs={hs} mv={mv} fy={fy}");
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn scan_empty_frame_skips_missing_tables_and_hoists_all_modes() {
    let empty_dc: [Vec<HuffmanTable>; 4] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    let empty_ac: [Vec<HuffmanTable>; 4] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    let mut coeffs: [Vec<i16>; MAX_COMPONENTS] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];

    let empty_frame = make_frame(0, 0, &[(1, 2, 2), (2, 1, 1), (3, 1, 1)], Encoding::Progressive);
    for (ss, se, ah, al) in [(0, 63, 0, 0), (0, 0, 0, 0), (0, 0, 1, 0), (1, 63, 0, 0), (1, 63, 1, 0)] {
        let mut sc = [ScanComponent::default(); MAX_COMPONENTS];
        sc[0] = ScanComponent { comp_idx: 0, dc_table: 3, ac_table: 3 };
        let scan = ScanHeader { num_components: 1, components: sc, ss, se, ah, al };
        decode_scan_into_coeffs(&mut BitReader::new(&[], 0), &empty_frame, &scan, &empty_dc, &empty_ac, 0, &mut coeffs)
            .expect("empty single scan");
    }
    let mut sc_i = [ScanComponent::default(); MAX_COMPONENTS];
    sc_i[0] = ScanComponent { comp_idx: 0, dc_table: 0, ac_table: 0 };
    sc_i[1] = ScanComponent { comp_idx: 1, dc_table: 1, ac_table: 1 };
    let seq_i = ScanHeader { num_components: 2, components: sc_i, ss: 0, se: 63, ah: 0, al: 0 };
    decode_scan_into_coeffs(&mut BitReader::new(&[], 0), &empty_frame, &seq_i, &empty_dc, &empty_ac, 0, &mut coeffs)
        .expect("empty interleaved scan");

    // `0` -> 0x00, `10` -> 0x01.
    let dc_tbl = HuffmanTable::build(&[1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], &[0, 1]).expect("dc");
    let ac_tbl = HuffmanTable::build(&[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], &[0]).expect("ac");
    let dc_one: [Vec<HuffmanTable>; 4] = [vec![dc_tbl.clone()], Vec::new(), Vec::new(), Vec::new()];
    let ac_one: [Vec<HuffmanTable>; 4] = [vec![ac_tbl.clone()], Vec::new(), Vec::new(), Vec::new()];
    let dc_both: [Vec<HuffmanTable>; 4] = [vec![dc_tbl.clone()], vec![dc_tbl], Vec::new(), Vec::new()];
    let ac_both: [Vec<HuffmanTable>; 4] = [vec![ac_tbl.clone()], vec![ac_tbl], Vec::new(), Vec::new()];

    let frame1 = make_frame(8, 8, &[(1, 1, 1)], Encoding::Progressive);
    let mut sc1 = [ScanComponent::default(); MAX_COMPONENTS];
    sc1[0] = ScanComponent { comp_idx: 0, dc_table: 0, ac_table: 0 };
    let seq1 = ScanHeader { num_components: 1, components: sc1, ss: 0, se: 63, ah: 0, al: 0 };
    let mut c1: [Vec<i16>; MAX_COMPONENTS] = [vec![0; 64], Vec::new(), Vec::new(), Vec::new()];
    assert_eq!(
        decode_scan_into_coeffs(&mut BitReader::new(&[], 0), &frame1, &seq1, &empty_dc, &empty_ac, 0, &mut c1),
        Err(JpegError::MissingHuffmanTable { is_ac: false, index: 0 })
    );
    assert_eq!(
        decode_scan_into_coeffs(&mut BitReader::new(&[], 0), &frame1, &seq1, &dc_one, &empty_ac, 0, &mut c1),
        Err(JpegError::MissingHuffmanTable { is_ac: true, index: 0 })
    );

    // DC-first (al=1, `10` + `1` => +1 << 1 = 2) needs no AC table; DC-refine needs neither.
    let dc_first = ScanHeader { num_components: 1, components: sc1, ss: 0, se: 0, ah: 0, al: 1 };
    decode_scan_into_coeffs(&mut BitReader::new(&[0xA0], 0), &frame1, &dc_first, &dc_one, &empty_ac, 0, &mut c1)
        .expect("dc_first");
    assert_eq!(c1[0][0], 2);
    let dc_ref = ScanHeader { num_components: 1, components: sc1, ss: 0, se: 0, ah: 1, al: 0 };
    decode_scan_into_coeffs(&mut BitReader::new(&[0x80], 0), &frame1, &dc_ref, &empty_dc, &empty_ac, 0, &mut c1)
        .expect("dc_refine");
    assert_eq!(c1[0][0], 3);
    for ah in [0u8, 1] {
        let ac_scan = ScanHeader { num_components: 1, components: sc1, ss: 1, se: 63, ah, al: 0 };
        decode_scan_into_coeffs(&mut BitReader::new(&[0x00], 0), &frame1, &ac_scan, &empty_dc, &ac_one, 0, &mut c1)
            .expect("ac scan");
    }

    // Interleaved sequential: lazy caching preserves `UnexpectedEof` before comp-1 lookup;
    // once comp-0 decodes (`0xAA`), missing comp-1 AC returns `MissingHuffmanTable`.
    let frame2 = make_frame(16, 8, &[(1, 2, 1), (2, 1, 1)], Encoding::Baseline);
    let mut c2: [Vec<i16>; MAX_COMPONENTS] = [vec![0; 128], vec![0; 64], Vec::new(), Vec::new()];
    assert_eq!(
        decode_scan_into_coeffs(&mut BitReader::new(&[], 0), &frame2, &seq_i, &dc_both, &ac_one, 0, &mut c2),
        Err(JpegError::UnexpectedEof)
    );
    assert_eq!(
        decode_scan_into_coeffs(&mut BitReader::new(&[0xAA], 0), &frame2, &seq_i, &dc_both, &ac_one, 0, &mut c2),
        Err(JpegError::MissingHuffmanTable { is_ac: true, index: 1 })
    );
    let mut c2: [Vec<i16>; MAX_COMPONENTS] = [vec![0; 128], vec![0; 64], Vec::new(), Vec::new()];
    decode_scan_into_coeffs(&mut BitReader::new(&[0xAA, 0x00], 0), &frame2, &seq_i, &dc_both, &ac_both, 0, &mut c2)
        .expect("interleaved seq");
    assert_eq!((c2[0][0], c2[0][64], c2[1][0]), (1, 2, 0));

    // Multi-MCU interleaved sequential exercises the cached `Some(t)` hit on MCU 1.
    let frame2_multi = make_frame(32, 8, &[(1, 2, 1), (2, 1, 1)], Encoding::Baseline);
    let mut c2m: [Vec<i16>; MAX_COMPONENTS] = [vec![9; 256], vec![9; 128], Vec::new(), Vec::new()];
    decode_scan_into_coeffs(&mut BitReader::new(&[0x00, 0x00], 0), &frame2_multi, &seq_i, &dc_both, &ac_both, 0, &mut c2m)
        .expect("multi-mcu interleaved seq");
    assert_eq!((c2m[0][0], c2m[0][64], c2m[0][128], c2m[0][192], c2m[1][0], c2m[1][64]), (0, 0, 0, 0, 0, 0));

    // Interleaved DC-first (no AC table) and DC-refine (no tables).
    let dcf_i = ScanHeader { num_components: 2, components: sc_i, ss: 0, se: 0, ah: 0, al: 0 };
    let mut c2d: [Vec<i16>; MAX_COMPONENTS] = [vec![0; 128], vec![0; 64], Vec::new(), Vec::new()];
    // `10 1` (+1), `0` (+0 => 1), `10 1` (+1) => `1010_1010` = 0xAA.
    decode_scan_into_coeffs(&mut BitReader::new(&[0xAA], 0), &frame2, &dcf_i, &dc_both, &empty_ac, 0, &mut c2d)
        .expect("interleaved dc_first");
    assert_eq!((c2d[0][0], c2d[0][64], c2d[1][0]), (1, 1, 1));
    let dcr_i = ScanHeader { num_components: 2, components: sc_i, ss: 0, se: 0, ah: 1, al: 0 };
    let mut c2r: [Vec<i16>; MAX_COMPONENTS] = [vec![4; 128], vec![6; 64], Vec::new(), Vec::new()];
    decode_scan_into_coeffs(&mut BitReader::new(&[0x80], 0), &frame2, &dcr_i, &empty_dc, &empty_ac, 0, &mut c2r)
        .expect("interleaved dc_refine");
    assert_eq!((c2r[0][0], c2r[0][64], c2r[1][0]), (5, 4, 6));
}
