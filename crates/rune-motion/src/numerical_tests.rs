//! Regression tests for numerical safety, degenerate durations, wide angles, and clock hygiene.

use crate::layer::{Eps, Kind, Layer, proportional_tween};
use crate::math::sin_cos;
use crate::prelude::*;
use crate::{Choreography, CubicBezier, Cycle, Keyframe, PropClass, REDUCED_FADE, StepPosition};

const _: () = {
    let b = CubicBezier::new(f32::NAN, 0.0, f32::INFINITY, 1.0);
    assert!(b.x1 == 0.0 && b.x2 == 1.0);
    let neg = CubicBezier::new(f32::NEG_INFINITY, 0.0, f32::NAN, 1.0);
    assert!(neg.x1 == 0.0 && neg.x2 == 0.0);
};

const TINY_SUBNORMAL: f32 = f32::from_bits(1);

#[test]
fn piecewise_and_cubic_easings_never_panic_or_emit_nan_on_malformed_inputs() {
    const MALFORMED: &[Easing] = &[
        Easing::Linear,
        Easing::EASE_IN_OUT,
        Easing::Steps(4, StepPosition::Start),
        Easing::Steps(4, StepPosition::End),
        Easing::Steps(4, StepPosition::None),
        Easing::Steps(4, StepPosition::Both),
        Easing::Steps(0, StepPosition::End),
        Easing::Piecewise(&[]),
        Easing::Piecewise(&[[0.5, 0.25]]),
        Easing::Piecewise(&[[0.5, f32::NAN]]),
        Easing::Piecewise(&[[0.5, f32::INFINITY]]),
        Easing::Piecewise(&[[f32::NAN, 0.0], [1.0, 1.0]]),
        Easing::Piecewise(&[[0.0, 0.0], [f32::INFINITY, 1.0]]),
        Easing::Piecewise(&[[0.0, 0.0], [0.5, f32::NAN], [1.0, 1.0]]),
        Easing::Piecewise(&[[0.8, 0.0], [0.2, 1.0]]),
        Easing::Piecewise(&[[0.0, 0.0], [TINY_SUBNORMAL, 1.0]]),
        Easing::Piecewise(&[[0.0, -f32::MAX], [TINY_SUBNORMAL, f32::MAX]]),
        Easing::CubicBezier(CubicBezier { x1: f32::NAN, y1: 0.0, x2: 0.5, y2: 1.0 }),
        Easing::CubicBezier(CubicBezier { x1: 0.2, y1: f32::INFINITY, x2: 0.5, y2: 1.0 }),
        Easing::CubicBezier(CubicBezier { x1: 0.2, y1: 0.0, x2: f32::NEG_INFINITY, y2: 1.0 }),
        Easing::CubicBezier(CubicBezier { x1: 0.2, y1: f32::MAX, x2: 0.8, y2: -f32::MAX }),
    ];

    for easing in MALFORMED {
        for x in [f32::NAN, f32::NEG_INFINITY, f32::INFINITY, -1.0, 0.0, TINY_SUBNORMAL, 0.5, 1.0, 2.0] {
            let (y, dy) = easing.eval_with_slope(x);
            assert!(y.is_finite() && dy.is_finite(), "easing={easing:?} x={x}: ({y}, {dy})");
        }
        assert_eq!(easing.eval_with_slope(f32::NAN), (0.0, 0.0));
        assert_eq!(easing.eval_with_slope(f32::INFINITY), easing.eval_with_slope(1.0));
        assert_eq!(easing.eval_with_slope(f32::NEG_INFINITY), easing.eval_with_slope(0.0));
    }

    // Direct `CubicBezier::eval_with_slope` guards match `Easing::eval_with_slope`.
    let bad_cubic = CubicBezier { x1: f32::NAN, y1: 0.0, x2: 0.5, y2: 1.0 };
    assert_eq!(bad_cubic.eval_with_slope(f32::NAN), (0.0, 0.0));
    assert_eq!(bad_cubic.eval_with_slope(0.4), (0.4, 1.0));
    assert_eq!(bad_cubic.eval_with_slope(f32::INFINITY), (1.0, 1.0));
    assert_eq!(bad_cubic.eval_with_slope(f32::NEG_INFINITY), (0.0, 1.0));

    // Unsorted piecewise falls back to clamped linear instead of panicking inside `f32::clamp`.
    let unsorted = Easing::Piecewise(&[[1.0, 0.0], [0.0, 1.0]]);
    assert_eq!(unsorted.eval_with_slope(0.3), (0.3, 1.0));
    assert_eq!(unsorted.eval_with_slope(-0.5), (0.0, 1.0));
    assert_eq!(unsorted.eval_with_slope(1.5), (1.0, 1.0));

    // Single-stop piecewise preserves finite value and falls back on non-finite value.
    assert_eq!(Easing::Piecewise(&[[0.5, 0.25]]).eval_with_slope(0.8), (0.25, 0.0));
    assert_eq!(Easing::Piecewise(&[[0.5, f32::NAN]]).eval_with_slope(0.8), (0.8, 1.0));

    // Subnormal `dx` at `x = 0.0` must not compute `0.0 * Inf = NaN`.
    let (y0, s0) = Easing::Piecewise(&[[0.0, 0.0], [TINY_SUBNORMAL, 1.0]]).eval_with_slope(0.0);
    assert_eq!(y0, 0.0);
    assert!(s0.is_finite());
}

