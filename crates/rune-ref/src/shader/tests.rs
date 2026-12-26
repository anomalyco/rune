use super::*;

#[test]
fn a_negative_fade_ramps_linearly_and_a_positive_one_eases() {
    for (d, linear) in [(0.0, 0.0), (4.0, 0.25), (8.0, 0.5), (12.0, 0.75), (16.0, 1.0), (20.0, 1.0)] {
        assert!((ramp(d, -16.0) - linear).abs() < 1e-6, "linear at {d}: {}", ramp(d, -16.0));
    }
    assert!((ramp(4.0, 16.0) - 0.15625).abs() < 1e-6, "smoothstep a quarter in");
    assert_eq!(ramp(8.0, 16.0), ramp(8.0, -16.0), "both are half way at the middle");
}

// Walking the ring's centre line clockwise, arc length grows by the distance walked and
// comes back round to zero after exactly the line's length.
#[test]
fn ring_arc_walks_the_centre_line() {
    for (size, radii, bw) in [
        ([40.0f32, 20.0], [10.0f32; 4], 2.0f32),
        ([30.0, 30.0], [0.0, 6.0, 15.0, 3.0], 1.0),
        ([50.0, 12.0], [6.0; 4], 0.5),
        ([24.0, 18.0], [0.0; 4], 1.5),
    ] {
        let h = bw * 0.5;
        let rc = radii.map(|r: f32| (r.min(size[0].min(size[1]) * 0.5) - h).max(0.0));
        let (_, total) = ring_arc([size[0] * 0.5, h], size, radii, bw);
        let expected = 2.0 * (size[0] + size[1] - 2.0 * bw)
            - (2.0 - std::f32::consts::FRAC_PI_2) * rc.iter().sum::<f32>();
        assert!((total - expected).abs() < 1e-3, "{total} vs {expected}");
        // Sample the centre line by marching a point round the inset rounded rect.
        let mut points = Vec::new();
        let steps = 400;
        for n in 0..steps {
            let angle = n as f32 / steps as f32 * std::f32::consts::TAU;
            let dir = [rune_libm::sinf(angle), -rune_libm::cosf(angle)];
            // Ray from the centre to the centre line: bisect on the ring's centre distance.
            let (mut lo, mut hi) = (0.0, size[0] + size[1]);
            for _ in 0..60 {
                let mid = (lo + hi) * 0.5;
                let q = [dir[0] * mid, dir[1] * mid];
                if sd(q, [size[0] * 0.5, size[1] * 0.5], radii) + h < 0.0 { lo = mid } else { hi = mid }
            }
            points.push([size[0] * 0.5 + dir[0] * lo, size[1] * 0.5 + dir[1] * lo]);
        }
        // Each step advances s by the chord, or up to a corner's detour where the line turns
        // sharply, and the steps add up to one trip round.
        let mut trip = 0.0;
        for n in 1..=steps {
            let (a, b) = (points[n - 1], points[n % steps]);
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            let chord = sqrtf(dx * dx + dy * dy);
            let ds = (ring_arc(b, size, radii, bw).0 - ring_arc(a, size, radii, bw).0).rem_euclid(total);
            assert!(ds > chord - 1e-3 && ds < chord * 1.5 + 1e-3, "{size:?} {radii:?} step {n}: {ds} vs {chord}");
            trip += ds;
        }
        assert!((trip - total).abs() < 1e-2, "{trip} vs {total}");
    }
}

