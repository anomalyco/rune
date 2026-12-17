//! Regression tests for numerical safety, degenerate durations, wide angles, and clock hygiene.

use crate::layer::{Eps, Kind, Layer, proportional_tween};
use crate::math::sin_cos;
use crate::prelude::*;
use crate::{
    Choreography, CubicBezier, Cycle, Keyframe, LoopSpec, LoopTrack, PhaseAnimator, Prop, PropClass, REDUCED_FADE,
    StepPosition, VelocityTracker, deceleration, oklab_to_linear, project, rubber_band, rubber_band_clamp,
    rubber_band_with, srgb_encode, unpremul_oklab_lanes,
};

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

#[test]
fn delay_rebase_and_shift_ignore_non_finite_offsets() {
    const X: Prop<f32> = Prop::custom(120, PropClass::Spatial);
    let mut store = AnimationStore::new();
    let n = NodeId(10);
    store.set(n, X, 0.0);
    let id = store.animate(n, X, 100.0, Curve::linear(1.0));
    store.tick_at(0.25);
    let expected_end = store.logical_end(id).unwrap();
    let mut started = vec![id];
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -0.0, -1.0] {
        store.delay(&mut started, bad);
        assert_eq!(store.logical_end(id), Some(expected_end), "bad={bad:?}");
    }

    // Finite delay that overflows `secs * clock_scale` is rejected inside `rebase`.
    let n2 = NodeId(11);
    store.set_node_time_scale(n2, 2.0);
    store.set(n2, X, 0.0);
    let id2 = store.animate(n2, X, 100.0, Curve::linear(1.0));
    assert_eq!(store.logical_end(id2), Some(0.75));
    store.delay(&mut [id2], f64::MAX);
    assert_eq!(store.logical_end(id2), Some(0.75));

    store.tick_at(0.75);
    assert!((store.get(n, X).unwrap() - 75.0).abs() < 1e-3);
    assert_eq!(store.get(n2, X), Some(100.0));

    // Non-finite or zero `rebase` offsets preserve held state without forcing a resample.
    let mut held = AnimationStore::new();
    let hn = NodeId(12);
    held.set(hn, X, 0.0);
    let hid = held.animate(hn, X, 100.0, Curve::linear(1.0).delay(5.0));
    held.tick_at(0.25);
    assert!(held.touched().next().is_some());
    held.tick_at(0.5);
    assert_eq!(held.touched().count(), 0);
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -0.0] {
        held.rebase(hid.index_usize(), bad);
    }
    assert_eq!(held.logical_end(hid), Some(6.0));
    held.tick_at(0.75);
    assert_eq!(held.touched().count(), 0);

    let mut anim = Animated::new(0.0_f32);
    anim.animate_to(10.0, Curve::linear(1.0), 0.0);
    let before_val = anim.sample(0.25);
    let before_settle = anim.settle_time();
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        anim.shift(bad);
        assert_eq!(anim.sample(0.25), before_val, "bad={bad:?}");
        assert_eq!(anim.settle_time(), before_settle, "bad={bad:?}");
    }

    let mut track = LoopTrack::new(LoopSpec::rotation(1.0), 0.0);
    track.enabled(false, 0.0);
    let before_phase = track.phase(0.25);
    assert_eq!(before_phase, 0.25);
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        track.shift(bad);
        track.advance(bad);
        assert_eq!(track.phase(0.25), before_phase, "bad={bad:?}");
        assert!(track.active(0.05), "bad={bad:?}");
        assert!(!track.active(5.0), "bad={bad:?}");
    }
}

