use rune_motion::prelude::*;
use rune_motion::{MotionEvent, Prop, PropClass};

const N: NodeId = NodeId(42);
const X: Prop<f32> = Prop::custom(64, PropClass::Spatial);

fn assert_close(got: f32, want: f32, tol: f32, msg: &str) {
    assert!((got - want).abs() <= tol, "{msg}: got {got}, want {want} (tol {tol})");
}

#[test]
fn start_from_rest_runs_full_duration() {
    let mut store = AnimationStore::new();
    store.set(N, prop::SCALE, 1.0);
    let anim = Curve::tween_proportional(0.1, Easing::LINEAR);
    let id = store.animate(N, prop::SCALE, 0.96, anim);
    assert!((store.logical_end(id).unwrap() - 0.1).abs() < 1e-6);

    store.tick_at(0.05);
    assert!(store.is_animating(N, prop::SCALE));
    assert_close(store.get(N, prop::SCALE).unwrap(), 0.98, 1e-5, "halfway linear");

    store.tick_at(0.099);
    assert!(store.is_animating(N, prop::SCALE), "still running before full duration");

    store.tick_at(0.100_1);
    assert!(!store.is_animating(N, prop::SCALE), "settled at full duration");
    assert_eq!(store.get(N, prop::SCALE), Some(0.96));
}

#[test]
fn linear_mid_flight_reversal_scales_duration_proportionally() {
    let mut store = AnimationStore::new();
    let anim = Curve::tween_proportional(0.1, Easing::LINEAR);
    store.set(N, prop::SCALE, 1.0);
    store.animate(N, prop::SCALE, 0.96, anim);

    // 30 ms into a 100 ms linear tween -> 30% traveled (0.988).
    store.tick_at(0.03);
    assert_close(store.get(N, prop::SCALE).unwrap(), 0.988, 1e-5, "30% into press");

    // Reverse back to 1.0: return duration should be 30 ms (ends at t = 0.06).
    let id = store.animate(N, prop::SCALE, 1.0, anim);
    assert!(
        (store.logical_end(id).unwrap() - 0.06).abs() < 1e-5,
        "logical_end should reflect shortened 30 ms duration: {:?}",
        store.logical_end(id)
    );

    // Position continuous at reversal instant, no velocity dip.
    assert_close(store.sample(N, prop::SCALE).unwrap(), 0.988, 1e-5, "continuous at reversal");

    // Halfway back (t = 0.045 = 0.03 + 0.015): exact midpoint 0.994.
    store.tick_at(0.045);
    assert!(store.is_animating(N, prop::SCALE));
    assert_close(store.get(N, prop::SCALE).unwrap(), 0.994, 1e-5, "halfway back");

    // Still moving just before 60 ms, settled right after 60 ms (far earlier than 130 ms).
    store.tick_at(0.059);
    assert!(store.is_animating(N, prop::SCALE));
    store.tick_at(0.060_1);
    assert!(!store.is_animating(N, prop::SCALE), "settled after proportional 30 ms return");
    assert_eq!(store.get(N, prop::SCALE), Some(1.0));
}

#[test]
fn ease_out_mid_flight_reversal_matches_css_reversing_factor_and_is_monotonic() {
    let mut store = AnimationStore::new();
    let anim = Curve::tween_proportional(0.1, Easing::EASE_OUT);
    store.set(N, prop::SCALE, 1.0);
    store.animate(N, prop::SCALE, 0.96, anim);

    store.tick_at(0.03);
    let p = Easing::EASE_OUT.eval(0.3);
    let x_rev = 1.0 - 0.04 * p;
    assert_close(store.get(N, prop::SCALE).unwrap(), x_rev, 1e-5, "eased sample at 30 ms");

    let expected_return_dur = 0.1 * p as f64;
    let id = store.animate(N, prop::SCALE, 1.0, anim);
    assert!(
        (store.logical_end(id).unwrap() - (0.03 + expected_return_dur)).abs() < 1e-5,
        "expected return end {}, got {:?}",
        0.03 + expected_return_dur,
        store.logical_end(id)
    );
    assert!(expected_return_dur < 0.05, "return duration shortened below half: {expected_return_dur}");

    // Return is strictly non-decreasing back to 1.0 with zero dip below x_rev or overshoot above 1.0.
    let mut prev = x_rev;
    for k in 1..=20 {
        let t = 0.03 + expected_return_dur * (k as f64 / 20.0);
        store.tick_at(t);
        let cur = store.get(N, prop::SCALE).unwrap();
        assert!(cur >= prev - 1e-6, "step {k}: regressed {prev} -> {cur}");
        assert!(cur <= 1.0 + 1e-6, "step {k}: overshot 1.0 ({cur})");
        prev = cur;
    }
    store.tick_at(0.03 + expected_return_dur + 1e-4);
    assert!(!store.is_animating(N, prop::SCALE));
    assert_eq!(store.get(N, prop::SCALE), Some(1.0));
}

