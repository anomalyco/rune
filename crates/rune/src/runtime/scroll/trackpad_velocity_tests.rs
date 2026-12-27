use super::*;
use crate::{El, Tx};

fn assert_copy<T: Copy>() {}

fn assert_near(actual: f32, expected: f32, tol: f32, label: &str) {
    assert!(
        actual.is_finite() && (actual - expected).abs() <= tol,
        "{label}: expected {expected} (±{tol}), got {actual}",
    );
}

#[test]
fn touch_fling_velocity_matches_uikit_weights_and_guards_pullback() {
    // Short final step before lift: 0.60 * v[-3] + 0.35 * v[-2] + 0.05 * v[-1] ≈ 3038 pt/s
    // (UIScrollView reference: 3044 pt/s), whereas OLS under-reports it (~2255 pt/s).
    let pts = [(0.0833, 370.0_f32), (0.1000, 312.7), (0.1167, 267.0), (0.1333, 260.0)];
    let mut vt = VelocityTrack::new(pts[0].0, 0.0);
    let mut prev_y = pts[0].1;
    let mut pos = 0.0_f32;
    for &(t, y) in &pts[1..] {
        let d = prev_y - y;
        pos += d;
        vt.record(t, d, pos);
        prev_y = y;
    }
    assert_near(vt.touch_fling_velocity(0.1333), 3038.0, 15.0, "short last step");
    assert!(vt.release_velocity(0.1333) < 2500.0, "OLS stays unchanged for trackpads/drags");

    // Brief finger-lift shake-back must fall back to OLS instead of reversing direction.
    let shake = [
        (0.000, 700.0_f32), (0.010, 680.0), (0.020, 660.0), (0.030, 640.0),
        (0.040, 620.0), (0.050, 600.0), (0.058, 605.0), (0.066, 604.0), (0.074, 603.0),
    ];
    let mut sv = VelocityTrack::new(shake[0].0, 0.0);
    let mut py = shake[0].1;
    let mut sp = 0.0_f32;
    for &(t, y) in &shake[1..] {
        let d = py - y;
        sp += d;
        sv.record(t, d, sp);
        py = y;
    }
    let ols = sv.release_velocity(0.074);
    assert!(ols > 500.0, "expected forward OLS velocity, got {ols}");
    assert_eq!(sv.touch_fling_velocity(0.074), ols);
}

#[test]
fn velocity_track_is_compact_copy_and_preserves_el_tx_sizes() {
    assert_copy::<VelocityTrack>();
    assert_copy::<State>();
    assert_eq!(std::mem::size_of::<VelocityTrack>(), 200);
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
}

#[test]
fn constant_velocity_and_ring_wrap_around() {
    // 60 Hz negative swipe.
    let mut v60 = VelocityTrack::new(0.0, 0.0);
    for i in 1..=4 {
        v60.record(i as f64 * 0.016, -40.0, -40.0 * i as f32);
    }
    assert_near(v60.release_velocity(0.064), -2500.0, 0.5, "60 Hz -2500");

    // 240 Hz positive swipe wrapping the 16-slot ring buffer 4 full times.
    let mut v240 = VelocityTrack::new(0.0, 0.0);
    let mut pos = 0.0_f32;
    for i in 1..=(SAMPLES * 4) {
        let t = i as f64 / 240.0;
        let next = (1200.0 * t) as f32;
        v240.record(t, next - pos, next);
        pos = next;
    }
    assert_near(
        v240.release_velocity((SAMPLES * 4) as f64 / 240.0),
        1200.0,
        1.0,
        "240 Hz wrap +1200",
    );

    // 240 Hz negative swipe wrapping the ring buffer.
    let mut vneg = VelocityTrack::new(0.0, 0.0);
    let mut pos_neg = 0.0_f32;
    for i in 1..=50 {
        let t = i as f64 / 240.0;
        let next = (-1500.0 * t) as f32;
        vneg.record(t, next - pos_neg, next);
        pos_neg = next;
    }
    assert_near(vneg.release_velocity(50.0 / 240.0), -1500.0, 1.0, "240 Hz wrap -1500");

    // Single slow interval in (VELOCITY_WINDOW, FLING_HOLD) still resolves cleanly.
    let mut slow_interval = VelocityTrack::new(0.0, 0.0);
    slow_interval.record(0.080, 80.0, 80.0);
    assert_near(slow_interval.release_velocity(0.090), 1000.0, 0.5, "single slow interval");

    // Deadzone below MIN_COAST_VELOCITY returns +0.0.
    let mut dead = VelocityTrack::new(0.0, 0.0);
    dead.record(0.020, -0.5, -0.5); // -25 pt/s
    let dead_v = dead.release_velocity(0.020);
    assert_eq!(dead_v, 0.0);
    assert!(!dead_v.is_sign_negative());

    // Speed clamping at ±MAX_COAST_VELOCITY.
    let mut fast_pos = VelocityTrack::new(0.0, 0.0);
    fast_pos.record(0.008, 400.0, 400.0); // +50000 pt/s
    assert_eq!(fast_pos.release_velocity(0.008), MAX_COAST_VELOCITY);

    let mut fast_neg = VelocityTrack::new(0.0, 0.0);
    fast_neg.record(0.008, -400.0, -400.0); // -50000 pt/s
    assert_eq!(fast_neg.release_velocity(0.008), -MAX_COAST_VELOCITY);
}