#[test]
fn keyframes_cap_repeats_and_stop_cubic_wrapping_on_final_pass() {
    const X: Prop<f32> = Prop::custom(121, PropClass::Spatial);
    let mut store = AnimationStore::new();
    let n = NodeId(20);
    store.set(n, X, 0.0);
    let capped = Keyframes::new()
        .linear(1.0_f32, 0.25)
        .linear(2.0, 0.25)
        .linear(3.0, 0.25)
        .repeat(u32::MAX);
    let id = store.play_keyframes(n, X, &capped).unwrap();
    // 4,096 / 3 = 1,365 full passes -> 4,095 segments * 0.25 s = 1,023.75 s.
    assert_eq!(store.logical_end(id), Some(1_023.75));

    // Tracks exceeding 4,096 frames are truncated to the absolute 4,096-segment cap.
    let mut long = Keyframes::new();
    for i in 0..4_100 {
        long = long.linear((i + 1) as f32, 0.25);
    }
    let long = long.repeat(4);
    let long_id = store.play_keyframes(NodeId(21), X, &long).unwrap();
    assert_eq!(store.logical_end(long_id), Some(1_024.0));
    assert_eq!(store.target(NodeId(21), X), Some(4_096.0));

    // Reduced-motion duration uses the same capped repeat count.
    let mut reduced = AnimationStore::new();
    reduced.set_reduced_motion(true);
    reduced.set(n, prop::OPACITY, 0.0);
    let short = Keyframes::new().linear(1.0_f32, 0.000_01).repeat(u32::MAX);
    let rid = reduced.play_keyframes(n, prop::OPACITY, &short).unwrap();
    let rend = reduced.logical_end(rid).unwrap();
    assert!((rend - f64::from(0.000_01_f32 * 4_096.0)).abs() < 1e-6, "rend={rend}");

    // Repeated cubics stay C1 across intermediate joins and finish at velocity 0 on the final pass.
    let mut cstore = AnimationStore::new();
    cstore.set(n, X, 0.0);
    let cubic = Keyframes::new()
        .cubic(10.0_f32, 0.25)
        .cubic(20.0, 0.25)
        .cubic(30.0, 0.25)
        .repeat(2);
    cstore.play_keyframes(n, X, &cubic).unwrap();
    cstore.tick_at(0.75 - 1e-4);
    let before_join = cstore.velocity(n, X).unwrap();
    cstore.tick_at(0.75 + 1e-4);
    let after_join = cstore.velocity(n, X).unwrap();
    assert!(before_join < -15.0 && after_join < -15.0, "join velocities: {before_join}, {after_join}");
    assert!((before_join - after_join).abs() < 1.0, "join discontinuity: {before_join} vs {after_join}");

    cstore.tick_at(1.5 - 1e-4);
    let near_end = cstore.velocity(n, X).unwrap();
    assert!(near_end.abs() < 0.5, "final pass should approach velocity 0, got {near_end}");
    cstore.tick_at(1.5);
    assert_eq!(cstore.get(n, X), Some(30.0));
    assert_eq!(cstore.velocity(n, X), Some(0.0));
    assert!(!cstore.is_animating(n, X));

    // A cubic track truncated at 4,096 segments ends its last scheduled segment at velocity 0.
    let mut long_cstore = AnimationStore::new();
    long_cstore.set(n, X, 0.0);
    let mut long_cubic = Keyframes::new();
    for i in 0..4_100 {
        long_cubic = long_cubic.cubic([10.0_f32, 20.0, 30.0][i % 3], 0.25);
    }
    let long_cid = long_cstore.play_keyframes(n, X, &long_cubic).unwrap();
    assert_eq!(long_cstore.logical_end(long_cid), Some(1_024.0));
    long_cstore.tick_at(1_024.0 - 1e-4);
    let trunc_near_end = long_cstore.velocity(n, X).unwrap();
    assert!(trunc_near_end.abs() < 0.5, "truncated cubic should approach velocity 0, got {trunc_near_end}");
    long_cstore.tick_at(1_024.0);
    assert_eq!(long_cstore.get(n, X), Some(10.0));
    assert_eq!(long_cstore.velocity(n, X), Some(0.0));
    assert!(!long_cstore.is_animating(n, X));
}