#[test]
fn ease_in_late_reversal_never_overshoots_and_ext_preserves_velocity_policy() {
    // Curve::tween_proportional uses Velocity::Zero (exact CSS transition: no overshoot past 1.0).
    let mut css = AnimationStore::new();
    let anim_css = Curve::tween_proportional(0.1, Easing::EASE_IN);
    css.set(N, prop::OPACITY, 0.0);
    css.animate(N, prop::OPACITY, 1.0, anim_css);
    css.tick_at(0.095);
    let x_rev = css.get(N, prop::OPACITY).unwrap();
    css.animate(N, prop::OPACITY, 0.0, anim_css);
    for k in 1..=30 {
        css.tick_at(0.095 + 0.1 * (k as f64 / 30.0));
        let v = css.get(N, prop::OPACITY).unwrap();
        assert!(v <= x_rev + 1e-6 && v >= 0.0, "CSS proportional dipped past reversal: {v} > {x_rev}");
    }

    // AnimExt::proportional keeps Velocity::Inherit unless .velocity(Velocity::Zero) is chained.
    let ext = Curve::tween(0.1, Easing::EASE_IN_OUT).proportional();
    assert_eq!(ext.blend, Blend::Proportional);
    assert_eq!(ext.velocity, Velocity::Inherit);
    assert_eq!(ext.velocity(Velocity::Zero), Curve::tween_proportional(0.1, Easing::EASE_IN_OUT));

    // C1 continuous velocity turnaround when inheriting velocity on EASE_IN_OUT.
    let mut inh = AnimationStore::new();
    inh.set(N, X, 0.0);
    inh.animate(N, X, 100.0, ext);
    inh.set_time(0.05);
    let (x0, v0) = (inh.sample(N, X).unwrap(), inh.sample_velocity(N, X).unwrap());
    let id = inh.animate(N, X, 0.0, ext);
    let (x1, v1) = (inh.sample(N, X).unwrap(), inh.sample_velocity(N, X).unwrap());
    assert_close(x1, x0, 1e-4, "position continuous");
    assert_close(v1, v0, 1e-2, "velocity continuous with Velocity::Inherit");
    assert!((inh.logical_end(id).unwrap() - 0.1).abs() < 1e-4, "50% reversal shortens to 50 ms");
}

#[test]
fn multiple_rapid_flips_track_css_reversing_shortening_factor() {
    let dur = 0.1_f32;
    for easing in [Easing::LINEAR, Easing::EASE_OUT, Easing::EASE_IN_OUT] {
        let mut store = AnimationStore::new();
        let anim = Curve::tween_proportional(dur, easing);
        store.set(N, X, 0.0);
        let id = store.animate(N, X, 1.0, anim);

        // Track W3C CSS Transitions Level 1 reversing shortening factor explicitly.
        let mut r = 1.0_f64;
        let mut t0 = 0.0_f64;
        let mut cur_dur = dur as f64;
        let flips: &[(f64, f32)] = &[
            (0.03, 0.0),
            (0.04, 1.0),
            (0.07, 0.0),
            (0.08, 1.0),
            (0.095, 0.0),
        ];
        for &(t, next_target) in flips {
            store.tick_at(t);
            let u = ((t - t0) / cur_dur).clamp(0.0, 1.0) as f32;
            let p = easing.eval(u) as f64;
            let expected_r = (p * r + (1.0 - r)).abs().clamp(0.0, 1.0);
            let expected_dur = dur as f64 * expected_r;

            store.animate(N, X, next_target, anim);
            let got_end = store.logical_end(id).unwrap();
            assert!(
                (got_end - (t + expected_dur)).abs() < 2e-5,
                "{easing:?} flip at {t} -> {next_target}: got end {got_end}, want {} (r={expected_r})",
                t + expected_dur
            );
            r = expected_r;
            t0 = t;
            cur_dur = expected_dur;
        }
        store.tick_at(t0 + cur_dur + 1e-4);
        assert!(!store.is_animating(N, X), "{easing:?} settled after final flip");
        assert_eq!(store.get(N, X), Some(0.0));
    }
}