#[test]
fn ols_reduces_endpoint_jitter_compared_to_secant() {
    // True constant velocity is 1000 pt/s (+8 pt per 8 ms), corrupted with opposing ±4 pt spikes
    // at the first and last samples of the window.
    let mut vt = VelocityTrack::new(0.0, 4.0);
    let mut prev = 4.0_f32;
    for i in 1..=6 {
        let next = 8.0 * i as f32;
        vt.record(i as f64 * 0.008, next - prev, next);
        prev = next;
    }
    let last = 56.0 - 4.0;
    vt.record(0.056, last - prev, last);

    let ols = vt.release_velocity(0.056);
    let secant = (last - 4.0) / 0.056_f32;
    assert!(
        (ols - 1000.0).abs() < (secant - 1000.0).abs(),
        "OLS ({ols}) should be closer to 1000 than 2-point secant ({secant})",
    );
    assert_near(ols, 916.67, 1.0, "OLS with opposing endpoint spikes");
}

#[test]
fn micro_jitter_does_not_wipe_momentum() {
    // Positive 1000 pt/s swipe + 1 px opposite-sign jitter right before lift.
    let mut pos = VelocityTrack::new(0.0, 0.0);
    for i in 1..=6 {
        pos.record(i as f64 * 0.008, 8.0, 8.0 * i as f32);
    }
    pos.record(0.052, -1.0, 47.0);
    let v_pos = pos.release_velocity(0.054);
    assert!(v_pos > 850.0 && v_pos < 1050.0, "1 px lift jitter wiped +fling: {v_pos}");

    // Negative -1000 pt/s swipe + 1 px opposite-sign jitter right before lift.
    let mut neg = VelocityTrack::new(0.0, 0.0);
    for i in 1..=6 {
        neg.record(i as f64 * 0.008, -8.0, -8.0 * i as f32);
    }
    neg.record(0.052, 1.0, -47.0);
    let v_neg = neg.release_velocity(0.054);
    assert!(v_neg < -850.0 && v_neg > -1050.0, "1 px lift jitter wiped -fling: {v_neg}");

    // Sub-threshold 5 pt rollback (< REVERSAL_HYSTERESIS = 6 pt) still keeps forward fling.
    let mut sub = VelocityTrack::new(0.0, 0.0);
    for i in 1..=4 {
        sub.record(i as f64 * 0.012, 18.0, 18.0 * i as f32);
    }
    let rollback = REVERSAL_HYSTERESIS - 1.0;
    sub.record(0.054, -rollback, 72.0 - rollback);
    assert!(sub.release_velocity(0.056) > 800.0, "sub-threshold rollback should keep fling");

    // 1 px mid-swipe jitter followed by resumed travel stays close to true speed.
    let mut mid = VelocityTrack::new(0.0, 0.0);
    mid.record(0.016, 16.0, 16.0);
    mid.record(0.032, 16.0, 32.0);
    mid.record(0.040, -1.0, 31.0);
    mid.record(0.048, 17.0, 48.0);
    let v_mid = mid.release_velocity(0.050);
    assert!(v_mid > 850.0 && v_mid < 1050.0, "mid-swipe jitter corrupted velocity: {v_mid}");

    // End-to-end trackpad state machine preserves momentum across 1 px finger-lift reversal.
    let id = NodeId(42);
    let mut state = State::Idle;
    assert_eq!(step(&mut state, Event::Began { now: 0.0 }).into_iter().collect::<Vec<_>>(), vec![Effect::Catch]);
    for i in 0..4 {
        let effects = step(
            &mut state,
            Event::Delta { id, horizontal: false, delta: -40.0, now: i as f64 * 0.016 },
        );
        assert!(effects.into_iter().next().is_some());
    }
    let jitter_effects = step(&mut state, Event::Delta { id, horizontal: false, delta: 1.0, now: 0.052 });
    assert_eq!(
        jitter_effects.into_iter().collect::<Vec<_>>(),
        vec![Effect::Pan { id, horizontal: false, travel: -159.0 }],
    );
    let ended: Vec<_> = step(&mut state, Event::Ended { now: 0.056 }).into_iter().collect();
    match ended.as_slice() {
        [Effect::End { velocity, .. }] => {
            assert!(*velocity < -1800.0, "expected strong negative coast after 1 px jitter, got {velocity}");
        }
        other => panic!("unexpected end effects: {other:?}"),
    }
}