#[test]
fn pixel_scale_eps_snap_and_gesture_helpers_guard_non_finite_and_extremes() {
    let mut store = AnimationStore::new();
    store.set_pixel_scale(2.5);
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0, -0.0, -3.0] {
        store.set_pixel_scale(bad);
        assert_eq!(store.pixel_scale(), 2.5, "bad={bad:?}");
    }
    store.set_pixel_scale(0.5);
    assert_eq!(store.pixel_scale(), 1.0);

    assert_eq!(PropClass::Spatial.eps(f32::NAN), PropClass::Spatial.eps(1.0));
    assert_eq!(PropClass::Spatial.eps(f32::NEG_INFINITY), PropClass::Spatial.eps(1.0));
    assert_eq!(PropClass::Spatial.eps(0.0), PropClass::Spatial.eps(1.0));
    assert_eq!(PropClass::Spatial.eps(f32::INFINITY), PropClass::Spatial.eps(1e6));
    assert_eq!(PropClass::Spatial.eps(f32::MAX), PropClass::Spatial.eps(1e6));
    assert_eq!(PropClass::Spatial.eps(2.0).pos, 1.0 / 256.0);

    assert_eq!(crate::snap::grid(f32::NAN, 2.0), 0.0);
    assert_eq!(crate::snap::grid(f32::INFINITY, 2.0), 0.0);
    assert_eq!(crate::snap::grid(f32::NEG_INFINITY, 2.0), 0.0);
    for bad_scale in [0.0_f32, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX] {
        assert_eq!(crate::snap::grid(12.34, bad_scale), 12.34, "scale={bad_scale:?}");
    }
    assert_eq!(crate::snap::grid(1e38, 1.0), 1e38);
    assert_eq!(crate::snap::grid(f32::MAX, 2.3e-41), f32::MAX);
    let expected_snap = (200.3_f32 * (64.0 * 2.0)).round() / (64.0 * 2.0);
    assert_eq!(crate::snap::grid(200.3, 2.0).to_bits(), expected_snap.to_bits());

    for bad_rate in [0.0_f32, -0.5, 1.0, 1.5, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(project(10.0, 1000.0, bad_rate), 10.0, "rate={bad_rate:?}");
    }
    assert_eq!(project(10.0, f32::NAN, deceleration::NORMAL), 10.0);
    assert_eq!(project(10.0, f32::INFINITY, deceleration::NORMAL), 10.0);
    assert_eq!(project(f32::NAN, 100.0, deceleration::NORMAL), 0.0);
    assert_eq!(project(10.0, f32::MAX, 0.999_999), 10.0);
    let expected_proj = 10.0_f32 + (1000.0_f32 / 1000.0) * deceleration::NORMAL / (1.0 - deceleration::NORMAL);
    assert_eq!(project(10.0, 1000.0, deceleration::NORMAL).to_bits(), expected_proj.to_bits());

    assert_eq!(rubber_band(f32::INFINITY, 800.0), 800.0);
    assert_eq!(rubber_band(f32::NEG_INFINITY, 800.0), -800.0);
    assert_eq!(rubber_band(f32::NAN, 800.0), 0.0);
    assert_eq!(rubber_band(100.0, 0.0), 0.0);
    assert_eq!(rubber_band(100.0, -800.0), 0.0);
    assert_eq!(rubber_band(100.0, f32::NAN), 0.0);
    assert_eq!(rubber_band(f32::INFINITY, f32::INFINITY), 0.0);
    for bad_c in [0.0_f32, -0.5, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(rubber_band_with(100.0, 800.0, bad_c), 0.0, "c={bad_c:?}");
        assert_eq!(rubber_band_with(f32::INFINITY, 800.0, bad_c), 0.0, "c={bad_c:?}");
    }
    assert_eq!(rubber_band_with(100.0, 100.0, 0.55).to_bits(), 0x420d_ef7b);
    let huge = rubber_band_with(f32::MAX, f32::MAX, 10.0);
    assert!(huge.is_finite() && huge > 0.0 && huge < f32::MAX, "huge={huge}");
}