#[test]
fn infinite_and_degenerate_tweens_hermites_decays_and_springs_settle_cleanly() {
    let eps = Eps { pos: 1e-3, vel: 1e-2 };
    let bad_durs = [0.0_f32, -0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY];

    for d in bad_durs {
        assert_eq!(proportional_tween(d, true, 0.0, 1.0, 0.5, 0.0), (0.0, 0.0));
        assert_eq!(Layer::tween(d, Easing::Linear, 0.0, -1.0, 0.0).kind, Kind::Rest);
        assert_eq!(Layer::hermite(d, 0.0, -1.0, 0.0, 0.0).kind, Kind::Rest);
    }

    // Non-finite state and sub-picosecond Hermite overflow collapse to `Layer::REST`.
    assert_eq!(Layer::tween(0.5, Easing::Linear, f64::NAN, -1.0, 0.0).kind, Kind::Rest);
    assert_eq!(Layer::tween(0.5, Easing::Linear, 0.0, f32::INFINITY, 0.0).kind, Kind::Rest);
    assert_eq!(Layer::tween(0.5, Easing::Linear, 0.0, -1.0, f32::NAN).kind, Kind::Rest);
    assert_eq!(Layer::tween(0.5, Easing::Linear, 0.0, 0.0, 0.0).kind, Kind::Rest);
    assert_eq!(Layer::tween(TINY_SUBNORMAL, Easing::Linear, 0.0, -1.0, 0.0).kind, Kind::Rest);

    let capped_tween = Layer::tween(1e12, Easing::Linear, 10.0, -1.0, 0.0);
    assert_eq!(capped_tween.kind, Kind::Tween);
    assert_eq!(capped_tween.end, 130.0);

    assert_eq!(Layer::hermite(1e-16, 0.0, 1.0, 0.0, 0.0).kind, Kind::Rest);
    assert_eq!(Layer::hermite(0.5, 0.0, 0.0, 0.0, 0.0).kind, Kind::Rest);
    assert_eq!(Layer::hermite(0.5, f64::INFINITY, 1.0, 0.0, 0.0).kind, Kind::Rest);
    assert_eq!(Layer::hermite(0.5, 0.0, 1.0, f32::NAN, 0.0).kind, Kind::Rest);
    assert_eq!(Layer::hermite(0.5, 0.0, 1.0, 0.0, f32::NEG_INFINITY).kind, Kind::Rest);
    let capped_hermite = Layer::hermite(1e12, 5.0, 1.0, 0.0, 0.0);
    assert_eq!(capped_hermite.kind, Kind::Poly);
    assert_eq!(capped_hermite.end, 125.0);

    // Decay guards.
    assert_eq!(Decay { rate: f32::INFINITY }.k(), Decay::IOS_NORMAL.rate);
    assert_eq!(Decay { rate: f32::NEG_INFINITY }.k(), Decay::IOS_NORMAL.rate);
    assert_eq!(Decay { rate: f32::NAN }.k(), Decay::IOS_NORMAL.rate);
    assert_eq!(Layer::decay(f32::INFINITY, 0.0, 100.0, eps).kind, Kind::Rest);
    assert_eq!(Layer::decay(f32::NAN, 0.0, 100.0, eps).kind, Kind::Rest);
    assert_eq!(Layer::decay(0.0, 0.0, 100.0, eps).kind, Kind::Rest);
    assert_eq!(Layer::decay(-1.0, 0.0, 100.0, eps).kind, Kind::Rest);
    assert_eq!(Layer::decay(2.0, f64::NAN, 100.0, eps).kind, Kind::Rest);
    assert_eq!(Layer::decay(2.0, 0.0, f32::INFINITY, eps).kind, Kind::Rest);
    assert_eq!(Layer::decay(1e-3, 0.0, f32::MAX, eps).kind, Kind::Rest);

    // Spring guards on non-finite inputs and degenerate struct literals.
    let ok = Spring::new(0.3, 0.2);
    assert_eq!(Layer::spring_unbounded(ok, f64::NAN, 1.0, 0.0).kind, Kind::Rest);
    assert_eq!(Layer::spring_unbounded(ok, 0.0, f32::NAN, 0.0).kind, Kind::Rest);
    assert_eq!(Layer::spring_unbounded(ok, 0.0, 1.0, f32::INFINITY).kind, Kind::Rest);
    assert_eq!(Layer::spring_unbounded(ok, 0.0, 0.0, 0.0).kind, Kind::Rest);
    assert_eq!(Layer::spring_unbounded(Spring { duration: 0.0, bounce: 0.0 }, 0.0, 1.0, 0.0).kind, Kind::Rest);
    assert_eq!(Layer::spring_unbounded(Spring { duration: 1e-18, bounce: 0.0 }, 0.0, 10.0, 0.0).kind, Kind::Rest);
    assert_eq!(Layer::spring_unbounded(Spring { duration: 0.5, bounce: 1.0 }, 0.0, 1.0, 0.0).kind, Kind::Rest);
    assert_eq!(Layer::spring_unbounded(Spring { duration: 0.5, bounce: -1.0 }, 0.0, 1.0, 0.0).kind, Kind::Rest);
    assert_eq!(Layer::spring_unbounded(Spring { duration: f32::NAN, bounce: 0.0 }, 0.0, 1.0, 0.0).kind, Kind::Rest);

    // End-to-end store: infinite tween, proportional tween, Hermite keyframes, and +Inf decay settle.
    let mut store = AnimationStore::new();
    let n1 = NodeId(1);
    store.set(n1, prop::OPACITY, 0.0);
    store.animate(n1, prop::OPACITY, 1.0, Curve::linear(f32::INFINITY));
    store.tick_at(0.0);
    assert!(!store.is_animating(n1, prop::OPACITY));
    assert_eq!(store.get(n1, prop::OPACITY), Some(1.0));

    store.animate(n1, prop::OPACITY, 0.2, Curve::tween_proportional(f32::INFINITY, Easing::Linear));
    store.tick_at(0.0);
    assert!(!store.is_animating(n1, prop::OPACITY));
    assert_eq!(store.get(n1, prop::OPACITY), Some(0.2));

    let kf = Keyframes::new()
        .delay(f32::INFINITY)
        .linear(0.5_f32, f32::INFINITY)
        .cubic(0.75, f32::NAN)
        .cubic(1.0, 1e-16);
    assert_eq!(Keyframe::Linear { value: 0.0_f32, duration: f32::INFINITY, easing: Easing::Linear }.duration(), 0.0);
    assert!((kf.duration() - 1e-16).abs() < 1e-20);
    let n2 = NodeId(2);
    store.set(n2, prop::OPACITY, 0.0);
    store.play_keyframes(n2, prop::OPACITY, &kf);
    store.tick_at(0.016);
    assert!(!store.is_animating(n2, prop::OPACITY));
    assert_eq!(store.get(n2, prop::OPACITY), Some(1.0));

    let n3 = NodeId(3);
    store.set(n3, prop::OPACITY, 0.0);
    store.release(n3, prop::OPACITY, 50.0, Release::Decay(Decay { rate: f32::INFINITY }));
    store.tick_at(15.0);
    assert!(!store.running());
    assert!(store.get(n3, prop::OPACITY).unwrap().is_finite());
}

