use super::encode_x11_aspect_ratio;

#[test]
fn encodes_exact_integer_and_decimal_ratios() {
    assert_eq!(encode_x11_aspect_ratio((16.0, 9.0)), Some((16, 9)));
    assert_eq!(encode_x11_aspect_ratio((1920.0, 1080.0)), Some((16, 9)));
    assert_eq!(encode_x11_aspect_ratio((9.0, 19.5)), Some((6, 13)));
    assert_eq!(encode_x11_aspect_ratio((2.39, 1.0)), Some((239, 100)));
    assert_eq!(encode_x11_aspect_ratio((1.0, 1.0)), Some((1, 1)));
}

#[test]
fn scales_arbitrary_and_extreme_ratios_safely() {
    let (n, d) = encode_x11_aspect_ratio((std::f32::consts::GOLDEN_RATIO, 1.0)).unwrap();
    assert!(n > 0 && d > 0 && n <= 10_000 && d <= 10_000);
    assert!((f64::from(n) / f64::from(d) - std::f64::consts::GOLDEN_RATIO).abs() < 1e-3);

    // Extreme ratios stay bounded and positive without i32 overflow.
    assert_eq!(encode_x11_aspect_ratio((1e9, 1.0)), Some((10_000, 1)));
    assert_eq!(encode_x11_aspect_ratio((1.0, 1e9)), Some((1, 10_000)));
}

#[test]
fn rejects_non_positive_and_non_finite_ratios() {
    for bad in [
        (0.0, 1.0),
        (1.0, 0.0),
        (-9.0, 16.0),
        (9.0, -16.0),
        (f32::NAN, 1.0),
        (1.0, f32::INFINITY),
        (f32::NEG_INFINITY, 1.0),
    ] {
        assert_eq!(encode_x11_aspect_ratio(bad), None);
    }
}