#[test]
fn choreo_and_phase_animator_sanitize_non_finite_delays_and_holds() {
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut store = AnimationStore::new();
        let a = NodeId(30);
        let mut ch = Choreography::new();
        let s1 = ch.step(Cue::at(bad).not_before(bad), |ops| {
            ops.animate(a, prop::OPACITY, 1.0, Curve::Instant);
        });
        store.set_time(0.5);
        ch.tick(&mut store);
        store.tick();
        assert_eq!(ch.start_time(s1), Some(0.5), "bad={bad:?}");
        assert!(ch.is_done(&store), "bad={bad:?}");
        assert_eq!(store.get(a, prop::OPACITY), Some(1.0));
    }

    // Negative finite cue offsets remain allowed for overlapping steps.
    let mut store = AnimationStore::new();
    let (a, b) = (NodeId(31), NodeId(32));
    store.set(a, prop::OPACITY, 0.0);
    store.set(b, prop::OPACITY, 0.0);
    let mut ch = Choreography::new();
    let s1 = ch.step(Cue::now(), |ops| {
        ops.animate(a, prop::OPACITY, 1.0, Curve::linear(0.5));
    });
    let s2 = ch.step(Cue::arrived(s1).after(-0.25), |ops| {
        ops.animate(b, prop::OPACITY, 1.0, Curve::linear(0.25));
    });
    store.set_time(0.0);
    ch.tick(&mut store);
    assert_eq!(ch.start_time(s2), Some(0.25));

    for bad_hold in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -2.0] {
        let mut rstore = AnimationStore::new();
        let n = NodeId(33);
        let mut rep = PhaseAnimator::new()
            .hold(bad_hold)
            .phase(|p| {
                p.animate(n, prop::OPACITY, 0.0, Curve::linear(0.25));
            })
            .phase(|p| {
                p.animate(n, prop::OPACITY, 1.0, Curve::linear(0.25));
            });
        rstore.set_time(0.0);
        rep.tick(&mut rstore);
        rstore.tick();
        assert_eq!(rep.current(), 1, "bad_hold={bad_hold:?}");
        rstore.set_time(0.125);
        rep.tick(&mut rstore);
        rstore.tick();
        assert_eq!(rep.current(), 1, "bad_hold={bad_hold:?}");
        rstore.set_time(0.25);
        rep.tick(&mut rstore);
        rstore.tick();
        assert_eq!(rep.current(), 0, "bad_hold={bad_hold:?}");
    }
}

#[test]
fn oklab_unpremul_and_cube_overflow_never_emit_nan() {
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(unpremul_oklab_lanes([bad, 0.0, 0.0, 1.0]), None);
        assert_eq!(unpremul_oklab_lanes([0.5, bad, 0.0, 1.0]), None);
        assert_eq!(unpremul_oklab_lanes([0.5, 0.0, bad, 1.0]), None);
        assert_eq!(Color::read_lanes(&[bad, 0.0, 0.0, 1.0]), Color::TRANSPARENT);
        let c = Color::from_oklab([bad, 0.1, -0.1], 1.0);
        assert!(c.r.is_finite() && c.g.is_finite() && c.b.is_finite() && c.a == 1.0);
        assert_eq!(Color::from_oklab([0.5, 0.0, 0.0], bad).a, 0.0);
    }
    assert_eq!(unpremul_oklab_lanes([f32::MAX, 0.0, 0.0, 1e-5]), None);
    assert_eq!(Color::read_lanes(&[f32::MAX, 0.0, 0.0, 1e-5]), Color::TRANSPARENT);

    let enc_one = srgb_encode(1.0);
    assert_eq!(Color::from_oklab([1e20, 0.1, -0.1], 1.0), Color::rgba(enc_one, enc_one, enc_one, 1.0));
    assert_eq!(Color::from_oklab([-1e20, 0.1, -0.1], 1.0), Color::BLACK);
    assert!(oklab_to_linear([f32::MAX, f32::MAX, -f32::MAX]).iter().all(|c| c.is_finite()));
    let max_color = Color::from_oklab([f32::MAX, f32::MAX, -f32::MAX], 0.5);
    assert!(max_color.r.is_finite() && max_color.g.is_finite() && max_color.b.is_finite() && max_color.a == 0.5);
}

