//! Unit tests for VP8 segmentation default mode and loop-filter level calculation.

use alloc::vec;
use alloc::vec::Vec;

use super::tree::DC_PRED;
use super::{
    B_PRED, COEFF_UPDATE_PROBS, DEFAULT_COEFF_PROBS, LoopFilterHeader, SegmentHeader,
    compute_mb_lf_level, decode_rgba8,
};
use crate::DecodeLimits;

fn encode_bool_stream(ops: &[(u8, bool)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut range = 255u32;
    let mut bottom = 0u32;
    let mut bit_count = 24i32;
    let propagate_carry = |buf: &mut [u8]| {
        for b in buf.iter_mut().rev() {
            if *b == 255 {
                *b = 0;
            } else {
                *b += 1;
                break;
            }
        }
    };
    for &(prob, bit) in ops {
        let split = 1 + (((range - 1) * u32::from(prob)) >> 8);
        if bit {
            bottom = bottom.wrapping_add(split);
            range -= split;
        } else {
            range = split;
        }
        while range < 128 {
            range <<= 1;
            if (bottom & 0x8000_0000) != 0 {
                propagate_carry(&mut out);
            }
            bottom <<= 1;
            bit_count -= 1;
            if bit_count == 0 {
                out.push((bottom >> 24) as u8);
                bottom &= 0x00ff_ffff;
                bit_count = 8;
            }
        }
    }
    let mut c = bit_count;
    let mut v = bottom;
    if (v & (1u32 << (32 - c))) != 0 {
        propagate_carry(&mut out);
    }
    v <<= c & 7;
    c >>= 3;
    while c > 0 {
        v <<= 8;
        c -= 1;
    }
    for _ in 0..4 {
        out.push((v >> 24) as u8);
        v <<= 8;
    }
    out
}

/// P2-6: Segmentation defaults to absolute mode (`abs_mode == true`) when `update_data` is false.
#[test]
fn segment_header_defaults_to_absolute_mode() {
    let seg = SegmentHeader::default();
    assert!(!seg.enabled);
    assert!(seg.abs_mode);
    assert_eq!(seg.quant, [0; 4]);
    assert_eq!(seg.lf, [0; 4]);
    assert_eq!(seg.tree_probs, [255; 3]);
}

/// P2-7: Global `filter_level == 0` disables loop filtering regardless of segment/ref/mode deltas;
/// otherwise segment and ref/mode adjustments clamp to `0..=63` per RFC 6386 Section 20.6.
#[test]
fn loop_filter_level_zero_disables_and_clamps_deltas() {
    let mut seg = SegmentHeader {
        enabled: true,
        update_map: false,
        abs_mode: true,
        quant: [0; 4],
        lf: [63, 10, -20, 0],
        tree_probs: [255; 3],
    };
    let mut lf = LoopFilterHeader {
        simple: false,
        level: 0,
        sharpness: 0,
        delta_enabled: true,
        ref_deltas: [63, 0, 0, 0],
        mode_deltas: [63, 0, 0, 0],
    };
    assert_eq!(compute_mb_lf_level(&lf, &seg, 0, B_PRED), 0);
    assert_eq!(compute_mb_lf_level(&lf, &seg, 1, DC_PRED), 0);

    // Non-zero global level with segment abs mode + delta override.
    lf.level = 1;
    seg.lf[1] = 10;
    lf.ref_deltas[0] = 5;
    lf.mode_deltas[0] = 7;
    assert_eq!(compute_mb_lf_level(&lf, &seg, 1, DC_PRED), 15);
    assert_eq!(compute_mb_lf_level(&lf, &seg, 1, B_PRED), 22);

    // Two-stage clamp (RFC 6386 Section 20.6): clamp(50 + 20, 0, 63) - 10 = 53.
    lf.level = 50;
    seg.abs_mode = false;
    seg.lf[0] = 20;
    lf.ref_deltas[0] = -10;
    lf.mode_deltas[0] = 0;
    assert_eq!(compute_mb_lf_level(&lf, &seg, 0, DC_PRED), 53);

    // Upper and lower bounds.
    lf.ref_deltas[0] = 20;
    assert_eq!(compute_mb_lf_level(&lf, &seg, 0, B_PRED), 63);
    lf.level = 5;
    seg.enabled = false;
    lf.ref_deltas[0] = -30;
    assert_eq!(compute_mb_lf_level(&lf, &seg, 0, DC_PRED), 0);
}

/// End-to-end check that a minimal keyframe with `seg_enabled=1, update_data=0` and `lf_level=0`
/// decodes cleanly using `abs_mode=true` (`q=0`, `y2_dc=8`) rather than `y_ac_qi=120`.
#[test]
fn minimal_vp8_keyframe_default_seg_uses_abs_q0_and_zero_lf() {
    let mut ops = Vec::new();
    let push_lit = |ops: &mut Vec<(u8, bool)>, val: u32, n: u32| {
        for i in (0..n).rev() {
            ops.push((128, ((val >> i) & 1) != 0));
        }
    };
    ops.push((128, false)); // color_space = 0
    ops.push((128, false)); // clamp_type = 0
    ops.push((128, true)); // seg_enabled = 1
    ops.push((128, false)); // update_map = 0
    ops.push((128, false)); // update_data = 0 -> default abs_mode = true, quant = [0; 4]
    ops.push((128, false)); // normal loop filter
    push_lit(&mut ops, 0, 6); // filter_level = 0
    push_lit(&mut ops, 0, 3); // sharpness = 0
    ops.push((128, true)); // lf_delta_enabled = 1
    ops.push((128, true)); // update deltas
    ops.push((128, true)); // ref_delta[0] present
    push_lit(&mut ops, 63, 6);
    ops.push((128, false));
    for _ in 0..7 {
        ops.push((128, false));
    }
    push_lit(&mut ops, 0, 2); // 1 DCT partition
    push_lit(&mut ops, 120, 7); // y_ac_qi = 120 (must be overridden by abs quant[0] = 0!)
    for _ in 0..5 {
        ops.push((128, false)); // no quant deltas
    }
    ops.push((128, false)); // refresh_entropy = 0
    for plane in &COEFF_UPDATE_PROBS {
        for band in plane {
            for ctx in band {
                for &p in ctx {
                    ops.push((p, false));
                }
            }
        }
    }
    ops.push((128, false)); // mb_no_skip_coeff = 0
    // MB (0, 0): y_mode = DC_PRED ("100"), uv_mode = DC_PRED ("0").
    ops.push((145, true));
    ops.push((156, false));
    ops.push((163, false));
    ops.push((142, false));

    // Token partition: Y2 DC = +2 (with q=0 -> y2_dc=8 -> 16 -> WHT (16+3)>>3 = 2 -> IDCT (2+4)>>3 = 0;
    // with +4 -> 32 -> WHT (32+3)>>3 = 4 -> IDCT (4+4)>>3 = +1, so Y = 129 instead of saturated 255 at q=120!).
    let mut tops = Vec::new();
    let p_y2_0 = DEFAULT_COEFF_PROBS[1][0][0];
    tops.push((p_y2_0[0], true)); // not EOB
    tops.push((p_y2_0[1], true)); // not 0
    tops.push((p_y2_0[2], true)); // not 1
    tops.push((p_y2_0[3], true)); // cat
    tops.push((p_y2_0[6], false)); // cat1..2
    tops.push((p_y2_0[7], true)); // cat2 (base 7, probs [165, 145])
    tops.push((165, true)); // +2
    tops.push((145, true)); // +1 -> mag = 10 -> 10 * 8 = 80 -> WHT (80+3)>>3 = 10 -> IDCT (10+4)>>3 = 1 (vs q=120 -> 2800 -> Y=255!)
    tops.push((128, false)); // positive
    let p_y2_1 = DEFAULT_COEFF_PROBS[1][1][2];
    tops.push((p_y2_1[0], false)); // EOB Y2
    // 16 Y blocks (plane 0, band 1, ctx 0): all EOB
    for _ in 0..16 {
        tops.push((DEFAULT_COEFF_PROBS[0][1][0][0], false));
    }
    // 4 U + 4 V blocks (plane 2, band 0, ctx 0): all EOB
    for _ in 0..8 {
        tops.push((DEFAULT_COEFF_PROBS[2][0][0][0], false));
    }

    let part0 = encode_bool_stream(&ops);
    let part1 = encode_bool_stream(&tops);
    let mut vp8 = Vec::with_capacity(10 + part0.len() + part1.len());
    let tag = ((part0.len() as u32) << 5) | (1 << 4);
    vp8.extend_from_slice(&tag.to_le_bytes()[..3]);
    vp8.extend_from_slice(&[0x9d, 0x01, 0x2a]);
    vp8.extend_from_slice(&16u16.to_le_bytes());
    vp8.extend_from_slice(&16u16.to_le_bytes());
    vp8.extend_from_slice(&part0);
    vp8.extend_from_slice(&part1);

    let mut rgba = vec![0u8; 16 * 16 * 4];
    decode_rgba8(&vp8, DecodeLimits::default(), &mut rgba).unwrap();
    // With abs_mode=true (q=0): Y = 128 + 1 = 129, U = V = 128 -> RGB = 132 (NOT 255!).
    let expected = (((129 - 16) * 19077 + 8192) >> 14) as u8;
    assert_eq!(rgba, [expected, expected, expected, 255].repeat(256));
}