#[test]
fn dash_pattern_closes_at_the_seam() {
    for total in [37.3, 100.0, 251.9, 3.0] {
        for d in [[4.0, 3.0, 0.0], [6.0, 2.5, 1.7], [10.0, 10.0, -4.0]] {
            for n in 0..50 {
                let s = n as f32 * 0.37;
                assert!((dash_cov(s, total, d) - dash_cov(s + total, total, d)).abs() < 1e-3);
                assert!((dash_cov(s, total, d) - dash_cov(s - total, total, d)).abs() < 1e-3);
            }
        }
    }
    // With no phase the pattern starts on a dash: half covered at s = 0, full just after.
    assert!((dash_cov(0.0, 100.0, [4.0, 3.0, 0.0]) - 0.5).abs() < 1e-4);
    assert_eq!(dash_cov(1.0, 100.0, [4.0, 3.0, 0.0]), 1.0);
    // One nominal period of phase is one whole stretched period.
    for n in 0..50 {
        let s = n as f32 * 1.3;
        assert!((dash_cov(s, 100.0, [4.0, 3.0, 7.0]) - dash_cov(s, 100.0, [4.0, 3.0, 0.0])).abs() < 1e-3);
    }
}

#[test]
fn pack_clip_radii_matches_uniform_fine_coarse_and_continuous_encoding() {
    let clip = [0.0, 0.0, 600.0, 600.0];
    assert_eq!(pack_clip_radii(clip, [0.0; 4]), 0);
    // Uniform corners round-trip as exact f32 bits.
    let uniform = pack_clip_radii(clip, [-12.25; 4]);
    assert_eq!(unpack_clip_radii(uniform), [-12.25; 4]);
    // Mixed corners <= 63.5 px quantize to 0.5 px steps.
    let fine = pack_clip_radii(clip, [10.2, 4.8, 0.0, 63.4]);
    assert_eq!(unpack_clip_radii(fine), [10.0, 5.0, 0.0, 63.5]);
    // Mixed corners > 63.5 px quantize to 2.0 px steps and saturate at 254 px.
    let coarse = pack_clip_radii(clip, [-71.3, -280.0, 0.0, -13.1]);
    assert_eq!(unpack_clip_radii(coarse), [-72.0, -254.0, 0.0, -14.0]);
    // Radii clamp to half the shorter clip side.
    let small_clip = [0.0, 0.0, 20.0, 40.0];
    assert_eq!(unpack_clip_radii(pack_clip_radii(small_clip, [50.0, 12.0, 15.0, 10.0])), [10.0; 4]);
}

#[test]
fn pack_clip_radii_clamps_nan_neg_zero_infinities_and_degenerate_clips() {
    let clip = [0.0, 0.0, 40.0, 40.0];
    let uniform_max = f32::from_bits(0x5fff_ffff);

    for nan in [f32::NAN, f32::from_bits(0xffc0_0000), f32::from_bits(0x7f80_0001)] {
        assert_eq!(pack_clip_radii(clip, [nan; 4]), 0);
        assert_eq!(pack_clip_radii(clip, [nan, 0.0, 0.0, 0.0]), 0);
    }
    assert_eq!(
        unpack_clip_radii(pack_clip_radii(clip, [f32::NAN, 8.0, 0.0, 4.5])),
        [0.0, 8.0, 0.0, 4.5]
    );
    let mixed_neg = unpack_clip_radii(pack_clip_radii(clip, [f32::NAN, -8.0, 0.0, -4.5]));
    assert_eq!(mixed_neg, [0.0, -8.0, 0.0, -4.5]);
    assert_eq!(mixed_neg[0].to_bits(), 0);
    assert_eq!(pack_clip_radii(clip, [-0.0; 4]), 0);
    assert_eq!(pack_clip_radii(clip, [f32::INFINITY; 4]), 20.0_f32.to_bits());
    assert_eq!(pack_clip_radii(clip, [f32::NEG_INFINITY; 4]), (-20.0_f32).to_bits());
    assert_eq!(
        pack_clip_radii([0.0, 0.0, 1e35, 1e35], [f32::INFINITY; 4]),
        uniform_max.to_bits()
    );
    assert_eq!(
        pack_clip_radii([0.0, 0.0, 1e35, 1e35], [f32::NEG_INFINITY; 4]),
        (-uniform_max).to_bits()
    );
    for bad_clip in [
        [f32::NAN, 0.0, 40.0, 40.0],
        [0.0, 0.0, 40.0, f32::NAN],
        [f32::INFINITY, 0.0, f32::INFINITY, 40.0],
        [40.0, 0.0, 10.0, 40.0],
        [0.0, 0.0, -0.0, 40.0],
    ] {
        assert_eq!(pack_clip_radii(bad_clip, [10.0; 4]), 0);
        assert_eq!(pack_clip_radii(bad_clip, [-10.0; 4]), 0);
    }
    assert_eq!(pack_clip_radii([0.0, 0.0, f32::INFINITY, 40.0], [30.0; 4]), 20.0_f32.to_bits());
    assert_eq!(
        pack_clip_radii([0.0, 0.0, f32::INFINITY, f32::INFINITY], [f32::INFINITY; 4]),
        uniform_max.to_bits()
    );
}