#[test]
fn velocity_tracker_and_rubber_band_clamp_guard_non_finite_and_order() {
    let d = 800.0_f32;
    assert_eq!(rubber_band_clamp(50.0, 100.0, 0.0, d), 50.0);
    assert_eq!(rubber_band_clamp(-20.0, 100.0, 0.0, d), rubber_band(-20.0, d));
    assert_eq!(rubber_band_clamp(120.0, 100.0, 0.0, d), 100.0 + rubber_band(20.0, d));
    assert_eq!(rubber_band_clamp(f32::NAN, 10.0, 20.0, d), 10.0);
    assert_eq!(rubber_band_clamp(f32::NAN, 20.0, 10.0, d), 10.0);
    assert_eq!(rubber_band_clamp(f32::NAN, f32::NAN, f32::NAN, d), 0.0);
    assert_eq!(rubber_band_clamp(50.0, f32::NAN, 100.0, d), 50.0);
    assert_eq!(rubber_band_clamp(50.0, 0.0, f32::NAN, d), 50.0);
    assert_eq!(rubber_band_clamp(50.0, f32::INFINITY, f32::INFINITY, d), 50.0);
    assert_eq!(rubber_band_clamp(50.0, f32::NEG_INFINITY, f32::NEG_INFINITY, d), 50.0);
    assert_eq!(rubber_band_clamp(f32::INFINITY, 0.0, f32::INFINITY, d), 0.0);
    assert_eq!(rubber_band_clamp(f32::NEG_INFINITY, f32::NEG_INFINITY, 100.0, d), 100.0);
    assert_eq!(rubber_band_clamp(f32::NAN, f32::NAN, 100.0, d), 100.0);
    assert_eq!(rubber_band_clamp(f32::INFINITY, 0.0, 100.0, d), 100.0);
    assert_eq!(rubber_band_clamp(f32::NEG_INFINITY, 0.0, 100.0, d), 0.0);

    let mut tr = VelocityTracker::<f32>::new();
    tr.add(0.0, 0.0);
    tr.add(0.01, 10.0);
    tr.add(0.02, 20.0);
    assert!((tr.velocity() - 1000.0).abs() < 1e-2);
    for (t, x) in [
        (f64::NAN, 99.0),
        (f64::INFINITY, 99.0),
        (f64::NEG_INFINITY, 99.0),
        (0.03, f32::NAN),
        (0.03, f32::INFINITY),
        (0.03, f32::NEG_INFINITY),
    ] {
        tr.add(t, x);
    }
    assert!((tr.velocity() - 1000.0).abs() < 1e-2);
    // Backward timestamp breaks the regression window instead of mixing old samples.
    tr.add(0.005, 5.0);
    assert_eq!(tr.velocity(), 0.0);
    tr.add(0.015, 25.0);
    assert!((tr.velocity() - 2000.0).abs() < 1e-2);

    let mut v2 = VelocityTracker::<Vec2>::new();
    v2.add(0.0, Vec2::ZERO);
    v2.add(0.01, Vec2::new(1.0, 2.0));
    v2.add(0.02, Vec2::new(5.0, f32::NAN));
    let vel = v2.velocity();
    assert!((vel.x - 100.0).abs() < 1e-2 && (vel.y - 200.0).abs() < 1e-2);
}

