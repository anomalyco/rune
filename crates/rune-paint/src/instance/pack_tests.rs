//! Deterministic unit tests for fade-word and signed clip-radius packing in `instance::pack`.

#![forbid(unsafe_code)]

use super::{
    STOP_FADE_BIAS, f32_to_f16_bits, pack_clip_radii, pack_fade, pack_fade_slow, shader_consts,
    unpack_clip_radii,
};

fn pack_fade_ref(width: [f32; 4], origin: [f32; 4], clip: [f32; 4]) -> [u32; 4] {
    let mut halves = [0u32; 4];
    let mut offsets = 0u32;
    for edge in 0..4 {
        let is_stops = width[edge] > STOP_FADE_BIAS;
        let raw_w = if is_stops { width[edge] - STOP_FADE_BIAS } else { width[edge] };
        halves[edge] = u32::from(f32_to_f16_bits(raw_w.clamp(-65504.0, 65504.0)));
        let distance =
            if edge < 2 { clip[edge] - origin[edge] } else { origin[edge] - clip[edge] };
        let w = raw_w.abs();
        let offset = if w > 0.0 { (distance / w).clamp(0.0, 1.0) } else { 0.0 };
        let byte = ((offset * 127.0 + 0.5) as u32).min(127) | if is_stops { 0x80 } else { 0 };
        offsets |= byte << (edge * 8);
    }
    [halves[0] | (halves[1] << 16), halves[2] | (halves[3] << 16), offsets, 0]
}

fn pack_edge0(w: f32, origin: f32, clip: f32) -> (u16, u8) {
    let packed = pack_fade([w, 0.0, 0.0, 0.0], [origin, 0.0, 0.0, 0.0], [clip, 0.0, 0.0, 0.0]);
    ((packed[0] & 0xFFFF) as u16, (packed[2] & 0xFF) as u8)
}

#[test]
fn pack_fade_matches_indexed_reference_bit_for_bit() {
    let cases = [
        (
            [0.0, 16.0, -24.0, STOP_FADE_BIAS + 32.0],
            [10.0, 20.0, 300.0, 400.0],
            [14.0, 30.0, 288.0, 360.0],
        ),
        (
            [STOP_FADE_BIAS + 8.0, -100_000.0, 100_000.0, 0.5],
            [0.0, 50.0, 100.0, 200.0],
            [20.0, 10.0, 120.0, 199.75],
        ),
    ];
    for (w, o, c) in cases {
        assert_eq!(pack_fade(w, o, c), pack_fade_ref(w, o, c));
    }
}