#[test]
fn inset_radius_keeps_zero_corners_square_under_negative_spread() {
    assert_eq!(inset_radius(0.0, -4.0), 0.0);
    assert_eq!(inset_radius(6.0, -4.0), 10.0);
    assert_eq!(inset_radius(-6.0, -4.0), -10.0);
    assert_eq!(inset_radius(-6.0, 8.0), -0.0);
}

#[test]
fn deco_line_cov_renders_dotted_dashed_and_wavy_in_one_quad() {
    // Dotted 1 px: alternating crisp dots and clear gaps.
    assert_eq!(deco_line_cov([0.5, 0.5], [10.0, 1.0], 1.0, [2.0, 0.0, 0.5, 1.0]), 1.0);
    assert_eq!(deco_line_cov([1.5, 0.5], [10.0, 1.0], 1.0, [2.0, 0.0, 0.5, 1.0]), 0.0);
    assert_eq!(deco_line_cov([2.5, 0.5], [10.0, 1.0], 1.0, [2.0, 0.0, 0.5, 1.0]), 1.0);
    assert_eq!(deco_line_cov([10.5, 0.5], [10.0, 1.0], 1.0, [2.0, 0.0, 0.5, 1.0]), 0.0);

    // Dashed 1 px: 3-on / 2-off.
    let dash_row: Vec<f32> = (0..6)
        .map(|x| deco_line_cov([x as f32 + 0.5, 0.5], [12.0, 1.0], 1.0, [5.0, 3.0, 0.0, 2.0]))
        .collect();
    assert_eq!(dash_row, vec![1.0, 1.0, 1.0, 0.0, 0.0, 1.0]);

    // Wavy 2x (period 12, amp 2, thickness 2, height 6): hits trough at x=3, crest at x=9.
    let uv_wave = [12.0, 2.0, 0.0, 3.0];
    assert!(deco_line_cov([3.0, 5.0], [24.0, 6.0], 2.0, uv_wave) > 0.9);
    assert!(deco_line_cov([3.0, 1.0], [24.0, 6.0], 2.0, uv_wave) < 0.05);
    assert!(deco_line_cov([9.0, 1.0], [24.0, 6.0], 2.0, uv_wave) > 0.9);
    assert!(deco_line_cov([9.0, 5.0], [24.0, 6.0], 2.0, uv_wave) < 0.05);

    // Degenerate zero thickness draws nothing.
    assert_eq!(deco_line_cov([3.0, 3.0], [24.0, 6.0], 0.0, uv_wave), 0.0);
}

