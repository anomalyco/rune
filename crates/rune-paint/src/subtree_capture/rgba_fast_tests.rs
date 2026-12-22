//! Differential and boundary tests for 4-pixel SWAR paths in `subtree_capture::rgba`.

#![forbid(unsafe_code)]

use super::{premul_to_straight_rgba, straight_alpha, swap_rb_2px_le};

fn srgb_decode_table() -> [f32; 256] {
    std::array::from_fn(|c| rune_core::color::srgb_decode(c as f32 / 255.0))
}

fn ref_srgb(decode: &[f32; 256], c: u8, a: u8) -> u8 {
    if a == 0 {
        0
    } else if a == 255 {
        c
    } else {
        let linear = decode[usize::from(c)] / (f32::from(a) / 255.0);
        (rune_core::color::srgb_encode(linear.clamp(0.0, 1.0)) * 255.0).round() as u8
    }
}

fn ref_linear(c: u8, a: u8) -> u8 {
    if a == 0 {
        0
    } else if a == 255 {
        c
    } else {
        let au = u32::from(a);
        ((u32::from(c) * 255 + au / 2) / au).min(255) as u8
    }
}

fn ref_convert(decode: &[f32; 256], pixels: &mut [u8], bgra: bool, srgb_target: bool) {
    for p in pixels.as_chunks_mut::<4>().0 {
        match p[3] {
            0 => p[..3].fill(0),
            255 if bgra => p.swap(0, 2),
            255 => {}
            a => {
                let (r, b) = if bgra { (p[2], p[0]) } else { (p[0], p[2]) };
                if srgb_target {
                    p[0] = ref_srgb(decode, r, a);
                    p[1] = ref_srgb(decode, p[1], a);
                    p[2] = ref_srgb(decode, b, a);
                } else {
                    p[0] = ref_linear(r, a);
                    p[1] = ref_linear(p[1], a);
                    p[2] = ref_linear(b, a);
                }
            }
        }
    }
}

fn assert_matches_all_modes(decode: &[f32; 256], input: &[u8], label: &str) {
    for bgra in [false, true] {
        for srgb_target in [false, true] {
            let mut actual = input.to_vec();
            let mut expected = input.to_vec();
            premul_to_straight_rgba(&mut actual, bgra, srgb_target);
            ref_convert(decode, &mut expected, bgra, srgb_target);
            assert_eq!(
                actual,
                expected,
                "{label}: bgra={bgra}, srgb_target={srgb_target}, len={}",
                input.len()
            );
        }
    }
}

fn next_byte(state: &mut u64) -> u8 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    (*state >> 56) as u8
}

#[test]
fn swap_rb_2px_le_swaps_distinct_lanes_and_is_involution() {
    let opaque = u64::from_le_bytes([0x01, 0x02, 0x03, 0xFF, 0x11, 0x22, 0x33, 0xFF]);
    assert_eq!(
        swap_rb_2px_le(opaque).to_le_bytes(),
        [0x03, 0x02, 0x01, 0xFF, 0x33, 0x22, 0x11, 0xFF]
    );
    assert_eq!(swap_rb_2px_le(swap_rb_2px_le(opaque)), opaque);

    let distinct = u64::from_le_bytes([0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF]);
    assert_eq!(
        swap_rb_2px_le(distinct).to_le_bytes(),
        [0x45, 0x23, 0x01, 0x67, 0xCD, 0xAB, 0x89, 0xEF]
    );
    assert_eq!(swap_rb_2px_le(swap_rb_2px_le(distinct)), distinct);
    assert_eq!(swap_rb_2px_le(0u64), 0u64);
    assert_eq!(swap_rb_2px_le(u64::MAX), u64::MAX);
}

#[test]
fn exhaustive_65536_pairs_match_reference_through_swar_blocks() {
    let decode = srgb_decode_table();
    let mut row_buf = vec![0u8; 256 * 4];
    for a in 0u8..=255 {
        for c in 0u8..=255 {
            let base = usize::from(c) * 4;
            row_buf[base] = c;
            row_buf[base + 1] = c.wrapping_add(85);
            row_buf[base + 2] = c.wrapping_add(170);
            row_buf[base + 3] = a;
        }
        for bgra in [false, true] {
            for srgb_target in [false, true] {
                let mut actual = row_buf.clone();
                let mut expected = row_buf.clone();
                premul_to_straight_rgba(&mut actual, bgra, srgb_target);
                ref_convert(&decode, &mut expected, bgra, srgb_target);
                assert_eq!(
                    actual, expected,
                    "exhaustive mismatch: a={a}, bgra={bgra}, srgb_target={srgb_target}"
                );
            }
        }
    }
    let mut varying = Vec::with_capacity(256 * 4);
    for a in 0u8..=255 {
        varying.extend_from_slice(&[a, a.saturating_add(1), 255, a]);
    }
    assert_matches_all_modes(&decode, &varying, "varying-alpha-c-eq-and-gt-a");
    let mut direct = varying.clone();
    let mut expected = varying;
    straight_alpha(&mut direct);
    ref_convert(&decode, &mut expected, false, true);
    assert_eq!(direct, expected);
}