#[test]
fn genuine_reversal_trims_to_turning_point() {
    // Abrupt single-step reversal (>= REVERSAL_HYSTERESIS).
    let mut abrupt = VelocityTrack::new(0.0, 0.0);
    for i in 1..=3 {
        abrupt.record(i as f64 * 0.008, 12.0, 12.0 * i as f32);
    }
    abrupt.record(0.032, -12.0, 24.0);
    abrupt.record(0.040, -12.0, 12.0);
    assert_near(abrupt.release_velocity(0.040), -1500.0, 0.5, "abrupt reversal");

    // Multi-step gradual reversal: -3 pt (< 6 pt) keeps prior history; second -3 pt (= 6 pt)
    // trims O(1) to the turning point so both reversed intervals contribute exact -375 pt/s.
    let mut gradual = VelocityTrack::new(0.0, 0.0);
    gradual.record(0.008, 12.0, 12.0);
    gradual.record(0.016, 12.0, 24.0);
    gradual.record(0.024, 12.0, 36.0);
    gradual.record(0.032, -3.0, 33.0);
    assert!(gradual.release_velocity(0.032) > 500.0, "before crossing hysteresis, keep forward sign");
    gradual.record(0.040, -3.0, 30.0);
    assert_near(gradual.release_velocity(0.040), -375.0, 0.5, "at hysteresis crossing");
    gradual.record(0.048, -3.0, 27.0);
    assert_near(gradual.release_velocity(0.048), -375.0, 0.5, "after hysteresis crossing");

    // Double reversal (+ -> - -> +) recovers final positive speed.
    gradual.record(0.056, 8.0, 35.0);
    gradual.record(0.064, 8.0, 43.0);
    assert_near(gradual.release_velocity(0.064), 1000.0, 0.5, "double reversal");

    // Same-timestamp reversal coalesces cleanly at the turning point.
    let mut same_ts = VelocityTrack::new(0.0, 0.0);
    same_ts.record(0.016, 16.0, 16.0);
    same_ts.record(0.032, 16.0, 32.0);
    same_ts.record(0.032, -12.0, 20.0);
    same_ts.record(0.048, -12.0, 8.0);
    assert_near(same_ts.release_velocity(0.048), -750.0, 0.5, "same-timestamp reversal");

    // Gradual reversal after ring-buffer wrap-around.
    let mut wrapped = VelocityTrack::new(0.0, 0.0);
    for i in 1..=20 {
        wrapped.record(i as f64 * 0.008, 10.0, 10.0 * i as f32);
    }
    let peak_t = 20.0 * 0.008;
    let peak_x = 200.0_f32;
    wrapped.record(peak_t + 0.008, -3.0, peak_x - 3.0);
    wrapped.record(peak_t + 0.016, -3.0, peak_x - 6.0);
    wrapped.record(peak_t + 0.024, -3.0, peak_x - 9.0);
    assert_near(wrapped.release_velocity(peak_t + 0.024), -375.0, 0.5, "wrapped gradual reversal");
}

