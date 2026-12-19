use std::mem::{align_of, size_of};

use bytemuck::Zeroable;

use crate::{
    Blend, ClipCurve, Instance, KIND_LAYER, LayerSpec, MAX_LAYER_BLUR_SIGMA, layer_blur_sigma,
    pack_fade, shader_consts, unpack_clip_radii,
};

const CLIP: [f32; 4] = [10.0, 20.0, 110.0, 80.0]; // 100 x 60 -> half = 30.0
const BOUNDS: [f32; 4] = [10.0, 20.0, 100.0, 60.0];

#[test]
fn layout_sizes_and_defaults() {
    assert_eq!(size_of::<ClipCurve>(), 1);
    assert_eq!(align_of::<ClipCurve>(), 1);
    assert_eq!(size_of::<Option<ClipCurve>>(), 1);
    // `clip_curve` occupies trailing padding next to `blend`; `LayerSpec` stays 16 B.
    assert_eq!(size_of::<LayerSpec>(), 16);
    assert_eq!(align_of::<LayerSpec>(), 4);
    assert_eq!(size_of::<Option<LayerSpec>>(), 16);
    assert_eq!(size_of::<Instance>(), 128);
    assert_eq!(align_of::<Instance>(), 4);

    assert_eq!(ClipCurve::default(), ClipCurve::Circular);
    let d = LayerSpec::default();
    assert_eq!(d.opacity, 1.0);
    assert_eq!(d.blend, Blend::SourceOver);
    assert_eq!(d.blur, 0.0);
    assert_eq!(d.clip_radius, 0.0);
    assert_eq!(d.clip_curve, ClipCurve::Circular);
}

#[test]
fn zero_clip_radius_stays_rectangular_for_both_curves() {
    for radius in [0.0_f32, -0.0_f32] {
        for curve in [ClipCurve::Circular, ClipCurve::Continuous] {
            let inst = Instance::begin_layer(
                BOUNDS,
                CLIP,
                LayerSpec {
                    clip_radius: radius,
                    clip_curve: curve,
                    ..Default::default()
                },
            );
            assert_eq!(inst.fade[3], 0, "radius={radius:?} curve={curve:?}");
            assert_eq!(unpack_clip_radii(inst.fade[3]), [0.0; 4]);
        }
    }
}

#[test]
fn positive_circular_and_continuous_clip_pack_signed_internally() {
    let circular = Instance::begin_layer(
        BOUNDS,
        CLIP,
        LayerSpec {
            clip_radius: 12.5,
            clip_curve: ClipCurve::Circular,
            ..Default::default()
        },
    );
    assert_eq!(circular.fade[3], 12.5_f32.to_bits());
    assert_eq!(unpack_clip_radii(circular.fade[3]), [12.5; 4]);

    let continuous = Instance::begin_layer(
        BOUNDS,
        CLIP,
        LayerSpec {
            clip_radius: 12.5,
            clip_curve: ClipCurve::Continuous,
            ..Default::default()
        },
    );
    assert_eq!(continuous.fade[3], (-12.5_f32).to_bits());
    assert_eq!(unpack_clip_radii(continuous.fade[3]), [-12.5; 4]);

    // Large finite radii clamp to half the shorter clip side (30.0) while preserving curve sign.
    for (curve, want) in [
        (ClipCurve::Circular, 30.0_f32),
        (ClipCurve::Continuous, -30.0_f32),
    ] {
        let clamped = Instance::begin_layer(
            BOUNDS,
            CLIP,
            LayerSpec {
                clip_radius: 999.0,
                clip_curve: curve,
                ..Default::default()
            },
        );
        assert_eq!(clamped.fade[3], want.to_bits());
        assert_eq!(unpack_clip_radii(clamped.fade[3]), [want; 4]);
    }

    // Smallest positive subnormal preserves curve sign; empty clip collapses to 0.
    let tiny = f32::from_bits(1);
    let tiny_cont = Instance::begin_layer(
        BOUNDS,
        CLIP,
        LayerSpec {
            clip_radius: tiny,
            clip_curve: ClipCurve::Continuous,
            ..Default::default()
        },
    );
    assert_eq!(tiny_cont.fade[3], (-tiny).to_bits());

    let empty_clip = Instance::begin_layer(
        BOUNDS,
        [10.0, 20.0, 10.0, 80.0],
        LayerSpec {
            clip_radius: 12.0,
            clip_curve: ClipCurve::Continuous,
            ..Default::default()
        },
    );
    assert_eq!(empty_clip.fade[3], 0);
}

