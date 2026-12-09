use super::{pack_clip_radii, shader_consts, unpack_clip_radii};

#[test]
fn pack_clip_radii_maps_nan_and_neg_zero_to_zero() {
    let clip = [0.0, 0.0, 40.0, 40.0];
    for nan in [
        f32::NAN,
        f32::from_bits(0xffc0_0000), // negative quiet NaN
        f32::from_bits(0x7f80_0001), // positive signaling NaN
        f32::from_bits(0xff80_0001), // negative signaling NaN
    ] {
        assert_eq!(pack_clip_radii(clip, [nan; 4]), 0, "uniform NaN {:#010x}", nan.to_bits());
        assert_eq!(pack_clip_radii(clip, [nan, 0.0, 0.0, 0.0]), 0, "single NaN + zeros");
        assert_eq!(pack_clip_radii(clip, [0.0, nan, 0.0, nan]), 0, "alternating NaN + zeros");
    }

    // Mixed NaN lanes become +0.0 while keeping circular and continuous sibling corners intact.
    let mixed_pos = unpack_clip_radii(pack_clip_radii(clip, [f32::NAN, 8.0, 0.0, 4.5]));
    assert_eq!(mixed_pos, [0.0, 8.0, 0.0, 4.5]);
    assert_eq!(mixed_pos[0].to_bits(), 0);

    let mixed_neg = unpack_clip_radii(pack_clip_radii(clip, [f32::NAN, -8.0, 0.0, -4.5]));
    assert_eq!(mixed_neg, [0.0, -8.0, 0.0, -4.5]);
    assert_eq!(mixed_neg[0].to_bits(), 0);
    assert_eq!(mixed_neg[2].to_bits(), 0);

    let big = [0.0, 0.0, 600.0, 600.0];
    assert_eq!(
        unpack_clip_radii(pack_clip_radii(big, [f32::NAN, 120.0, 0.0, 80.0])),
        [0.0, 120.0, 0.0, 80.0]
    );

    // -0.0 normalizes to exact zero bits (0x0000_0000), never 0x8000_0000.
    assert_eq!(pack_clip_radii(clip, [-0.0; 4]), 0);
    assert_eq!(pack_clip_radii(clip, [-0.0, 0.0, -0.0, 0.0]), 0);
    assert_eq!(unpack_clip_radii(0), [0.0; 4]);
}

#[test]
fn pack_clip_radii_clamps_infinities_signed_continuous_and_normal_radii() {
    let clip = [0.0, 0.0, 40.0, 40.0];
    let uniform_max = f32::from_bits(shader_consts::CLIP_RADII_MIXED_TAG - 1);

    // Normal uniform radii preserve sign (negative = continuous corners) and clamp to half.
    assert_eq!(unpack_clip_radii(pack_clip_radii(clip, [12.25; 4])), [12.25; 4]);
    assert_eq!(unpack_clip_radii(pack_clip_radii(clip, [-12.25; 4])), [-12.25; 4]);
    assert_eq!(pack_clip_radii(clip, [25.0; 4]), 20.0_f32.to_bits());
    assert_eq!(pack_clip_radii(clip, [-25.0; 4]), (-20.0_f32).to_bits());

    // +Inf and -Inf clamp cleanly to +/- half clip extent.
    assert_eq!(pack_clip_radii(clip, [f32::INFINITY; 4]), 20.0_f32.to_bits());
    assert_eq!(pack_clip_radii(clip, [f32::NEG_INFINITY; 4]), (-20.0_f32).to_bits());
    assert_eq!(
        unpack_clip_radii(pack_clip_radii(clip, [f32::INFINITY, 0.0, 8.0, f32::NAN])),
        [20.0, 0.0, 8.0, 0.0]
    );
    assert_eq!(
        unpack_clip_radii(pack_clip_radii(clip, [f32::NEG_INFINITY, 0.0, -8.0, f32::NAN])),
        [-20.0, 0.0, -8.0, 0.0]
    );

    // Huge clips saturate uniform +/-Inf below the mixed tag and mixed +Inf at coarse max (254 px).
    let huge = [0.0, 0.0, 1e35, 1e35];
    let pos_word = pack_clip_radii(huge, [f32::INFINITY; 4]);
    let neg_word = pack_clip_radii(huge, [f32::NEG_INFINITY; 4]);
    assert_ne!(pos_word & shader_consts::CLIP_RADII_MIXED_TAG, shader_consts::CLIP_RADII_MIXED_TAG);
    assert_ne!(neg_word & shader_consts::CLIP_RADII_MIXED_TAG, shader_consts::CLIP_RADII_MIXED_TAG);
    assert_eq!(pos_word, uniform_max.to_bits());
    assert_eq!(neg_word, (-uniform_max).to_bits());
    assert_eq!(
        unpack_clip_radii(pack_clip_radii(huge, [f32::INFINITY, 0.0, 0.0, f32::NAN])),
        [254.0, 0.0, 0.0, 0.0]
    );
}

#[test]
fn pack_clip_radii_handles_non_finite_and_non_positive_clip_extents() {
    let degenerate_clips = [
        [f32::NAN, 0.0, 40.0, 40.0],
        [0.0, f32::NAN, 40.0, 40.0],
        [0.0, 0.0, f32::NAN, 40.0],
        [0.0, 0.0, 40.0, f32::NAN],
        [f32::NAN; 4],
        [f32::INFINITY, 0.0, f32::INFINITY, 40.0],
        [f32::NEG_INFINITY, 0.0, f32::NEG_INFINITY, 40.0],
        [f32::INFINITY, 0.0, 40.0, 40.0],
        [0.0, 0.0, f32::NEG_INFINITY, 40.0],
        [40.0, 0.0, 10.0, 40.0],
        [0.0, 40.0, 40.0, 10.0],
        [10.0, 0.0, 10.0, 40.0],
        [0.0, 0.0, -0.0, 40.0],
    ];
    for clip in degenerate_clips {
        for radii in [[10.0; 4], [-10.0; 4], [10.0, 4.0, 0.0, 8.0], [f32::INFINITY; 4], [f32::NAN; 4]] {
            assert_eq!(pack_clip_radii(clip, radii), 0, "clip={clip:?} radii={radii:?}");
        }
    }

    // One infinite axis clamps to half the finite axis; two infinite axes saturate at UNIFORM_MAX.
    let uniform_max = f32::from_bits(shader_consts::CLIP_RADII_MIXED_TAG - 1);
    assert_eq!(pack_clip_radii([0.0, 0.0, f32::INFINITY, 40.0], [30.0; 4]), 20.0_f32.to_bits());
    assert_eq!(pack_clip_radii([0.0, 0.0, f32::INFINITY, 40.0], [f32::NAN; 4]), 0);
    assert_eq!(pack_clip_radii([0.0, 0.0, f32::INFINITY, f32::INFINITY], [8.0; 4]), 8.0_f32.to_bits());
    assert_eq!(
        pack_clip_radii([0.0, 0.0, f32::INFINITY, f32::INFINITY], [f32::INFINITY; 4]),
        uniform_max.to_bits()
    );
    assert_eq!(
        pack_clip_radii([f32::NEG_INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::INFINITY], [f32::NEG_INFINITY; 4]),
        (-uniform_max).to_bits()
    );
    assert_eq!(pack_clip_radii([0.0, 0.0, f32::INFINITY, f32::INFINITY], [f32::NAN; 4]), 0);
}