#[test]
fn stationary_pause_decays_to_zero_and_resets_stale_direction() {
    // Silence up to FLING_HOLD retains release velocity; >= FLING_HOLD drops to +0.0.
    let mut vt = VelocityTrack::new(0.0, 0.0);
    vt.record(0.016, 16.0, 16.0);
    vt.record(0.032, 16.0, 32.0);
    assert_near(vt.release_velocity(0.032 + 0.099), 1000.0, 0.5, "just before FLING_HOLD");
    assert_eq!(vt.release_velocity(0.032 + FLING_HOLD + 1e-6), 0.0);

    // Exact binary-fraction boundary: t_last = 0.0, now = FLING_HOLD.
    let mut exact = VelocityTrack::new(-0.016, -16.0);
    exact.record(0.0, 16.0, 0.0);
    let stopped = exact.release_velocity(FLING_HOLD);
    assert_eq!(stopped, 0.0);
    assert!(!stopped.is_sign_negative());

    // Repeated zero-delta samples decay smoothly to 0 once prior motion leaves VELOCITY_WINDOW.
    let mut hold_samples = VelocityTrack::new(0.0, 0.0);
    hold_samples.record(0.016, 16.0, 16.0);
    hold_samples.record(0.032, 16.0, 32.0);
    hold_samples.record(0.048, 0.0, 32.0);
    let decayed = hold_samples.release_velocity(0.048);
    assert!(decayed > 0.0 && decayed < 1000.0, "expected partial decay, got {decayed}");
    hold_samples.record(0.064, 0.0, 32.0);
    hold_samples.record(0.080, 0.0, 32.0);
    hold_samples.record(0.096, 0.0, 32.0);
    assert_eq!(hold_samples.release_velocity(0.096), 0.0);

    // Moving in the opposite direction after a >= FLING_HOLD pause starts fresh without being
    // blocked by the stale pre-pause peak or direction.
    let mut resumed = VelocityTrack::new(0.0, 0.0);
    resumed.record(0.016, 50.0, 50.0);
    resumed.record(0.032, 50.0, 100.0);
    resumed.record(0.300, -2.5, 97.5);
    assert_eq!(resumed.release_velocity(0.300), 0.0, "single post-pause sample has no span");
    resumed.record(0.316, -2.5, 95.0);
    assert_near(resumed.release_velocity(0.316), -156.25, 0.5, "small post-pause opposite move");
}

#[test]
fn large_clock_timestamps_and_positions_stay_accurate() {
    for &(epoch, tol, label) in &[
        (1e6_f64, 0.25_f32, "epoch 1e6 s"),
        (1e9_f64, 0.5_f32, "epoch 1e9 s"),
    ] {
        let mut pos = VelocityTrack::new(epoch, 0.0);
        for i in 1..=6 {
            pos.record(epoch + i as f64 * 0.008, 12.0, 12.0 * i as f32);
        }
        assert_near(pos.release_velocity(epoch + 0.056), 1500.0, tol, label);

        let mut neg = VelocityTrack::new(epoch, 0.0);
        for i in 1..=5 {
            neg.record(epoch + i as f64 * 0.012, -15.0, -15.0 * i as f32);
        }
        assert_near(neg.release_velocity(epoch + 0.068), -1250.0, tol, label);
    }

    // Large cumulative positions (exact integers in f32 mantissa) retain full precision.
    let base_x = 1_000_000.0_f32;
    let mut big_x = VelocityTrack::new(1e6, base_x);
    for i in 1..=6 {
        big_x.record(1e6 + i as f64 * 0.008, 12.0, base_x + 12.0 * i as f32);
    }
    assert_near(big_x.release_velocity(1e6 + 0.048), 1500.0, 0.25, "large epoch + large position");
}