#[test]
fn shadow_and_sd_slanted_guard_non_positive_and_non_finite_inputs() {
    // Non-positive or non-finite half-extents / sigma return 0.0 instead of panicking in clamp.
    assert_eq!(shadow([0.0, 0.0], [5.0, -1.0], 10.0, [0.0; 4]), 0.0);
    assert_eq!(shadow([0.0, 0.0], [-5.0, 1.0], 10.0, [0.0; 4]), 0.0);
    assert_eq!(shadow([0.0, 0.0], [5.0, 0.0], 2.0, [0.0; 4]), 0.0);
    assert_eq!(shadow([0.0, 0.0], [0.0, 5.0], 2.0, [0.0; 4]), 0.0);
    assert_eq!(shadow([0.0, 0.0], [5.0, 5.0], 0.0, [0.0; 4]), 0.0);
    assert_eq!(shadow([0.0, 0.0], [5.0, 5.0], -2.0, [0.0; 4]), 0.0);
    assert_eq!(shadow([0.0, 0.0], [5.0, f32::NAN], 2.0, [0.0; 4]), 0.0);
    assert_eq!(shadow([0.0, 0.0], [5.0, 5.0], f32::NAN, [0.0; 4]), 0.0);
    assert_eq!(shadow([0.0, f32::MAX], [5.0, f32::MAX], 2.0, [0.0; 4]), 0.0);
    assert!(shadow([0.0, 0.0], [10.0, 10.0], 2.0, [0.0; 4]) > 0.9);

    // Non-positive or non-finite half-extents / max_t fall back to upright sd instead of panicking.
    for (h, slant) in [
        ([-2.0, 5.0], 0.5),
        ([0.0, 5.0], 0.5),
        ([f32::NAN, 5.0], 0.5),
        ([5.0, f32::NAN], 0.5),
        ([f32::INFINITY, 5.0], 0.5),
        ([f32::MAX, 1e-38], 0.5),
    ] {
        let got = sd_slanted([0.0, 0.0], h, [0.0; 4], slant);
        let expected = sd([0.0, 0.0], h, [0.0; 4]);
        assert!(
            got == expected || (got.is_nan() && expected.is_nan()),
            "h={h:?} slant={slant}: {got} vs {expected}"
        );
    }
    // Valid slanted box keeps its negative interior distance and clamps steep slant to max_t.
    assert!(sd_slanted([0.0, 0.0], [10.0, 5.0], [0.0; 4], 0.5) < 0.0);
    assert_eq!(
        sd_slanted([0.0, 0.0], [4.0, 4.0], [0.0; 4], 10.0),
        sd_slanted([0.0, 0.0], [4.0, 4.0], [0.0; 4], 1.0)
    );

    // Overflowing segment length returns 0.0 instead of NaN / clamp panic.
    assert_eq!(segment([0.0, 0.0], [-f32::MAX, 0.0], [f32::MAX, 0.0], 1.0, true), 0.0);
}

#[test]
fn sd_slanted_guards_non_positive_and_non_finite_dimensions() {
    let p = [1.0, 2.0];
    let radii = [0.0; 4];

    for h in [
        [-0.25, 5.0],
        [0.0, 5.0],
        [5.0, -0.25],
        [5.0, 0.0],
        [f32::INFINITY, f32::INFINITY],
        [f32::INFINITY, 5.0],
        [5.0, f32::INFINITY],
        [f32::NAN, 5.0],
        [5.0, f32::NAN],
        [f32::MAX, f32::MIN_POSITIVE],
        [f32::MIN_POSITIVE, f32::MAX],
    ] {
        let got = sd_slanted(p, h, radii, 0.5);
        let want = sd(p, h, radii);
        if want.is_nan() {
            assert!(got.is_nan(), "h={h:?}: got {got}, expected NaN");
        } else {
            assert_eq!(got.to_bits(), want.to_bits(), "h={h:?}: got {got}, want {want}");
        }
    }

    let slanted = sd_slanted([-18.0, -8.0], [20.0, 10.0], radii, 0.5);
    let upright = sd([-18.0, -8.0], [20.0, 10.0], radii);
    assert!(upright < 0.0 && slanted > 0.0, "valid slant must cut top-left corner: slanted={slanted}, upright={upright}");

    let clamped = sd_slanted([1.0, 2.0], [5.0, 10.0], radii, 2.0);
    let at_limit = sd_slanted([1.0, 2.0], [5.0, 10.0], radii, 0.5);
    assert_eq!(clamped.to_bits(), at_limit.to_bits());
}