#[test]
fn cycle_normalizes_non_finite_fps_and_samples_safely_on_degenerate_periods() {
    let base = Cycle {
        period: 1.0,
        phase: 0.0,
        stops: &[(0.0, 0.2), (1.0, 0.8)],
        still: 0.4,
        fps: Cycle::DISPLAY_RATE,
    };
    for raw in [Cycle::DISPLAY_RATE, -0.0, -5.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(Cycle { fps: raw, ..base }.frame_interval(), None, "fps={raw:?}");
    }
    assert_eq!(Cycle { fps: 0.25, ..base }.frame_interval(), Some(1.0));
    assert_eq!(Cycle { fps: 20.0, ..base }.frame_interval(), Some(1.0 / 20.0));

    // Degenerate periods, phases, timestamps, and non-finite `still` fallback.
    assert_eq!(Cycle { period: 0.0, ..base }.sample(0.5), 0.4);
    assert_eq!(Cycle { period: -2.0, ..base }.sample(0.5), 0.4);
    assert_eq!(Cycle { period: f32::NAN, ..base }.sample(0.5), 0.4);
    assert_eq!(Cycle { period: f32::INFINITY, ..base }.sample(0.5), 0.4);
    assert_eq!(Cycle { phase: f32::NAN, ..base }.sample(0.5), 0.4);
    assert_eq!(base.sample(f64::NAN), 0.4);
    assert_eq!(base.sample(f64::INFINITY), 0.4);
    assert_eq!(Cycle { period: 0.0, still: f32::NAN, ..base }.sample(0.5), 1.0);
    assert_eq!(Cycle { period: 0.0, still: f32::INFINITY, ..base }.sample(0.5), 1.0);
    assert_eq!(Cycle { period: TINY_SUBNORMAL, ..base }.sample(f64::MAX), 0.4);

    // Malformed stop coordinates and overflow spans.
    const BAD_STOPS: &[&[(f32, f32)]] = &[
        &[],
        &[(0.0, f32::NAN)],
        &[(0.0, 0.2), (0.5, f32::INFINITY)],
        &[(f32::NAN, 0.2), (1.0, 0.8)],
        &[(-f32::MAX, 0.1), (f32::MAX, 0.9)],
        &[(0.0, -f32::MAX), (1.0, f32::MAX)],
    ];
    for &stops in BAD_STOPS {
        let c = Cycle { stops, ..base };
        for t in [0.0, 0.25, 0.5, 0.9, -0.3] {
            let y = c.sample(t);
            assert!(y.is_finite(), "stops={stops:?} t={t}: {y}");
        }
    }
}