#[test]
fn non_finite_duplicate_and_out_of_order_inputs_never_divide_by_zero() {
    // Non-finite anchors stay empty and recover cleanly on valid samples.
    for (at, pos) in [
        (f64::NAN, 0.0),
        (f64::INFINITY, 0.0),
        (f64::NEG_INFINITY, 0.0),
        (0.0, f32::NAN),
        (0.0, f32::INFINITY),
        (0.0, f32::NEG_INFINITY),
    ] {
        let mut vt = VelocityTrack::new(at, pos);
        assert_eq!(vt.release_velocity(1.0), 0.0);
        vt.record(1.0, 0.0, 0.0);
        vt.record(1.016, 16.0, 16.0);
        assert_near(vt.release_velocity(1.016), 1000.0, 0.5, "recovery after non-finite new");
    }

    // Single sample never divides by zero.
    let single = VelocityTrack::new(5.0, 10.0);
    assert_eq!(single.release_velocity(5.0), 0.0);

    // Non-finite record fields, backward timestamps, and duplicate timestamps are safe.
    let mut vt = VelocityTrack::new(10.0, 0.0);
    vt.record(f64::NAN, 10.0, 10.0);
    vt.record(f64::INFINITY, 10.0, 10.0);
    vt.record(f64::NEG_INFINITY, 10.0, 10.0);
    vt.record(10.016, f32::NAN, 16.0);
    vt.record(10.016, f32::INFINITY, 16.0);
    vt.record(10.016, 16.0, f32::NAN);
    vt.record(10.016, 16.0, f32::NEG_INFINITY);
    assert_eq!(vt.release_velocity(10.016), 0.0);

    // Duplicate & sub-nanosecond timestamps coalesce without dividing by zero.
    vt.record(10.0, 5.0, 5.0);
    vt.record(10.0 + 0.5e-9, 5.0, 10.0);
    assert_eq!(vt.release_velocity(10.0), 0.0);

    // Sub-microsecond span is rejected safely.
    let mut tiny = VelocityTrack::new(10.0, 0.0);
    tiny.record(10.0 + 0.5e-6, 10.0, 10.0);
    assert_eq!(tiny.release_velocity(10.0 + 0.5e-6), 0.0);

    // Out-of-order (backward) timestamp does not corrupt prior samples.
    vt.record(9.5, 500.0, 500.0);
    vt.record(10.016, 16.0, 26.0); // (26 - 10) / 0.016 = 1000 pt/s
    vt.record(10.008, -999.0, -999.0);
    vt.record(10.020, f32::NAN, f32::NAN);
    assert_near(vt.release_velocity(10.020), 1000.0, 0.5, "immune to bad/backward samples");

    // Non-finite query times yield 0.0.
    assert_eq!(vt.release_velocity(f64::NAN), 0.0);
    assert_eq!(vt.release_velocity(f64::INFINITY), 0.0);
    assert_eq!(vt.release_velocity(f64::NEG_INFINITY), 0.0);

    // Extreme finite f32 travel clamps in f64 instead of overflowing f32 to infinity.
    let mut huge_x = VelocityTrack::new(0.0, 0.0);
    huge_x.record(0.016, 1e38_f32, 1e38_f32);
    assert_eq!(huge_x.release_velocity(0.016), MAX_COAST_VELOCITY);

    // Extreme finite opposite-sign f64 timestamps never panic or produce NaN.
    let mut huge_t = VelocityTrack::new(-1e308, 0.0);
    huge_t.record(1e308, 10.0, 10.0);
    assert_eq!(huge_t.release_velocity(1e308), 0.0);
    assert!(huge_t.release_velocity(-1e308).is_finite());
}