#[test]
fn negative_and_non_finite_clip_radii_sanitize_to_rectangular() {
    let invalid = [
        -0.001_f32,
        -8.0,
        -f32::from_bits(1),
        -f32::MAX,
        f32::NEG_INFINITY,
        f32::INFINITY,
        f32::NAN,
        -f32::NAN,
    ];
    for radius in invalid {
        for curve in [ClipCurve::Circular, ClipCurve::Continuous] {
            let inst = Instance::begin_layer(
                BOUNDS,
                CLIP,
                LayerSpec {
                    clip_radius: radius,
                    clip_curve: curve,
                    ..Default::default()
                },
            );
            assert_eq!(
                inst.fade[3], 0,
                "invalid radius={radius:?} curve={curve:?} must pack as rectangular"
            );
            assert_eq!(unpack_clip_radii(inst.fade[3]), [0.0; 4]);
        }
    }
}

#[test]
fn round_clip_pack_unpack_round_trip_and_fade_isolation() {
    let mut inst = Instance {
        rect: BOUNDS,
        clip: CLIP,
        fade: pack_fade([4.0, -8.0, 6.0, 2.0], CLIP, CLIP),
        ..Instance::zeroed()
    };
    let edge_words = [inst.fade[0], inst.fade[1], inst.fade[2]];

    let cases: &[(f32, ClipCurve, f32)] = &[
        (0.0, ClipCurve::Circular, 0.0),
        (0.0, ClipCurve::Continuous, 0.0),
        (6.25, ClipCurve::Circular, 6.25),
        (6.25, ClipCurve::Continuous, -6.25),
        (30.0, ClipCurve::Continuous, -30.0),
        (f32::MAX, ClipCurve::Circular, 30.0),
        (f32::MAX, ClipCurve::Continuous, -30.0),
        (-12.0, ClipCurve::Circular, 0.0),
        (-12.0, ClipCurve::Continuous, 0.0),
        (f32::NAN, ClipCurve::Continuous, 0.0),
        (f32::INFINITY, ClipCurve::Circular, 0.0),
    ];
    for &(radius, curve, want) in cases {
        inst.round_clip(radius, curve);
        assert_eq!(
            [inst.fade[0], inst.fade[1], inst.fade[2]],
            edge_words,
            "round_clip must not disturb edge-fade words"
        );
        if want == 0.0 {
            assert_eq!(inst.fade[3], 0, "radius={radius:?} curve={curve:?}");
        } else {
            assert_ne!(
                inst.fade[3] & shader_consts::CLIP_RADII_MIXED_TAG,
                shader_consts::CLIP_RADII_MIXED_TAG,
                "uniform clip radius must not collide with mixed-radii tag"
            );
            assert_eq!(inst.fade[3], want.to_bits());
        }
        assert_eq!(unpack_clip_radii(inst.fade[3]), [want; 4]);
    }
}

#[test]
fn begin_layer_preserves_filter_and_composite_fields_with_continuous_clip() {
    let inst = Instance::begin_layer(
        BOUNDS,
        CLIP,
        LayerSpec {
            opacity: 0.6,
            blend: Blend::PlusLighter,
            blur: 8.0,
            clip_radius: 14.0,
            clip_curve: ClipCurve::Continuous,
        },
    );
    assert_eq!(inst.rect, BOUNDS);
    assert_eq!(inst.clip, CLIP);
    assert_eq!(inst.fill, [0.0, 0.0, 0.0, 0.6]);
    assert_eq!(inst.params[0], shader_consts::LAYER_ADDITIVE_PARAM);
    assert_eq!(inst.params[1], KIND_LAYER);
    assert_eq!(inst.params[2], 8.0);
    assert_eq!(unpack_clip_radii(inst.fade[3]), [-14.0; 4]);

    assert_eq!(layer_blur_sigma(-4.0), 0.0);
    assert_eq!(layer_blur_sigma(f32::NAN), 0.0);
    assert_eq!(layer_blur_sigma(128.0), MAX_LAYER_BLUR_SIGMA);
}