#[test]
fn pack_fade_handles_nan_infinities_non_finite_distance_and_neg_zero() {
    let f16_pos_max = f32_to_f16_bits(65504.0);
    let f16_neg_max = f32_to_f16_bits(-65504.0);
    let f16_16 = f32_to_f16_bits(16.0);

    for nan in [f32::NAN, f32::from_bits(0xffc0_0000), f32::from_bits(0x7f80_0001)] {
        assert_eq!(pack_edge0(nan, 0.0, 10.0), (0, 0));
        assert_eq!(pack_edge0(nan, 0.0, f32::INFINITY), (0, 0));
        assert_eq!(pack_edge0(nan, 0.0, f32::NEG_INFINITY), (0, 0));
        assert_eq!(pack_edge0(nan, 0.0, f32::NAN), (0, 0));
    }

    // `+Inf` must not set the `0x80` explicit-stops tag, and `Inf / Inf` must not produce `NaN`.
    assert_eq!(pack_edge0(f32::INFINITY, 0.0, 100.0), (f16_pos_max, 0));
    assert_eq!(pack_edge0(f32::INFINITY, 100.0, 0.0), (f16_pos_max, 0));
    assert_eq!(pack_edge0(f32::INFINITY, 0.0, f32::INFINITY), (f16_pos_max, 127));
    assert_eq!(pack_edge0(f32::INFINITY, f32::INFINITY, 0.0), (f16_pos_max, 0));
    assert_eq!(pack_edge0(f32::INFINITY, f32::INFINITY, f32::INFINITY), (f16_pos_max, 0));
    assert_eq!(pack_edge0(f32::INFINITY, 0.0, f32::NAN), (f16_pos_max, 0));

    assert_eq!(pack_edge0(f32::NEG_INFINITY, 0.0, 100.0), (f16_neg_max, 0));
    assert_eq!(pack_edge0(f32::NEG_INFINITY, 0.0, f32::INFINITY), (f16_neg_max, 127));
    assert_eq!(pack_edge0(f32::NEG_INFINITY, f32::INFINITY, 0.0), (f16_neg_max, 0));
    assert_eq!(pack_edge0(f32::NEG_INFINITY, 0.0, f32::NAN), (f16_neg_max, 0));

    // Exact `STOP_FADE_BIAS` is not tagged as explicit stops (`w_in > STOP_FADE_BIAS` is strict).
    assert_eq!(pack_edge0(STOP_FADE_BIAS, 0.0, 0.0), (f16_pos_max, 0));

    // Finite widths (plain and stops-tagged) clamp non-finite distances cleanly.
    assert_eq!(pack_edge0(16.0, f32::INFINITY, f32::INFINITY), (f16_16, 0));
    assert_eq!(pack_edge0(16.0, 0.0, f32::NAN), (f16_16, 0));
    assert_eq!(pack_edge0(16.0, 0.0, f32::INFINITY), (f16_16, 127));
    assert_eq!(pack_edge0(16.0, f32::INFINITY, 0.0), (f16_16, 0));

    assert_eq!(pack_edge0(STOP_FADE_BIAS + 16.0, 0.0, f32::NAN), (f16_16, 0x80));
    assert_eq!(pack_edge0(STOP_FADE_BIAS + 16.0, 0.0, f32::INFINITY), (f16_16, 0xFF));
    assert_eq!(pack_edge0(STOP_FADE_BIAS + 16.0, f32::INFINITY, 0.0), (f16_16, 0x80));

    // `-0.0` retains its `0x8000` sign bit while yielding a zero offset.
    assert_eq!(pack_edge0(-0.0, 0.0, 10.0), (0x8000, 0));
    assert_eq!(pack_edge0(-0.0, 0.0, f32::INFINITY), (0x8000, 0));
    assert_eq!(pack_edge0(-0.0, 0.0, f32::NAN), (0x8000, 0));
    assert_eq!(pack_edge0(0.0, 0.0, 10.0), (0x0000, 0));

    // Verify reversed distance sign on right/bottom edges (`origin - clip`).
    let all_inf = pack_fade(
        [f32::INFINITY; 4],
        [0.0, 0.0, f32::INFINITY, 0.0],
        [f32::INFINITY, 0.0, 0.0, f32::INFINITY],
    );
    let pair = u32::from(f16_pos_max) | (u32::from(f16_pos_max) << 16);
    assert_eq!(all_inf[0], pair);
    assert_eq!(all_inf[1], pair);
    assert_eq!(all_inf[2], u32::from_le_bytes([127, 0, 127, 0]));
    assert_eq!(all_inf[3], 0);
}