#[test]
fn brief_pullback_above_distance_hysteresis_waits_for_reversal_span() {
    let base_swipe = || {
        let mut vt = VelocityTrack::new(0.0, 0.0);
        vt.record(0.020, 30.0, 30.0);
        vt.record(0.040, 30.0, 60.0);
        vt.record(0.060, 30.0, 90.0);
        vt
    };

    // Single 8 pt pullback in 4 ms (< REVERSAL_MIN_SPAN) stays forward and unamplified.
    let mut brief_4ms = base_swipe();
    brief_4ms.record(0.064, -8.0, 82.0);
    let v_4ms = brief_4ms.release_velocity(0.068);
    assert!(v_4ms > 1000.0 && v_4ms < 1500.0, "expected smoothed forward velocity, got {v_4ms}");

    // Two sub-frame pullback samples totaling 8 pt in 4 ms (e.g. 240–500 Hz) also stay forward.
    let mut split_4ms = base_swipe();
    split_4ms.record(0.062, -4.0, 86.0);
    split_4ms.record(0.064, -4.0, 82.0);
    let v_split = split_4ms.release_velocity(0.068);
    assert!(v_split > 1000.0 && v_split < 1500.0, "split 4 ms pullback flipped: {v_split}");

    // Single 120 Hz-class 8 pt pullback in 8 ms (< REVERSAL_MIN_SPAN = 12 ms) stays forward.
    let mut brief_8ms = base_swipe();
    brief_8ms.record(0.068, -8.0, 82.0);
    let v_8ms = brief_8ms.release_velocity(0.072);
    assert!(v_8ms > 1000.0 && v_8ms < 1500.0, "8 ms pullback flipped: {v_8ms}");

    // Same-timestamp 8 pt pullback coalesces without trimming history to a single sample.
    let mut same_ts = base_swipe();
    same_ts.record(0.060, -8.0, 82.0);
    let v_same = same_ts.release_velocity(0.064);
    assert!(v_same > 1000.0 && v_same < 1500.0, "same-ts pullback dropped momentum: {v_same}");

    // A stationary (delta == 0) or forward-rebound sample past REVERSAL_MIN_SPAN must not commit
    // a spurious reversal trim (e.g. when only the orthogonal axis moves in 2D DragVelocity).
    let mut hold_after = brief_4ms;
    hold_after.record(0.076, 0.0, 82.0);
    let v_hold = hold_after.release_velocity(0.080);
    assert!(v_hold > 800.0, "stationary sample after brief pullback flipped velocity: {v_hold}");

    let mut rebound = brief_4ms;
    rebound.record(0.076, 2.0, 84.0);
    let v_rebound = rebound.release_velocity(0.080);
    assert!(v_rebound > 800.0, "forward rebound after brief pullback flipped velocity: {v_rebound}");

    // A continuing opposite-direction sample once elapsed time reaches REVERSAL_MIN_SPAN trims to
    // the turning point and flips cleanly negative.
    assert!(0.076 - 0.060 >= REVERSAL_MIN_SPAN);
    let mut continued = brief_4ms;
    continued.record(0.076, -2.0, 80.0);
    let v_cont = continued.release_velocity(0.080);
    assert!(v_cont < -300.0 && v_cont > -700.0, "sustained pullback should reverse cleanly: {v_cont}");

    // Exact 12 ms reversals must trim consistently across timestamp origins whose f64 difference
    // rounds slightly below REVERSAL_MIN_SPAN (e.g. 0.072 - 0.060, 1e6 + 0.072 - (1e6 + 0.060))
    // as well as above (0.064 - 0.052), while 11 ms stays unconfirmed.
    assert!(0.072_f64 - 0.060_f64 < REVERSAL_MIN_SPAN);
    assert!(0.064_f64 - 0.052_f64 >= REVERSAL_MIN_SPAN);
    for (label, epoch, t_peak) in [
        ("52->64 ms", 0.0_f64, 0.052_f64),
        ("60->72 ms", 0.0_f64, 0.060_f64),
        ("epoch 1e6 52->64 ms", 1e6_f64, 0.052_f64),
        ("epoch 1e6 60->72 ms", 1e6_f64, 0.060_f64),
    ] {
        let mut vt = VelocityTrack::new(epoch + (t_peak - 0.040), 30.0);
        vt.record(epoch + (t_peak - 0.020), 30.0, 60.0);
        vt.record(epoch + t_peak, 30.0, 90.0);
        vt.record(epoch + (t_peak + 0.004), -6.0, 84.0);
        vt.record(epoch + (t_peak + 0.008), -6.0, 78.0);
        let mut at_11ms = vt;
        at_11ms.record(epoch + (t_peak + 0.011), -6.0, 72.0);
        let v_11 = at_11ms.release_velocity(epoch + (t_peak + 0.011));
        assert!(v_11 > 0.0, "{label}: 11 ms reversal should remain unconfirmed, got {v_11}");

        vt.record(epoch + (t_peak + 0.012), -6.0, 72.0);
        assert_near(vt.release_velocity(epoch + (t_peak + 0.012)), -1500.0, 1.0, label);
    }

    // Explicit decimal-literal 60 -> 72 ms and 60 -> 71 ms after the +90 pt swipe.
    let mut lit_12 = base_swipe();
    lit_12.record(0.064, -6.0, 84.0);
    lit_12.record(0.068, -6.0, 78.0);
    let mut lit_11 = lit_12;
    lit_11.record(0.071, -6.0, 72.0);
    assert!(lit_11.release_velocity(0.071) > 0.0, "60->71 ms must stay unconfirmed");
    lit_12.record(0.072, -6.0, 72.0);
    assert_near(lit_12.release_velocity(0.072), -1500.0, 1.0, "literal 60->72 ms");
}