#[test]
fn partial_farther_and_same_direction_retargets() {
    let anim = Curve::tween_proportional(0.1, Easing::LINEAR);

    // Partial reversal (3-state button: hover 1.02 -> press 0.96, at 0.99 release off-button to 1.00).
    let mut store = AnimationStore::new();
    store.set(N, prop::SCALE, 1.02);
    let id = store.animate(N, prop::SCALE, 0.96, anim);
    store.tick_at(0.05); // halfway -> 0.99
    assert_close(store.get(N, prop::SCALE).unwrap(), 0.99, 1e-5, "halfway");
    store.animate(N, prop::SCALE, 1.00, anim); // +0.01 out of 0.06 span = 1/6
    assert!(
        (store.logical_end(id).unwrap() - (0.05 + 0.1 / 6.0)).abs() < 2e-5,
        "partial reversal scaled by 1/6: {:?}",
        store.logical_end(id)
    );

    // Farther reversal past origin is capped at full duration and resets origin to x.
    let mut far = AnimationStore::new();
    far.set(N, X, 0.0);
    let id_far = far.animate(N, X, 1.0, anim);
    far.tick_at(0.03); // x = 0.3
    far.animate(N, X, -2.0, anim); // delta = -2.3 > span 1.0 -> full 0.1 s, new origin = 0.3
    assert!((far.logical_end(id_far).unwrap() - 0.13).abs() < 1e-5, "capped at full duration");
    far.tick_at(0.06); // 30% of 0.3 -> -2.0
    far.animate(N, X, 0.3, anim); // exact reversal to new origin 0.3 -> 30 ms
    assert!(
        (far.logical_end(id_far).unwrap() - 0.09).abs() < 2e-5,
        "fresh origin after unshortened farther reversal: {:?}",
        far.logical_end(id_far)
    );

    // Same-direction retarget keeps full duration.
    let mut same = AnimationStore::new();
    same.set(N, X, 0.0);
    let id_same = same.animate(N, X, 1.0, anim);
    same.tick_at(0.03); // x = 0.3
    same.animate(N, X, 0.6, anim); // closer, still moving positively -> full 0.1 s
    assert!((same.logical_end(id_same).unwrap() - 0.13).abs() < 1e-5, "same-direction keeps full duration");
}

#[test]
fn overshoot_clamps_to_duration_and_same_timestamp_reversal_is_instant() {
    // Overshoot easing reversed while past target clamps return duration to `duration`.
    let mut over = AnimationStore::new();
    let anim_over = Curve::tween_proportional(0.1, Easing::OVERSHOOT);
    over.set(N, X, 0.0);
    let id_over = over.animate(N, X, 1.0, anim_over);
    // Find a time where OVERSHOOT is above 1.0.
    over.tick_at(0.05);
    assert!(over.get(N, X).unwrap() > 1.0, "expected overshoot above 1.0");
    over.animate(N, X, 0.0, anim_over);
    assert!(
        (over.logical_end(id_over).unwrap() - 0.15).abs() < 1e-5,
        "overshoot reversal must cap at full duration"
    );

    // Immediate reversal at t = t0 (zero movement yet) settles immediately at origin.
    let mut imm = AnimationStore::new();
    let anim = Curve::tween_proportional(0.1, Easing::EASE);
    imm.set(N, prop::SCALE, 1.0);
    imm.animate(N, prop::SCALE, 0.96, anim);
    let id_imm = imm.animate(N, prop::SCALE, 1.0, anim.completion(99));
    assert!((imm.logical_end(id_imm).unwrap() - 0.0).abs() < 1e-6);
    imm.tick_at(0.0);
    assert!(!imm.is_animating(N, prop::SCALE));
    assert_eq!(imm.get(N, prop::SCALE), Some(1.0));
    assert!(
        imm.events().contains(&MotionEvent::Completed { token: 99, node: N, prop: prop::SCALE.id, finished: true }),
        "completion event emitted immediately"
    );
}