#[test]
fn pack_fade_zero_fast_path_matches_slow_path_bit_for_bit() {
    let edges = [
        ([0.0; 4], [0.0; 4]),
        ([-12.5, 4.0, 100.0, 200.0], [0.0, 10.0, 90.0, 180.0]),
        ([f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.0], [f32::NEG_INFINITY, f32::INFINITY, f32::NAN, 1.0]),
    ];
    for (o, c) in edges {
        assert_eq!(pack_fade([0.0; 4], o, c), [0; 4]);
        assert_eq!(pack_fade([0.0; 4], o, c), pack_fade_slow([0.0; 4], o, c));
        for lane in 0..4 {
            let mut neg = [0.0f32; 4];
            neg[lane] = -0.0;
            let got = pack_fade(neg, o, c);
            assert_eq!(got, pack_fade_slow(neg, o, c), "lane={lane}");
            assert_ne!(got, [0; 4], "lane={lane} must preserve -0.0");
        }
        assert_eq!(pack_fade([-0.0; 4], o, c), pack_fade_slow([-0.0; 4], o, c));
        assert_eq!(pack_fade([-0.0; 4], o, c), [0x8000_8000, 0x8000_8000, 0, 0]);
        for w in [
            [f32::from_bits(1), 0.0, 0.0, 0.0],
            [0.0, -8.0, 12.0, STOP_FADE_BIAS + 4.0],
            [f32::NAN, 0.0, 0.0, 0.0],
        ] {
            assert_eq!(pack_fade(w, o, c), pack_fade_slow(w, o, c), "w={w:?}");
        }
    }
}

#[test]
fn pack_clip_radii_collapses_sub_quarter_pixel_mixed_corners_to_zero() {
    let clip = [0.0, 0.0, 40.0, 40.0];
    let below_quarter = f32::from_bits(0.25_f32.to_bits() - 1);

    // Mixed circular corners below 0.25 px quantize to zero in all four lanes -> canonical `0`.
    for radii in [
        [0.1, 0.0, 0.0, 0.0],
        [0.0, 0.2, 0.1, 0.24],
        [below_quarter, 0.0, 0.0, 0.0],
        [0.0, 0.0, 0.0, below_quarter],
        [below_quarter, 0.0, below_quarter, 0.0],
    ] {
        assert_eq!(pack_clip_radii(clip, radii), 0, "radii={radii:?}");
    }

    // Mixed continuous (negative) corners below 0.25 px also collapse to canonical `0`.
    for radii in [
        [-0.1, 0.0, 0.0, 0.0],
        [0.0, -0.2, -0.1, -0.24],
        [-below_quarter, 0.0, 0.0, 0.0],
        [0.0, 0.0, 0.0, -below_quarter],
    ] {
        assert_eq!(pack_clip_radii(clip, radii), 0, "radii={radii:?}");
    }

    // Clip-clamped sub-0.25 px mixed corners collapse to canonical `0` as well.
    assert_eq!(pack_clip_radii([0.0, 0.0, 0.4, 0.4], [1.0, 0.0, 0.0, 0.0]), 0);

    // Exact 0.25 px rounds away from zero to lane magnitude 1 (0.5 px) and stays non-zero.
    let at_threshold_pos = pack_clip_radii(clip, [0.25, 0.0, 0.0, 0.0]);
    assert_ne!(at_threshold_pos, 0);
    assert_eq!(at_threshold_pos, shader_consts::CLIP_RADII_MIXED_TAG | 1);
    assert_eq!(unpack_clip_radii(at_threshold_pos), [0.5, 0.0, 0.0, 0.0]);

    let at_threshold_neg = pack_clip_radii(clip, [-0.25, 0.0, 0.0, 0.0]);
    assert_ne!(at_threshold_neg, 0);
    assert_eq!(
        at_threshold_neg,
        shader_consts::CLIP_RADII_MIXED_TAG | shader_consts::CLIP_RADII_CONTINUOUS_BIT | 1
    );
    assert_eq!(unpack_clip_radii(at_threshold_neg), [-0.5, 0.0, 0.0, 0.0]);

    let last_lane = pack_clip_radii(clip, [0.0, 0.0, 0.0, 0.25]);
    assert_eq!(
        last_lane,
        shader_consts::CLIP_RADII_MIXED_TAG | (1 << (3 * shader_consts::CLIP_RADII_LANE_BITS))
    );
    assert_eq!(unpack_clip_radii(last_lane), [0.0, 0.0, 0.0, 0.5]);
}