#[test]
fn non_finite_curve_durations_are_instant_and_unblock_cue_arrived() {
    for bad in [0.0_f32, -0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        for curve in [
            Curve::linear(bad),
            Curve::Hermite { duration: bad, end_velocity: 0.0 },
            Curve::Spring(Spring { duration: bad, bounce: 0.0 }),
        ] {
            assert!(curve.is_instant(), "{curve:?} should be instant");
            let d = curve.logical_duration();
            assert!(d.is_finite() && d == 0.0, "{curve:?} logical_duration={d}");
        }
    }
    assert!(!Curve::linear(0.25).is_instant());
    assert_eq!(Curve::linear(0.25).logical_duration(), 0.25);
    assert!(!Curve::Spring(Spring::new(0.3, 0.0)).is_instant());
    assert_eq!(Curve::Spring(Spring::new(0.3, 0.0)).logical_duration(), 0.3);

    // Reduced-motion fade contract still caps +Inf tween/Hermite durations instead of snapping.
    assert_eq!(PropClass::Opacity.reduce(Curve::tween(f32::INFINITY, Easing::Linear)), REDUCED_FADE);
    assert_eq!(
        PropClass::Opacity.reduce_preserving_easing(Curve::tween(f32::INFINITY, Easing::Linear)),
        Curve::tween(0.18, Easing::Linear),
    );
    assert_eq!(PropClass::Opacity.reduce(Curve::tween(f32::NAN, Easing::Linear)), Curve::Instant);
    assert_eq!(PropClass::Opacity.reduce(Curve::tween(f32::NEG_INFINITY, Easing::Linear)), Curve::Instant);

    for bad in [f32::INFINITY, f32::NEG_INFINITY, f32::NAN] {
        let mut store = AnimationStore::new();
        let (a, b) = (NodeId(1), NodeId(2));
        store.set(a, prop::OPACITY, 0.0);
        store.set(b, prop::OPACITY, 0.0);
        let mut ch = Choreography::new();
        let s1 = ch.step(Cue::now(), |s| {
            s.animate(a, prop::OPACITY, 1.0, Curve::linear(bad));
        });
        let s2 = ch.step(Cue::arrived(s1), |s| {
            s.animate(b, prop::OPACITY, 1.0, Curve::Instant);
        });
        store.set_time(0.0);
        ch.tick(&mut store);
        store.tick();
        assert_eq!(ch.start_time(s2), Some(0.0), "bad={bad:?} blocked Cue::arrived");
        assert!(ch.is_done(&store), "bad={bad:?} left choreography unfinished");
        assert_eq!(store.get(a, prop::OPACITY), Some(1.0));
        assert_eq!(store.get(b, prop::OPACITY), Some(1.0));
    }
}