#[test]
fn zero_negative_and_nan_durations_land_instantly_without_nan() {
    for bad in [0.0_f32, -0.1, f32::NAN] {
        let mut store = AnimationStore::new();
        let anim = Curve::tween_proportional(bad, Easing::EASE_OUT);
        store.set(N, prop::SCALE, 1.0);
        store.animate(N, prop::SCALE, 0.5, anim);
        store.tick_at(0.0);
        assert!(!store.is_animating(N, prop::SCALE), "duration {bad} must settle immediately");
        assert_eq!(store.get(N, prop::SCALE), Some(0.5));
        assert!(store.velocity(N, prop::SCALE).unwrap().is_finite());

        // Also when reversing an in-flight tween with a non-positive/NaN proportional tween.
        store.animate(N, prop::SCALE, 1.0, Curve::tween_proportional(0.1, Easing::LINEAR));
        store.tick_at(0.03);
        store.animate(N, prop::SCALE, 0.5, anim);
        store.tick_at(0.03);
        assert!(!store.is_animating(N, prop::SCALE), "reversing with {bad} settles immediately");
        assert_eq!(store.get(N, prop::SCALE), Some(0.5));
    }
}

#[test]
fn reduced_motion_policy_is_respected() {
    let mut store = AnimationStore::new();
    store.set_reduced_motion(true);

    // Spatial / Scale jump immediately under reduced motion.
    store.set(N, prop::SCALE, 1.0);
    store.animate(N, prop::SCALE, 0.96, Curve::tween_proportional(0.1, Easing::EASE_OUT));
    store.tick_at(0.0);
    assert!(!store.is_animating(N, prop::SCALE));
    assert_eq!(store.get(N, prop::SCALE), Some(0.96));

    // Zero-duration opacity stays instant under reduced motion.
    store.set(N, prop::OPACITY, 0.0);
    store.animate(N, prop::OPACITY, 1.0, Curve::tween_proportional(0.0, Easing::EASE_OUT));
    store.tick_at(0.0);
    assert!(!store.is_animating(N, prop::OPACITY));
    assert_eq!(store.get(N, prop::OPACITY), Some(1.0));

    // Short opacity tween (< 0.18 s) switches to EASE_IN_OUT and still reverses proportionally.
    store.set(N, prop::OPACITY, 0.0);
    let id = store.animate(N, prop::OPACITY, 1.0, Curve::tween_proportional(0.1, Easing::LINEAR));
    store.tick_at(0.05); // EASE_IN_OUT(0.5) == 0.5
    assert_close(store.get(N, prop::OPACITY).unwrap(), 0.5, 1e-4, "reduced opacity uses EASE_IN_OUT");
    store.animate(N, prop::OPACITY, 0.0, Curve::tween_proportional(0.1, Easing::LINEAR));
    assert!(
        (store.logical_end(id).unwrap() - 0.10).abs() < 1e-4,
        "reduced opacity reversal still scales proportionally (50 ms)"
    );
    store.tick_at(0.101);
    assert!(!store.is_animating(N, prop::OPACITY));
    assert_eq!(store.get(N, prop::OPACITY), Some(0.0));

    // Long opacity tween (> 0.18 s) caps at REDUCED_FADE (0.18 s) and reverses proportionally.
    store.set(N, prop::OPACITY, 0.0);
    let id2 = store.animate(N, prop::OPACITY, 1.0, Curve::tween_proportional(0.8, Easing::EASE_OUT));
    assert!((store.logical_end(id2).unwrap() - 0.281).abs() < 1e-4, "capped at 0.18 s fade");
    store.tick_at(0.101 + 0.09); // halfway through 0.18 s -> 0.5
    store.animate(N, prop::OPACITY, 0.0, Curve::tween_proportional(0.8, Easing::EASE_OUT));
    assert!(
        (store.logical_end(id2).unwrap() - (0.101 + 0.18)).abs() < 1e-4,
        "reversed reduced fade scales off 0.18 s cap"
    );
}