#[test]
fn layer_isolated_bit_roundtrips_orthogonally_with_blend_and_blend_mode() {
    use crate::BlendMode;

    let plain = Instance::begin_layer(BOUNDS, CLIP, LayerSpec::default());
    assert!(!plain.layer_isolated());
    assert_eq!(plain.params[0], 0.0);

    // Non-layer instances ignore with_isolated / isolated and report false.
    let end = Instance::end_layer().isolated();
    assert!(!end.layer_isolated());
    assert_eq!(end.params[0], 0.0);

    for blend in [Blend::SourceOver, Blend::PlusLighter] {
        for &mode in &BlendMode::ALL {
            let base = Instance::begin_layer(
                BOUNDS,
                CLIP,
                LayerSpec { blend, ..Default::default() },
            )
            .with_blend_mode(mode);
            assert!(!base.layer_isolated());

            let mut iso = base.isolated();
            assert!(iso.layer_isolated(), "isolated() must set flag for ({blend:?}, {mode:?})");
            assert_eq!(iso.layer_blend(), blend);
            assert_eq!(iso.layer_blend_mode(), mode);

            // Setting blend_mode after isolated() preserves the isolation bit.
            let changed = iso.with_blend_mode(BlendMode::SrcIn);
            assert!(changed.layer_isolated());
            assert_eq!(changed.layer_blend(), blend);
            assert_eq!(changed.layer_blend_mode(), BlendMode::SrcIn);

            // scale_opacity preserves isolation, blend, and blend_mode.
            iso.scale_opacity(0.5);
            assert!(iso.layer_isolated());
            assert_eq!(iso.layer_blend(), blend);
            assert_eq!(iso.layer_blend_mode(), mode);

            // Clearing isolation restores the exact legacy params[0] encoding.
            let cleared = iso.with_isolated(false);
            assert!(!cleared.layer_isolated());
            assert_eq!(cleared.layer_blend(), blend);
            assert_eq!(cleared.layer_blend_mode(), mode);
            assert_eq!(cleared.params[0], base.params[0]);
        }
    }
}

#[test]
fn layer_filter_and_mips_defaults_sizes_and_mip_counts() {
    use std::mem::{align_of, size_of};
    use crate::{LayerFilter, layer_mip_level_count};

    assert_eq!(LayerFilter::default(), LayerFilter::Linear);
    assert!(LayerFilter::Linear.is_linear());
    assert!(!LayerFilter::Nearest.is_linear());
    assert!(!LayerFilter::Sharp.is_linear());
    assert_eq!(size_of::<LayerFilter>(), 1);
    assert_eq!(align_of::<LayerFilter>(), 1);
    assert_eq!(size_of::<Option<LayerFilter>>(), 1);
    assert_eq!(LayerFilter::from_u8(0), Some(LayerFilter::Linear));
    assert_eq!(LayerFilter::from_u8(1), Some(LayerFilter::Nearest));
    assert_eq!(LayerFilter::from_u8(2), Some(LayerFilter::Sharp));
    assert_eq!(LayerFilter::from_u8(3), None);

    assert_eq!(layer_mip_level_count(0, 0), 1);
    assert_eq!(layer_mip_level_count(1, 1), 1);
    assert_eq!(layer_mip_level_count(2, 1), 2);
    assert_eq!(layer_mip_level_count(3, 2), 2);
    assert_eq!(layer_mip_level_count(4, 4), 3);
    assert_eq!(layer_mip_level_count(64, 64), 7);
    assert_eq!(layer_mip_level_count(256, 128), 9);
    assert_eq!(layer_mip_level_count(u32::MAX, 1), 32);
}

#[test]
fn layer_filter_and_mips_roundtrip_orthogonally_with_layer_flags() {
    use crate::{BlendMode, LayerFilter};

    let end = Instance::end_layer().with_layer_filter(LayerFilter::Sharp).with_layer_mips(true);
    assert_eq!(end.layer_filter(), LayerFilter::Linear);
    assert!(!end.layer_mips());
    assert_eq!(end.params[0], 0.0);

    for blend in [Blend::SourceOver, Blend::PlusLighter] {
        for &mode in &[BlendMode::Normal, BlendMode::Multiply, BlendMode::SrcIn] {
            for isolated in [false, true] {
                let base = Instance::begin_layer(BOUNDS, CLIP, LayerSpec { blend, ..Default::default() })
                    .with_blend_mode(mode)
                    .with_isolated(isolated);
                for filter in [LayerFilter::Linear, LayerFilter::Nearest, LayerFilter::Sharp] {
                    for mips in [false, true] {
                        let inst = base.with_layer_filter(filter).with_layer_mips(mips);
                        assert_eq!(inst.layer_filter(), filter);
                        assert_eq!(inst.layer_mips(), mips);
                        assert_eq!(inst.layer_blend(), blend);
                        assert_eq!(inst.layer_blend_mode(), mode);
                        assert_eq!(inst.layer_isolated(), isolated);

                        // Updating blend_mode and isolation preserves filter and mips.
                        let rebound = inst.with_blend_mode(BlendMode::Screen).with_isolated(!isolated);
                        assert_eq!(rebound.layer_filter(), filter);
                        assert_eq!(rebound.layer_mips(), mips);
                        assert_eq!(rebound.layer_blend(), blend);

                        // Resetting filter and mips restores the exact legacy encoding.
                        let reset = inst.with_layer_filter(LayerFilter::Linear).with_layer_mips(false);
                        assert_eq!(reset.params[0], base.params[0]);
                    }
                }
            }
        }
    }
}