#[test]
fn sin_cos_wide_angles_and_clocks_stay_bounded_and_finite() {
    assert_eq!(sin_cos(f32::NAN), (0.0, 1.0));
    assert_eq!(sin_cos(f32::INFINITY), (0.0, 1.0));
    assert_eq!(sin_cos(f32::NEG_INFINITY), (0.0, 1.0));

    let just_over_1e5 = f32::from_bits(1e5_f32.to_bits() + 1);
    let pow2_25 = 33_554_432.0_f32;
    let pow2_89 = f32::from_bits(0x6c00_0000);
    let angles = [
        1e5_f32, -1e5, just_over_1e5, -just_over_1e5, 2e5, -2e5, 1e6, -1e6, 1e7, -1e7, pow2_25, -pow2_25, 1e9, -1e9,
        1e12, -1e12, 1e13, -1e13, 1e20, -1e20, pow2_89, -pow2_89, 1e30, -1e30, f32::MAX, f32::MIN,
    ];
    for x in angles {
        let (s, c) = sin_cos(x);
        assert!(s.is_finite() && c.is_finite(), "x={x}: ({s}, {c})");
        assert!(s.abs() <= 1.0 + 1e-6 && c.abs() <= 1.0 + 1e-6, "x={x}: ({s}, {c})");
        let norm = s * s + c * c;
        assert!((norm - 1.0).abs() < 1e-5, "x={x}: norm={norm}");
        let (es, ec) = f64::from(x).sin_cos();
        assert!((f64::from(s) - es).abs() < 1e-6, "sin({x}): {s} vs {es}");
        assert!((f64::from(c) - ec).abs() < 1e-6, "cos({x}): {c} vs {ec}");
    }
    for (x, ref_s, ref_c) in [
        (1e20_f32, 0.656_576_68_f32, 0.754_259_28_f32),
        (-1e20_f32, -0.656_576_68_f32, 0.754_259_28_f32),
        (1e30_f32, -0.791_163_44_f32, -0.611_604_79_f32),
        (-1e30_f32, 0.791_163_44_f32, -0.611_604_79_f32),
        (f32::MAX, -0.521_876_52_f32, 0.853_021_04_f32),
        (f32::MIN, 0.521_876_52_f32, 0.853_021_04_f32),
        (pow2_25, -0.976_517_29_f32, -0.215_439_04_f32),
        (pow2_89, -0.535_434_68_f32, 0.844_576_64_f32),
    ] {
        let (s, c) = sin_cos(x);
        assert!((s - ref_s).abs() < 1e-5, "sin({x}): {s} vs {ref_s}");
        assert!((c - ref_c).abs() < 1e-5, "cos({x}): {c} vs {ref_c}");
    }

    let mut c = Clock::display();
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(c.frame(bad), 0.0);
    }
    assert_eq!(c.frame_count(), 0);
    assert_eq!(c.frame(100.0), 0.0);
    assert!((c.frame(110.0) - 10.0).abs() < 1e-12);
    assert_eq!(c.frame_count(), 2);
    assert!((c.time_at(f64::NAN) - 10.0).abs() < 1e-12);
    assert!((c.time_at(f64::INFINITY) - 10.0).abs() < 1e-12);
    assert!((c.frame(f64::NAN) - 10.0).abs() < 1e-12);
    assert_eq!(c.frame_count(), 2);
    c.seek(f64::NAN);
    c.seek(f64::INFINITY);
    c.seek(f64::NEG_INFINITY);
    assert!((c.now() - 10.0).abs() < 1e-12);

    // Non-finite scale or host is a no-op so time never jumps backward from 10 to 6.
    for (scale, host) in [
        (f64::NAN, 110.0),
        (f64::INFINITY, 110.0),
        (f64::NEG_INFINITY, 110.0),
        (0.5, f64::NAN),
        (0.5, f64::INFINITY),
        (0.5, f64::NEG_INFINITY),
    ] {
        c.set_scale(scale, host);
        assert_eq!(c.scale(), 1.0);
    }
    assert!((c.frame(112.0) - 12.0).abs() < 1e-12);

    c.set_scale(0.5, 112.0);
    assert_eq!(c.scale(), 0.5);
    assert!((c.frame(114.0) - 13.0).abs() < 1e-12);

    c.pause(f64::NAN);
    assert!(c.is_paused());
    assert!((c.frame(120.0) - 13.0).abs() < 1e-12);
    c.resume(f64::NAN);
    assert!(c.is_paused());
    assert!((c.frame(122.0) - 13.0).abs() < 1e-12);
    c.resume(122.0);
    assert!(!c.is_paused());
    assert!((c.frame(124.0) - 14.0).abs() < 1e-12);
    c.set_scale(f64::INFINITY, 124.0);
    assert_eq!(c.scale(), 0.5);
    c.set_scale(f64::NEG_INFINITY, 124.0);
    assert_eq!(c.scale(), 0.5);
    c.set_scale(10.0, 124.0);
    assert_eq!(c.scale(), 4.0);
    c.set_scale(0.001, 124.0);
    assert_eq!(c.scale(), 0.02);

    let mut m = ManualClock::new(60.0);
    m.seek(1.5);
    m.seek(f64::NAN);
    m.seek(f64::INFINITY);
    m.seek(f64::NEG_INFINITY);
    assert_eq!(m.now(), 1.5);
    m.set_scale(2.0);
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        m.set_scale(bad);
        assert_eq!(m.scale(), 2.0);
    }
    m.set_scale(10.0);
    assert_eq!(m.scale(), 4.0);
    m.set_scale(0.001);
    assert_eq!(m.scale(), 0.02);
    assert!((m.step() - (1.5 + 0.02 / 60.0)).abs() < 1e-12);
}