#[test]
fn asymmetric_enter_leave_delayed_pulse_and_unchanged_target_noop() {
    // Asymmetric durations: 80 ms press, 160 ms release; reversed at 25% -> 40 ms return.
    let mut store = AnimationStore::new();
    let press = Curve::tween_proportional(0.08, Easing::LINEAR);
    let release = Curve::tween_proportional(0.16, Easing::LINEAR);
    store.set(N, prop::SCALE, 1.0);
    let id = store.animate(N, prop::SCALE, 0.96, press);

    // Re-declaring the same target while in flight must NOT restart the tween.
    store.tick_at(0.02); // 25% -> 0.99
    let epoch = store.epoch(id);
    store.animate(N, prop::SCALE, 0.96, press);
    assert_eq!(store.epoch(id), epoch, "unchanged target is a no-op for Velocity::Zero");
    assert!((store.logical_end(id).unwrap() - 0.08).abs() < 1e-6);

    // Reverse on 160 ms release -> 0.25 * 0.16 = 0.04 s (ends at 0.06).
    store.animate(N, prop::SCALE, 1.0, release);
    assert!((store.logical_end(id).unwrap() - 0.06).abs() < 1e-5);
    store.tick_at(0.060_1);
    assert!(!store.is_animating(N, prop::SCALE));
    assert_eq!(store.get(N, prop::SCALE), Some(1.0));

    // Re-declaring the same target while at rest must NOT wake the track.
    store.animate(N, prop::SCALE, 1.0, release);
    assert!(!store.is_animating(N, prop::SCALE));

    // Delayed reversal (as in Live::pulse): scales at the scheduled due time `ev.at`.
    let mut pulse = AnimationStore::new();
    let lin = Curve::tween_proportional(0.1, Easing::LINEAR);
    pulse.set(N, prop::SCALE, 1.0);
    pulse.animate(N, prop::SCALE, 0.96, lin);
    pulse.animate(N, prop::SCALE, 1.0, lin.delay(0.03));
    pulse.tick_at(0.045); // 15 ms after 30 ms pulse release -> halfway back (0.994)
    assert_close(pulse.get(N, prop::SCALE).unwrap(), 0.994, 1e-5, "delayed pulse midpoint");
    pulse.tick_at(0.060_1);
    assert!(!pulse.is_animating(N, prop::SCALE), "delayed pulse settles at 60 ms");
    assert_eq!(pulse.get(N, prop::SCALE), Some(1.0));
}

#[test]
fn multilane_color_and_default_tween_regression() {
    // Multi-lane OKLab color reverses synchronously across moving lanes.
    let mut store = AnimationStore::new();
    let anim = Curve::tween_proportional(0.1, Easing::LINEAR);
    let red = Color::hex(0xff0000);
    let blue = Color::hex(0x0000ff);
    store.set(N, prop::FILL, red);
    let id = store.animate(N, prop::FILL, blue, anim);
    store.tick_at(0.03);
    store.animate(N, prop::FILL, red, anim);
    assert!((store.logical_end(id).unwrap() - 0.06).abs() < 1e-5);
    store.tick_at(0.060_1);
    assert!(!store.is_animating(N, prop::FILL));
    let settled = store.get(N, prop::FILL).unwrap();
    assert_close(settled.r, red.r, 1e-3, "red.r");
    assert_close(settled.b, red.b, 1e-3, "red.b");

    // Reversing a default additive Curve::tween with Curve::tween_proportional cancels the stack.
    let mut mixed = AnimationStore::new();
    mixed.set(N, X, 0.0);
    mixed.animate(N, X, 1.0, Curve::tween(0.1, Easing::LINEAR));
    mixed.tick_at(0.03);
    let id_mix = mixed.animate(N, X, 0.0, anim);
    assert!((mixed.logical_end(id_mix).unwrap() - 0.06).abs() < 1e-5);
    mixed.tick_at(0.060_1);
    assert!(!mixed.is_animating(N, X));
    assert_eq!(mixed.get(N, X), Some(0.0));

    // Default Curve::tween remains untouched (additive, full duration).
    let mut def = AnimationStore::new();
    def.set(N, X, 0.0);
    def.animate(N, X, 1.0, Curve::tween(0.1, Easing::LINEAR));
    def.tick_at(0.03);
    let id_def = def.animate(N, X, 0.0, Curve::tween(0.1, Easing::LINEAR));
    assert!((def.logical_end(id_def).unwrap() - 0.13).abs() < 1e-5);
    def.tick_at(0.07);
    assert!(def.is_animating(N, X), "default Curve::tween stays full-duration additive");
}