#[test]
fn buffer_lengths_0_to_64_preserve_tail_bytes_across_patterns() {
    let decode = srgb_decode_table();
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    for len in 0usize..=64 {
        let mut zero = vec![0u8; len];
        let mut dirty_zero = vec![0u8; len];
        let mut opaque = vec![0u8; len];
        let mut mixed = vec![0u8; len];
        let full_bytes = len - (len % 4);
        for i in (0..full_bytes).step_by(4) {
            let tag = i as u8;
            dirty_zero[i] = tag.wrapping_add(11);
            dirty_zero[i + 1] = tag.wrapping_add(73);
            dirty_zero[i + 2] = tag.wrapping_add(197);
            dirty_zero[i + 3] = 0;

            opaque[i] = tag.wrapping_add(3);
            opaque[i + 1] = tag.wrapping_add(61);
            opaque[i + 2] = tag.wrapping_add(149);
            opaque[i + 3] = 255;

            mixed[i] = next_byte(&mut seed);
            mixed[i + 1] = next_byte(&mut seed);
            mixed[i + 2] = next_byte(&mut seed);
            mixed[i + 3] = next_byte(&mut seed);
        }
        for t in full_bytes..len {
            let sentinel = 0xA0u8.wrapping_add(t as u8);
            zero[t] = sentinel;
            dirty_zero[t] = sentinel;
            opaque[t] = sentinel;
            mixed[t] = sentinel;
        }
        assert_matches_all_modes(&decode, &zero, "zero-skip");
        assert_matches_all_modes(&decode, &dirty_zero, "dirty-zero");
        assert_matches_all_modes(&decode, &opaque, "all-opaque");
        assert_matches_all_modes(&decode, &mixed, "mixed-random");
    }
}

#[test]
fn single_lane_perturbation_in_4px_chunk_never_triggers_wrong_fast_path() {
    let decode = srgb_decode_table();
    let bases: [[u8; 4]; 3] = [[0, 0, 0, 0], [90, 120, 150, 0], [12, 34, 56, 255]];
    let probes: [[u8; 4]; 6] = [
        [0, 0, 0, 0],
        [200, 150, 100, 0],
        [12, 34, 56, 255],
        [180, 90, 45, 128],
        [1, 2, 3, 1],
        [250, 200, 150, 254],
    ];
    for base_px in bases {
        for probe_px in probes {
            for lane in 0usize..4 {
                let mut block = [0u8; 16];
                for slot in 0usize..4 {
                    let px = if slot == lane { probe_px } else { base_px };
                    block[slot * 4..slot * 4 + 4].copy_from_slice(&px);
                }
                assert_matches_all_modes(&decode, &block, "single-lane-probe");
            }
        }
    }
}

#[test]
fn repeated_translucent_alpha_runs_survive_swar_skips_and_transitions() {
    let decode = srgb_decode_table();
    let mut buf = Vec::new();
    let schedule: &[(usize, u8, bool)] = &[
        (5, 100, false),
        (4, 255, false),
        (3, 100, false),
        (4, 0, true),
        (8, 0, false),
        (4, 255, false),
        (6, 200, false),
        (1, 200, false),
        (4, 1, false),
        (4, 254, false),
        (3, 100, false),
    ];
    let mut seed = 0xD1B5_4A32_D192_ED03u64;
    for &(count, alpha, dirty) in schedule {
        for _ in 0..count {
            if alpha == 0 && !dirty {
                buf.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                let r = if dirty { next_byte(&mut seed) | 1 } else { next_byte(&mut seed) };
                buf.extend_from_slice(&[r, next_byte(&mut seed), next_byte(&mut seed), alpha]);
            }
        }
    }
    buf.extend_from_slice(&[0xDE, 0xAD, 0xBE]);
    assert_matches_all_modes(&decode, &buf, "cached-alpha-runs");
}
