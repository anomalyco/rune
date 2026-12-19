use super::*;

const DT_60: f64 = 1.0 / 60.0;

#[test]
fn bezier_wheel_ease_advances_on_first_positive_frame_and_ignores_zero_or_catch_up() {
    let mut ease = WheelEase::new(0.0, 120.0, 1.0, WheelCurve::Chromium);
    assert!(ease.is_fresh());

    // Zero, negative, non-finite, and pre-notch catch-up steps keep a fresh ease at rest.
    for dt in [0.0, -DT_60, f64::NAN, f64::NEG_INFINITY] {
        ease.advance(dt, false);
        assert!(ease.is_fresh(), "dt={dt} must keep fresh");
        assert_eq!(ease.value(), 0.0, "dt={dt} must keep offset at 0");
    }
    ease.advance(0.05, true);
    assert!(ease.is_fresh(), "catch-up before first real frame must keep fresh");
    assert_eq!(ease.value(), 0.0, "catch-up before first real frame must keep offset at 0");

    // First six 60 Hz frames match cubic-bezier(0.42, 0, 0.58, 1) over 200 ms starting at frame 1.
    let mut first_six = Vec::with_capacity(6);
    let mut prev = 0.0;
    for frame in 1..=6 {
        ease.advance(DT_60, false);
        assert!(!ease.is_fresh(), "frame {frame} must clear fresh");
        let v = ease.value();
        assert!(v > prev && v < 120.0, "frame {frame} must advance strictly: {prev} -> {v}");
        prev = v;
        first_six.push(v.round() as i64);
    }
    assert_eq!(first_six, [2, 7, 15, 28, 43, 60]);

    // Reaches 120.0 on frame 12 (200 ms); note 12 summed `1.0 / 60.0` steps land 1 ULP under `0.2`.
    for frame in 7..=11 {
        ease.advance(DT_60, false);
        assert!(!ease.done(), "frame {frame} should still be easing");
        assert!(ease.value() < 120.0);
    }
    ease.advance(DT_60, false);
    assert!((ease.value() - 120.0).abs() < 1e-6, "frame 12 should reach 120.0, got {}", ease.value());
    if !ease.done() {
        ease.advance(DT_60, false);
    }
    assert!(ease.done() && ease.value() == 120.0);

    // Exact 0.2 s (2 * 0.1 s, no rounding deficit) completes on the second step without an extra frame.
    let mut exact = WheelEase::new(0.0, 120.0, 1.0, WheelCurve::Chromium);
    exact.advance(0.1, false);
    assert!(!exact.done() && (exact.value() - 60.0).abs() < 1e-3);
    exact.advance(0.1, false);
    assert!(exact.done() && exact.value() == 120.0);

    // Custom CubicBezier also skips catch-up and advances on its first real frame.
    let mut custom = WheelEase::new(0.0, 120.0, 1.0, WheelCurve::CubicBezier(0.0, 0.0, 0.58, 1.0));
    custom.advance(0.05, true);
    assert_eq!(custom.value(), 0.0);
    assert!(custom.is_fresh());
    custom.advance(DT_60, false);
    assert!(!custom.is_fresh() && custom.value() > 0.0 && custom.value() < 120.0);
}

#[test]
fn chromium_wheel_ease_coalesces_before_first_frame_and_retargets_bursts_cleanly() {
    // Stacking a notch after zero/catch-up steps but before the first real frame stays fresh at 0.
    let mut coalesced = WheelEase::new(0.0, 120.0, 1.0, WheelCurve::Chromium);
    coalesced.advance(0.0, false);
    coalesced.advance(0.05, true);
    assert!(coalesced.retarget(240.0, 1.0));
    assert!(coalesced.is_fresh());
    assert_eq!(coalesced.value(), 0.0);
    coalesced.advance(DT_60, false);
    assert!(!coalesced.is_fresh() && coalesced.value() > 0.0 && coalesced.value() < 240.0);
    for _ in 0..20 {
        coalesced.advance(DT_60, false);
        if coalesced.done() {
            break;
        }
    }
    assert!(coalesced.done() && coalesced.value() == 240.0);

    // Mid-flight forward retarget after frame 1 stays monotonic and lands at the stacked target.
    let mut burst = WheelEase::new(0.0, 120.0, 1.0, WheelCurve::Chromium);
    burst.advance(DT_60, false);
    let after_first = burst.value();
    let v_before = burst.velocity();
    assert!(after_first > 0.0 && v_before > 0.0);
    assert!(burst.retarget(240.0, 1.0));
    let mut prev = after_first;
    for _ in 0..30 {
        burst.advance(DT_60, false);
        let cur = burst.value();
        assert!(cur >= prev - 1e-9, "forward burst reversed: {prev} -> {cur}");
        prev = cur;
        if burst.done() {
            break;
        }
    }
    assert!(burst.done() && burst.value() == 240.0);

    // Reversal retarget mid-flight finishes cleanly at the reversed target without overshooting 0.
    let mut rev = WheelEase::new(0.0, 120.0, 1.0, WheelCurve::Chromium);
    for _ in 0..3 {
        rev.advance(DT_60, false);
    }
    assert!(rev.retarget(0.0, 1.0));
    for _ in 0..30 {
        rev.advance(DT_60, false);
        assert!(rev.value() >= -1e-9, "reversal overshot 0: {}", rev.value());
        if rev.done() {
            break;
        }
    }
    assert!(rev.done() && rev.value() == 0.0);
}