#[test]
fn loop_track_sanitizes_non_finite_now_and_large_cycle_ratios() {
    let track = LoopTrack::new(LoopSpec::rotation(1.0), 0.0);
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let phase = track.phase(bad);
        assert!(phase.is_finite() && (0.0..=1.0).contains(&phase), "bad={bad:?}");
        assert!(track.sample(bad, false).is_finite());
        assert!(!track.active(bad));
        assert_eq!(track.pending_start(bad), None);
    }
    let mut rt = track;
    rt.retime(LoopSpec::rotation(2.0), f64::INFINITY);
    let after_rt = rt.phase(1.0);
    assert!(after_rt.is_finite() && (0.0..1.0).contains(&after_rt));
    let mut en = track;
    en.enabled(false, f64::NAN);
    assert!(!en.is_enabled());

    assert_eq!(LoopTrack::new(LoopSpec::rotation(1.0), f64::NAN).phase(0.25), 0.25);
    assert_eq!(
        LoopTrack::with_times(LoopSpec::slide(1.0, [0.0, 0.0], [1.0, 0.0]), 2, f64::INFINITY).phase(0.25),
        0.25
    );
    assert!(LoopTrack::new(LoopSpec::rotation(f64::MIN_POSITIVE), 0.0).phase(f64::MAX).is_finite());
    assert!(LoopTrack::new(LoopSpec::rotation(1.0), -f64::MAX).phase(f64::MAX).is_finite());
    assert_eq!(LoopTrack::new(LoopSpec::opacity(1.0, f64::MAX, 0.0, 1.0), f64::MAX).phase(f64::MAX), 0.0);

    let fin = LoopTrack::with_times(LoopSpec::slide(1.0, [0.0, 0.0], [1.0, 0.0]), 2, 0.0);
    assert_eq!(fin.phase(f64::NAN), 0.0);
    assert_eq!(fin.phase(f64::NEG_INFINITY), 0.0);
    assert_eq!(fin.phase(f64::INFINITY), 1.0);
}

#[test]
fn scene_unmount_preserves_post_order_and_handles_deep_active_chains() {
    let mut scene = Scene::new();
    let box_rect = Rect::new(0.0, 0.0, 10.0, 10.0);
    scene.insert(NodeId(1), NodeSpec::new(box_rect), Mount::Initial);
    scene.insert(NodeId(2), NodeSpec::new(box_rect).parent(NodeId(1)), Mount::Initial);
    scene.insert(NodeId(3), NodeSpec::new(box_rect).parent(NodeId(1)), Mount::Initial);
    scene.insert(NodeId(4), NodeSpec::new(box_rect).parent(NodeId(2)), Mount::Initial);
    scene.insert(NodeId(5), NodeSpec::new(box_rect).parent(NodeId(2)), Mount::Initial);
    scene.insert(NodeId(6), NodeSpec::new(box_rect).parent(NodeId(3)), Mount::Initial);
    let gen_before = scene.mutation_gen();
    scene.unmount(NodeId(1));
    assert_eq!(scene.mutation_gen(), gen_before + 6);
    assert!(scene.is_empty());
    let out = scene.frame_at(0.0);
    assert_eq!(out.exited, &[NodeId(4), NodeId(5), NodeId(2), NodeId(6), NodeId(3), NodeId(1)]);

    const DEPTH: usize = 20_000;
    let mut deep = Scene::new();
    let mut parent = None;
    let mut parent_slot = None;
    for i in 1..=DEPTH as u64 {
        let id = NodeId(i);
        let slot = deep.insert_resting_child(
            id,
            parent,
            parent_slot,
            Rect::ZERO,
            1.0,
            Corners::ZERO,
            Color::TRANSPARENT,
            None,
            false,
            0.0,
        );
        parent = Some(id);
        parent_slot = Some(slot);
    }
    deep.unmount(NodeId(1));
    assert!(deep.is_empty());
    let deep_out = deep.frame_at(0.0);
    assert_eq!(deep_out.exited.len(), DEPTH);
    assert_eq!(deep_out.exited[0], NodeId(DEPTH as u64));
    assert_eq!(deep_out.exited[DEPTH - 1], NodeId(1));
    assert!(deep_out.exited.windows(2).all(|w| w[0].0 == w[1].0 + 1));
}
