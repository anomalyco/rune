#![forbid(unsafe_code)]

use crate::Light;

#[test]
fn color_preserves_black_and_handles_subnormals_and_non_finite() {
    let black = Light::point(0.0, 0.0, 10.0).color([0.0, 0.0, 0.0]);
    assert_eq!(&black.color[..3], &[0.0, 0.0, 0.0]);
    assert_eq!(black.color[3], 2400.0);

    let bright_then_black = Light::point(0.0, 0.0, 10.0).intensity(4.0).color([0.0, 0.0, 0.0]);
    assert_eq!(&bright_then_black.color[..3], &[0.0, 0.0, 0.0]);

    let black_then_bright = Light::point(0.0, 0.0, 10.0).color([0.0, 0.0, 0.0]).intensity(4.0);
    assert_eq!(&black_then_bright.color[..3], &[0.0, 0.0, 0.0]);

    // Subnormal RGB must normalize cleanly in f64 without overflowing to +inf or 0.0 * +inf = NaN.
    let sub1 = f32::from_bits(1);
    let sub2 = f32::from_bits(2);
    let sub = Light::point(0.0, 0.0, 10.0).color([sub2, sub1, 0.0]).intensity(2.0);
    assert_eq!(sub.color, [2.0, 1.0, 0.0, 2400.0]);

    let mut raw_sub = Light::point(0.0, 0.0, 10.0);
    raw_sub.color[..3].copy_from_slice(&[sub2, sub1, 0.0]);
    assert_eq!(raw_sub.intensity(2.0).color, [2.0, 1.0, 0.0, 2400.0]);

    let min_pos = Light::point(0.0, 0.0, 10.0).color([f32::MIN_POSITIVE, 0.0, 0.0]).intensity(f32::MAX);
    assert_eq!(&min_pos.color[..3], &[f32::MAX, 0.0, 0.0]);

    // Non-finite and negative channels/intensities are sanitized to finite non-negative output.
    let mixed = Light::point(0.0, 0.0, 10.0).color([f32::NAN, 0.5, f32::INFINITY]).intensity(2.0);
    assert_eq!(&mixed.color[..3], &[0.0, 2.0, 0.0]);

    let neg = Light::point(0.0, 0.0, 10.0).color([-1.0, -2.0, -0.0]).intensity(3.0);
    assert_eq!(&neg.color[..3], &[0.0, 0.0, 0.0]);

    for bad_i in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -5.0] {
        let l = Light::point(0.0, 0.0, 10.0).color([1.0, 0.5, 0.25]).intensity(bad_i);
        assert_eq!(&l.color[..3], &[0.0, 0.0, 0.0]);
    }
}

#[test]
fn spot_normalizes_extreme_axes_and_falls_back_on_zero_or_non_finite() {
    let default_down = [0.0, 0.0, -1.0];
    for bad in [
        [0.0, 0.0, 0.0],
        [-0.0, 0.0, -0.0],
        [f32::NAN, 1.0, 0.0],
        [f32::INFINITY, 0.0, 0.0],
        [0.0, f32::NEG_INFINITY, 0.0],
    ] {
        let l = Light::point(0.0, 0.0, 10.0).spot(bad, 0.5);
        assert_eq!(&l.axis[..3], &default_down);
        assert_eq!(l.axis[3], 0.5);
    }

    let huge = Light::point(0.0, 0.0, 10.0).spot([f32::MAX, f32::MAX, 0.0], 0.75);
    let expected = std::f32::consts::FRAC_1_SQRT_2;
    assert!((huge.axis[0] - expected).abs() < 1e-6);
    assert!((huge.axis[1] - expected).abs() < 1e-6);
    assert_eq!(huge.axis[2], 0.0);
    assert_eq!(huge.axis[3], 0.75);

    let tiny = Light::point(0.0, 0.0, 10.0).spot([f32::from_bits(1), 0.0, 0.0], 0.25);
    assert_eq!(&tiny.axis[..3], &[1.0, 0.0, 0.0]);
}