#[test]
fn animated_value_and_retarget_match_store() {
    let anim = Curve::tween_proportional(0.1, Easing::EASE_OUT);
    let mut a = Animated::new(1.0_f32);
    let mut store = AnimationStore::new();
    store.set(N, prop::SCALE, 1.0);

    a.animate_to(0.96, anim, 0.0);
    store.animate(N, prop::SCALE, 0.96, anim);

    // Unchanged target is a no-op on Animated too.
    a.animate_to(0.96, anim, 0.02);
    assert!((a.settle_time() - 0.1).abs() < 1e-6);

    // Reverse at 30 ms using `retarget` (should preserve Blend::Proportional + Velocity::Zero).
    a.retarget(1.0, 0.03);
    store.set_time(0.03);
    store.animate(N, prop::SCALE, 1.0, anim);

    // Flip again at 45 ms using `retarget`.
    a.retarget(0.96, 0.045);
    store.set_time(0.045);
    store.animate(N, prop::SCALE, 0.96, anim);

    for k in 0..=20 {
        let t = 0.045 + k as f64 * 0.005;
        store.set_time(t);
        assert_close(a.sample(t), store.sample(N, prop::SCALE).unwrap(), 1e-5, "Animated vs Store");
    }
    assert!(a.is_settled(a.settle_time() + 1e-5));
    assert_eq!(a.sample(a.settle_time() + 1e-5), 0.96);
}

#[test]
fn scene_and_non_tween_blend_proportional_behave_cleanly() {
    let mut scene = Scene::new();
    scene.insert(N, NodeSpec::new(Rect::new(0.0, 0.0, 40.0, 40.0)), Mount::Initial);
    scene.frame_at(0.0);
    let anim = Curve::tween_proportional(0.1, Easing::LINEAR);
    scene.animate(N, prop::SCALE, 0.5, anim);
    scene.frame_at(0.03);
    assert_close(scene.get(N, prop::SCALE).unwrap(), 0.85, 1e-5, "scene scale 30%");
    scene.animate(N, prop::SCALE, 1.0, anim);
    scene.frame_at(0.045);
    assert_close(scene.get(N, prop::SCALE).unwrap(), 0.925, 1e-5, "scene scale halfway back");
    let out = scene.frame_at(0.061);
    assert!(!out.animating, "scene settled after shortened 30 ms return");
    assert_eq!(scene.get(N, prop::SCALE), Some(1.0));

    // Blend::Proportional on a Spring merges cleanly like Blend::Merge.
    let mut a = AnimationStore::new();
    let mut b = AnimationStore::new();
    a.set(N, X, 0.0);
    b.set(N, X, 0.0);
    a.animate(N, X, 100.0, motion::SETTLE.proportional());
    b.animate(N, X, 100.0, motion::SETTLE.merge());
    a.tick_at(0.05);
    b.tick_at(0.05);
    a.animate(N, X, 0.0, motion::SETTLE.proportional());
    b.animate(N, X, 0.0, motion::SETTLE.merge());
    a.tick_at(0.09);
    b.tick_at(0.09);
    assert_eq!(a.get(N, X), b.get(N, X));
}
