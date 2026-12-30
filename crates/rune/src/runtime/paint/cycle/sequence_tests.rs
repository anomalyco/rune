//! Regression tests for delayed (`pending_start`) and finite (`is_finite`) opacity-only
//! `LoopKind::Sequence` loops on `loop_step` (`LoopOnly`) and `try_patch_quiet_loops`.

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;

use crate::{Beat, Color, Cx, Easing, El, Env, LoopSpec, ManualClock, Runtime, Sequence, el};

const STEP: f64 = 0.0625;
const BG: Color = Color { r: 0.10, g: 0.12, b: 0.16, a: 1.0 };
const ACCENT: Color = Color { r: 0.25, g: 0.65, b: 0.95, a: 1.0 };

const FINITE_LINEAR: &[Beat] = &[
    Beat::new(0.0).opacity(0.25),
    Beat::new(0.5).opacity(0.75).easing(Easing::LINEAR),
];

const ACTIVE_16HZ: &[Beat] = &[
    Beat::new(0.0).opacity(0.4),
    Beat::new(0.5).opacity(0.8).easing(Easing::LINEAR),
    Beat::new(1.0).opacity(0.4).easing(Easing::LINEAR),
];

fn assert_bit_identical<S: 'static>(actual: &Runtime<S>, expected: &Runtime<S>, label: &str) {
    assert_eq!(actual.instances.len(), expected.instances.len(), "{label}: instance count mismatch");
    for (i, (a, b)) in actual.instances.iter().zip(&expected.instances).enumerate() {
        assert_eq!(bytemuck::bytes_of(a), bytemuck::bytes_of(b), "{label}: instance {i} differed");
    }
}

fn attach_manual_clock<S: 'static>(rt: &mut Runtime<S>, start_s: f64) {
    rt.set_system_reduced_motion(false);
    rt.set_live_visible(true);
    rt.core_mut().wall_start = Some(crate::time::now());
    let mut clock = ManualClock::new(60.0);
    clock.seek(start_s);
    rt.core_mut().frame.set_test_clock(clock);
}

fn single_leaf_view(spec: &LoopSpec, _: &mut Cx<LoopSpec>) -> El {
    el().size(120.0, 80.0).fill(BG).child(
        el().key("dot")
            .absolute(16.0, 16.0)
            .size(8.0, 8.0)
            .fill(Color::WHITE)
            .a11y_hidden()
            .looping(*spec),
    )
}

#[test]
fn finite_opacity_sequence_matches_build_until_expiration() {
    let cases = [
        ("hold", LoopSpec::sequence(Sequence::new(FINITE_LINEAR))),
        ("release", LoopSpec::sequence(Sequence::new(FINITE_LINEAR).release())),
        ("hold-paced", LoopSpec::sequence(Sequence::new(FINITE_LINEAR).fps(16.0))),
    ];
    for (label, spec) in cases {
        let mut checked = Runtime::new(spec, single_leaf_view, (120.0, 80.0), Env::new(true, 1.25));
        checked.set_system_reduced_motion(false);
        checked.set_live_visible(true);
        checked.frame(0.0);
        assert_eq!(checked.core().paint.keep.or_init().cycles.sequences.len(), 1, "{label}");
        assert_eq!(checked.core().paint.keep.or_init().cycles.drawn_loops.len(), 1, "{label}");
        assert!(checked.core().paint.keep.or_init().cycles.has_deferrable_ambient_loops(), "{label}");
        assert!(
            !checked.core_mut().paint_cycle_tick(),
            "{label}: wall-clock paint_cycle_tick must refuse sequences"
        );
        for k in 1..=7u32 {
            assert_eq!(
                checked.core_mut().loop_step_checked(STEP),
                Err("checked against an ordinary frame"),
                "{label}: k={k}"
            );
            checked.frame(STEP);
            assert_eq!(checked.core_mut().loop_checked(), Some((0, 0.0)), "{label}: k={k}");
        }
        assert_eq!(
            checked.core_mut().loop_step_checked(STEP),
            Err("a sequence stopped"),
            "{label}: expiration must fall back to build()"
        );
        assert!(!checked.frame(STEP), "{label}: must stop animating after expiration");
        assert_eq!(checked.wake_deadline(), None, "{label}: no wake after expiration");
        assert!(checked.core().paint.keep.or_init().cycles.sequences.is_empty(), "{label}");
    }

    for (label, spec) in [
        ("hold-live", LoopSpec::sequence(Sequence::new(FINITE_LINEAR))),
        ("release-live", LoopSpec::sequence(Sequence::new(FINITE_LINEAR).release())),
    ] {
        let make = || {
            let mut rt = Runtime::new(spec, single_leaf_view, (120.0, 80.0), Env::new(true, 1.25));
            attach_manual_clock(&mut rt, 1.0);
            rt.frame(0.0);
            rt
        };
        let (mut fast, mut ref_rt) = (make(), make());
        let builds0 = fast.core().tree.build_gen;
        let patches0 = fast.core().paint.fast.or_init().quiet_loop_patches;
        for k in 1..=3u32 {
            let now = 1.0 + f64::from(k) * STEP;
            fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
            ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
            let patched = fast
                .core_mut()
                .loop_step(STEP)
                .unwrap_or_else(|why| panic!("{label}: loop_step failed at k={k}: {why}"));
            assert!(!patched.is_empty(), "{label}: k={k}");
            ref_rt.core_mut().clear_idle_stamp_for_test();
            ref_rt.frame(STEP);
            assert_bit_identical(&fast, &ref_rt, &format!("{label}: loop_step k={k}"));
        }
        for k in 4..=7u32 {
            let now = 1.0 + f64::from(k) * STEP;
            fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
            ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
            ref_rt.core_mut().clear_idle_stamp_for_test();
            assert!(fast.frame(STEP), "{label}: quiet frame still animating at k={k}");
            ref_rt.frame(STEP);
            assert_bit_identical(&fast, &ref_rt, &format!("{label}: quiet frame k={k}"));
        }
        assert_eq!(fast.core().tree.build_gen, builds0, "{label}: must skip build() while active");
        assert_eq!(fast.core().paint.fast.or_init().quiet_loop_patches, patches0 + 4, "{label}");

        fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.5);
        ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.5);
        assert_eq!(fast.core_mut().loop_step(STEP), Err("a sequence stopped"), "{label}");
        ref_rt.core_mut().clear_idle_stamp_for_test();
        assert!(!fast.frame(STEP), "{label}: must stop animating at expiry");
        assert!(!ref_rt.frame(STEP), "{label}: ref must stop animating at expiry");
        assert_eq!(fast.core().tree.build_gen, builds0 + 1, "{label}: expiry must rebuild");
        assert!(fast.core().paint.keep.or_init().cycles.sequences.is_empty(), "{label}");
        assert_eq!(fast.wake_deadline(), None, "{label}");
        assert_bit_identical(&fast, &ref_rt, &format!("{label}: expiry"));
    }
}

#[test]
fn delayed_opacity_sequence_holds_pending_pose_alongside_active_loop_and_rebuilds_on_start() {
    const DELAY: f64 = 0.15625;
    fn pair_view(delayed: &LoopSpec, _: &mut Cx<LoopSpec>) -> El {
        let active = LoopSpec::sequence(Sequence::new(ACTIVE_16HZ).repeating().fps(16.0));
        el().size(120.0, 80.0)
            .fill(BG)
            .child(
                el().key("active")
                    .absolute(8.0, 8.0)
                    .size(8.0, 8.0)
                    .fill(Color::WHITE)
                    .a11y_hidden()
                    .looping(active),
            )
            .child(
                el().key("delayed")
                    .absolute(24.0, 8.0)
                    .size(8.0, 8.0)
                    .fill(ACCENT)
                    .a11y_hidden()
                    .looping(*delayed),
            )
    }

    let cases = [
        ("repeating", LoopSpec::sequence(Sequence::new(FINITE_LINEAR).delay(DELAY).repeating())),
        ("release", LoopSpec::sequence(Sequence::new(FINITE_LINEAR).delay(DELAY).release())),
    ];
    for (label, delayed) in cases {
        let mut checked = Runtime::new(delayed, pair_view, (120.0, 80.0), Env::new(true, 1.0));
        checked.set_system_reduced_motion(false);
        checked.set_live_visible(true);
        assert!(!checked.frame(0.0), "{label}: paced active + delayed starts non-animating");
        assert_eq!(checked.core().paint.keep.or_init().cycles.sequences.len(), 2, "{label}");
        assert!(checked.core().paint.keep.or_init().cycles.has_deferrable_ambient_loops(), "{label}");
        for k in 1..=2u32 {
            assert_eq!(
                checked.core_mut().loop_step_checked(STEP),
                Err("checked against an ordinary frame"),
                "{label}: checked k={k}"
            );
            checked.frame(STEP);
            assert_eq!(checked.core_mut().loop_checked(), Some((0, 0.0)), "{label}: k={k}");
        }
        assert_eq!(
            checked.core_mut().loop_step_checked(0.03125),
            Err("a sequence started"),
            "{label}: crossing pending start must rebuild"
        );

        let make = || {
            let mut rt = Runtime::new(delayed, pair_view, (120.0, 80.0), Env::new(true, 1.0));
            attach_manual_clock(&mut rt, 1.0);
            rt.frame(0.0);
            rt
        };
        let (mut fast, mut ref_rt) = (make(), make());
        let builds0 = fast.core().tree.build_gen;
        for (now, expected_wake) in [(1.0625, 1.125), (1.125, 1.15625)] {
            fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
            ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
            let patched = fast
                .core_mut()
                .loop_step(STEP)
                .unwrap_or_else(|why| panic!("{label}: loop_step failed at {now}: {why}"));
            assert_eq!(patched.len(), 1, "{label}: only active sibling changes at {now}");
            assert!(
                (fast.wake_deadline().expect("wake") - expected_wake).abs() < 1e-9,
                "{label}: expected wake {expected_wake} at {now}"
            );
            ref_rt.core_mut().clear_idle_stamp_for_test();
            ref_rt.frame(STEP);
            assert_bit_identical(&fast, &ref_rt, &format!("{label}: pending {now}"));
        }
        assert_eq!(fast.core().tree.build_gen, builds0, "{label}: must skip build() while delayed");

        fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.15625);
        ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.15625);
        assert_eq!(fast.core_mut().loop_step(0.03125), Err("a sequence started"), "{label}");
        ref_rt.core_mut().clear_idle_stamp_for_test();
        assert!(fast.frame(0.03125), "{label}: display-rate delayed sibling starts animating");
        ref_rt.frame(0.03125);
        assert_eq!(fast.core().tree.build_gen, builds0 + 1, "{label}: start must rebuild once");
        assert_bit_identical(&fast, &ref_rt, &format!("{label}: start"));

        fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.21875);
        ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.21875);
        assert!(fast.core_mut().loop_step(STEP).is_ok(), "{label}: both active step in place");
        ref_rt.core_mut().clear_idle_stamp_for_test();
        ref_rt.frame(STEP);
        assert_bit_identical(&fast, &ref_rt, &format!("{label}: post-start"));
    }
}

#[test]
fn solo_delayed_sequence_preserves_wake_and_respects_reduced_motion_and_time_scale() {
    struct Scaled {
        spec: LoopSpec,
        scale: f32,
    }
    fn scaled_view(s: &Scaled, cx: &mut Cx<Scaled>) -> El {
        cx.time_scale(s.scale);
        el().size(120.0, 80.0).fill(BG).child(
            el().key("dot")
                .absolute(16.0, 16.0)
                .size(8.0, 8.0)
                .fill(Color::WHITE)
                .a11y_hidden()
                .looping(s.spec),
        )
    }

    let delayed = LoopSpec::sequence(Sequence::new(FINITE_LINEAR).delay(0.5));
    let make = || {
        let mut rt = Runtime::new(
            Scaled { spec: delayed, scale: 2.0 },
            scaled_view,
            (120.0, 80.0),
            Env::new(true, 1.0),
        );
        attach_manual_clock(&mut rt, 1.0);
        rt.frame(0.0);
        rt
    };
    let (mut fast, mut ref_rt) = (make(), make());
    assert!(!fast.animating);
    assert_eq!(fast.core().paint.keep.or_init().cycles.sequences.len(), 1);
    assert!((fast.wake_deadline().expect("scaled wake") - 1.25).abs() < 1e-9);
    let builds0 = fast.core().tree.build_gen;

    fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.125);
    ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.125);
    ref_rt.core_mut().clear_idle_stamp_for_test();
    assert!(!fast.frame(0.125), "still delayed at t=0.25");
    ref_rt.frame(0.125);
    assert_eq!(fast.core().tree.build_gen, builds0, "quiet frame before delay skips build()");
    assert!((fast.wake_deadline().expect("preserved wake") - 1.25).abs() < 1e-9);
    assert_bit_identical(&fast, &ref_rt, "scaled solo delayed quiet frame");

    fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.25);
    ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.25);
    ref_rt.core_mut().clear_idle_stamp_for_test();
    assert!(fast.frame(0.125), "starts at t=0.5");
    ref_rt.frame(0.125);
    assert_eq!(fast.core().tree.build_gen, builds0 + 1, "crossing delay rebuilds");
    assert_bit_identical(&fast, &ref_rt, "scaled solo delayed start");

    let mut paused = Runtime::new(
        Scaled { spec: LoopSpec::sequence(Sequence::new(FINITE_LINEAR)), scale: 0.0 },
        scaled_view,
        (120.0, 80.0),
        Env::new(true, 1.0),
    );
    attach_manual_clock(&mut paused, 1.0);
    paused.frame(0.0);
    paused.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.0 + STEP);
    assert_eq!(paused.core_mut().loop_step(STEP), Err("not live"));
    assert_eq!(paused.wake_deadline(), None);

    let mut held = Runtime::new(
        LoopSpec::sequence(Sequence::new(FINITE_LINEAR).delay(0.25)),
        single_leaf_view,
        (120.0, 80.0),
        Env::new(true, 1.0),
    );
    attach_manual_clock(&mut held, 1.0);
    held.set_system_reduced_motion(true);
    held.frame(0.0);
    assert!(held.core().paint.keep.or_init().cycles.sequences.is_empty());
    assert!(held.core().paint.keep.or_init().cycles.drawn_loops.is_empty());
    assert_eq!(held.wake_deadline(), None);

    let mut essential = Runtime::new(
        LoopSpec::sequence(Sequence::new(FINITE_LINEAR)).essential(true),
        single_leaf_view,
        (120.0, 80.0),
        Env::new(true, 1.0),
    );
    attach_manual_clock(&mut essential, 1.0);
    essential.set_system_reduced_motion(true);
    essential.frame(0.0);
    assert_eq!(essential.core().paint.keep.or_init().cycles.sequences.len(), 1);
    for k in 1..=7u32 {
        essential
            .core_mut()
            .frame
            .test_clock_mut()
            .expect("manual clock")
            .seek(1.0 + f64::from(k) * STEP);
        assert!(essential.core_mut().loop_step(STEP).is_ok(), "essential k={k}");
    }
    essential.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.5);
    assert_eq!(essential.core_mut().loop_step(STEP), Err("a sequence stopped"));
}

#[test]
fn delayed_and_finite_isolated_layer_sequence_matches_build() {
    fn layer_view(spec: &LoopSpec, _: &mut Cx<LoopSpec>) -> El {
        el().size(120.0, 80.0).fill(BG).child(
            el().key("grp")
                .absolute(16.0, 16.0)
                .size(24.0, 12.0)
                .a11y_hidden()
                .looping(*spec)
                .child(el().absolute(0.0, 0.0).size(10.0, 10.0).fill(Color::WHITE))
                .child(el().absolute(4.0, 0.0).size(10.0, 10.0).fill(ACCENT)),
        )
    }

    let spec = LoopSpec::sequence(Sequence::new(FINITE_LINEAR).delay(0.125));
    let make = || {
        let mut rt = Runtime::new(spec, layer_view, (120.0, 80.0), Env::new(true, 1.0));
        attach_manual_clock(&mut rt, 1.0);
        rt.frame(0.0);
        rt
    };
    let (mut fast, mut ref_rt) = (make(), make());
    assert_eq!(fast.core().paint.keep.or_init().cycles.sequences.len(), 1);
    assert!((fast.wake_deadline().expect("wake") - 1.125).abs() < 1e-9);
    let builds0 = fast.core().tree.build_gen;

    fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.0625);
    ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.0625);
    ref_rt.core_mut().clear_idle_stamp_for_test();
    assert!(!fast.frame(STEP));
    ref_rt.frame(STEP);
    assert_eq!(fast.core().tree.build_gen, builds0);
    assert!((fast.wake_deadline().expect("wake") - 1.125).abs() < 1e-9);
    assert_bit_identical(&fast, &ref_rt, "layer delayed quiet");

    fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.125);
    ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.125);
    ref_rt.core_mut().clear_idle_stamp_for_test();
    assert!(fast.frame(STEP));
    ref_rt.frame(STEP);
    assert_eq!(fast.core().tree.build_gen, builds0 + 1);
    assert_bit_identical(&fast, &ref_rt, "layer start");

    for k in 1..=7u32 {
        let now = 1.125 + f64::from(k) * STEP;
        fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
        ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
        assert!(fast.core_mut().loop_step(STEP).is_ok(), "layer active k={k}");
        ref_rt.core_mut().clear_idle_stamp_for_test();
        ref_rt.frame(STEP);
        assert_bit_identical(&fast, &ref_rt, &format!("layer active k={k}"));
    }

    fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.625);
    ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.625);
    assert_eq!(fast.core_mut().loop_step(STEP), Err("a sequence stopped"));
    ref_rt.core_mut().clear_idle_stamp_for_test();
    assert!(!fast.frame(STEP));
    ref_rt.frame(STEP);
    assert_eq!(fast.core().tree.build_gen, builds0 + 2);
    assert!(fast.core().paint.keep.or_init().cycles.sequences.is_empty());
    assert_eq!(fast.wake_deadline(), None);
    assert_bit_identical(&fast, &ref_rt, "layer expiry");
}
#[test]
fn paced_finite_and_delayed_sequences_rebuild_at_expiry_with_intact_idle_stamp() {
    for (label, spec) in [
        ("paced-hold", LoopSpec::sequence(Sequence::new(FINITE_LINEAR).fps(16.0))),
        ("paced-release", LoopSpec::sequence(Sequence::new(FINITE_LINEAR).fps(16.0).release())),
    ] {
        let make = || {
            let mut rt = Runtime::new(spec, single_leaf_view, (120.0, 80.0), Env::new(true, 1.25));
            attach_manual_clock(&mut rt, 1.0);
            rt.frame(0.0);
            rt
        };
        let (mut fast, mut ref_rt) = (make(), make());
        assert!(!fast.animating, "{label}: paced sequence must not mark animating");
        assert_eq!(fast.core().paint.keep.or_init().cycles.sequences.len(), 1, "{label}");
        assert!(fast.core().paint.fast.or_init().idle_stamp.is_some(), "{label}");
        let builds0 = fast.core().tree.build_gen;
        let patches0 = fast.core().paint.fast.or_init().quiet_loop_patches;

        for k in 1..=7u32 {
            let now = 1.0 + f64::from(k) * STEP;
            fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
            ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
            assert!(!fast.frame(STEP), "{label}: paced active k={k}");
            ref_rt.core_mut().clear_idle_stamp_for_test();
            ref_rt.frame(STEP);
            assert_bit_identical(&fast, &ref_rt, &format!("{label}: active k={k}"));
        }
        assert_eq!(fast.core().tree.build_gen, builds0, "{label}: active frames skip build()");
        assert_eq!(fast.core().paint.fast.or_init().quiet_loop_patches, patches0 + 7, "{label}");
        assert!(fast.core().paint.fast.or_init().idle_stamp.is_some(), "{label}: stamp intact");

        let pre_expiry = fast.instances.clone();
        fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.5);
        ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.5);
        assert!(!fast.frame(STEP), "{label}: expired at t=0.5");
        ref_rt.core_mut().clear_idle_stamp_for_test();
        assert!(!ref_rt.frame(STEP), "{label}: ref expired at t=0.5");
        assert_eq!(
            fast.core().tree.build_gen,
            builds0 + 1,
            "{label}: terminal frame with intact idle_stamp must rebuild"
        );
        assert!(
            fast.instances.len() != pre_expiry.len()
                || fast
                    .instances
                    .iter()
                    .zip(&pre_expiry)
                    .any(|(a, b)| bytemuck::bytes_of(a) != bytemuck::bytes_of(b)),
            "{label}: expiry must land final pose instead of freezing"
        );
        assert!(fast.core().paint.keep.or_init().cycles.sequences.is_empty(), "{label}");
        assert!(!fast.core().has_running_painted_loop(), "{label}");
        assert_eq!(fast.wake_deadline(), None, "{label}");
        assert_bit_identical(&fast, &ref_rt, &format!("{label}: expiry"));

        let skips0 = fast.core().idle_skip_counts().0;
        for k in 9..=11u32 {
            let now = 1.0 + f64::from(k) * STEP;
            fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
            ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
            assert!(!fast.frame(STEP), "{label}: idle k={k}");
            ref_rt.core_mut().clear_idle_stamp_for_test();
            ref_rt.frame(STEP);
            assert_bit_identical(&fast, &ref_rt, &format!("{label}: idle k={k}"));
        }
        assert_eq!(fast.core().tree.build_gen, builds0 + 1, "{label}: post-expiry skips build()");
        assert_eq!(fast.core().idle_skip_counts().0, skips0 + 3, "{label}: idle skips resume");
        assert_eq!(fast.wake_deadline(), None, "{label}");
    }

    // Jumping a delayed finite sequence straight past `delay + duration` in one frame must also
    // rebuild instead of taking an ordinary idle skip at the pending pose.
    for (label, spec, expects_change) in [
        ("delayed-jump-hold", LoopSpec::sequence(Sequence::new(FINITE_LINEAR).delay(0.125).fps(16.0)), true),
        ("delayed-jump-release", LoopSpec::sequence(Sequence::new(FINITE_LINEAR).delay(0.125).fps(16.0).release()), false),
    ] {
        let make = || {
            let mut rt = Runtime::new(spec, single_leaf_view, (120.0, 80.0), Env::new(true, 1.0));
            attach_manual_clock(&mut rt, 1.0);
            rt.frame(0.0);
            rt
        };
        let (mut fast, mut ref_rt) = (make(), make());
        assert!(fast.core().paint.fast.or_init().idle_stamp.is_some(), "{label}");
        assert_eq!(fast.core().paint.keep.or_init().cycles.sequences.len(), 1, "{label}");
        let builds0 = fast.core().tree.build_gen;
        let pre = fast.instances.clone();
        fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.75);
        ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.75);
        assert!(!fast.frame(0.75), "{label}");
        ref_rt.core_mut().clear_idle_stamp_for_test();
        assert!(!ref_rt.frame(0.75), "{label}");
        assert_eq!(fast.core().tree.build_gen, builds0 + 1, "{label}: late frame must rebuild");
        if expects_change {
            assert!(
                fast.instances.iter().zip(&pre).any(|(a, b)| bytemuck::bytes_of(a) != bytemuck::bytes_of(b)),
                "{label}: late frame must update pending pose to final beat"
            );
        }
        assert!(fast.core().paint.keep.or_init().cycles.sequences.is_empty(), "{label}");
        assert!(!fast.core().has_running_painted_loop(), "{label}");
        assert_eq!(fast.wake_deadline(), None, "{label}");
        assert_bit_identical(&fast, &ref_rt, label);
    }
}

#[test]
fn finished_oneshot_sequence_leaves_sibling_loop_stepping_loop_only() {
    const MOVE_HOLD: &[Beat] = &[
        Beat::new(0.0).opacity(0.0).translate(0.0, 8.0),
        Beat::new(0.25).opacity(0.8).translate(4.0, 2.0).easing(Easing::LINEAR),
    ];
    const SCALE_HOLD: &[Beat] = &[
        Beat::new(0.0).opacity(0.5).scale(0.8),
        Beat::new(0.25).opacity(1.0).scale(1.0).easing(Easing::LINEAR),
    ];
    const OPACITY_SHORT: &[Beat] = &[
        Beat::new(0.0).opacity(0.25),
        Beat::new(0.25).opacity(0.75).easing(Easing::LINEAR),
    ];

    fn pair_view(oneshot: &Sequence, _: &mut Cx<Sequence>) -> El {
        el().size(160.0, 80.0)
            .fill(BG)
            .child(
                el().key("entrance")
                    .absolute(16.0, 16.0)
                    .size(20.0, 20.0)
                    .fill(ACCENT)
                    .a11y_hidden()
                    .sequence(*oneshot),
            )
            .child(
                el().key("pulse")
                    .absolute(64.0, 16.0)
                    .size(8.0, 8.0)
                    .fill(Color::WHITE)
                    .a11y_hidden()
                    .sequence(Sequence::new(ACTIVE_16HZ).repeating()),
            )
    }

    let cases = [
        ("move-hold", Sequence::new(MOVE_HOLD), true),
        ("move-release", Sequence::new(MOVE_HOLD).release(), true),
        ("scale-hold", Sequence::new(SCALE_HOLD), true),
        ("opacity-hold", Sequence::new(OPACITY_SHORT), false),
        ("opacity-release", Sequence::new(OPACITY_SHORT).release(), false),
    ];
    for (label, oneshot, refuses_while_active) in cases {
        let make = || {
            let mut rt = Runtime::new(oneshot, pair_view, (160.0, 80.0), Env::new(true, 1.25));
            attach_manual_clock(&mut rt, 1.0);
            rt.frame(0.0);
            rt
        };
        let (mut fast, mut ref_rt) = (make(), make());
        if refuses_while_active {
            fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.0 + STEP);
            assert!(fast.core_mut().loop_step(STEP).is_err(), "{label}: must refuse while active");
        }
        // Advance past the 0.25 s one-shot (plus extra frames for any scale-settle tail).
        let mut now = 1.0;
        for _ in 0..8 {
            now += STEP;
            fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
            ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
            ref_rt.core_mut().clear_idle_stamp_for_test();
            fast.frame(STEP);
            ref_rt.frame(STEP);
        }
        assert_bit_identical(&fast, &ref_rt, &format!("{label}: post-expiry build"));
        assert_eq!(
            fast.core().paint.keep.or_init().cycles.drawn_loops.len(),
            1,
            "{label}: finished one-shot must leave drawn_loops"
        );
        assert_eq!(
            fast.core().paint.keep.or_init().cycles.sequences.len(),
            1,
            "{label}: only repeating sibling stays recorded"
        );

        let builds0 = fast.core().tree.build_gen;
        for k in 1..=4u32 {
            now += STEP;
            fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
            ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
            let patched = fast
                .core_mut()
                .loop_step(STEP)
                .unwrap_or_else(|why| panic!("{label}: loop_step refused at k={k}: {why}"));
            assert_eq!(patched.len(), 1, "{label}: only repeating sibling patched at k={k}");
            ref_rt.core_mut().clear_idle_stamp_for_test();
            ref_rt.frame(STEP);
            assert_bit_identical(&fast, &ref_rt, &format!("{label}: loop_step k={k}"));
        }
        let patches0 = fast.core().paint.fast.or_init().quiet_loop_patches;
        for k in 1..=2u32 {
            now += STEP;
            fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
            ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
            ref_rt.core_mut().clear_idle_stamp_for_test();
            assert!(fast.frame(STEP), "{label}: sibling still animates at quiet k={k}");
            ref_rt.frame(STEP);
            assert_bit_identical(&fast, &ref_rt, &format!("{label}: quiet k={k}"));
        }
        assert_eq!(fast.core().tree.build_gen, builds0, "{label}: must skip full build()");
        assert_eq!(fast.core().paint.fast.or_init().quiet_loop_patches, patches0 + 2, "{label}");
    }
}

#[test]
fn finished_oneshot_sequence_replays_on_retarget_and_new_key_and_unmounts_cleanly() {
    const FIRST: &[Beat] = &[
        Beat::new(0.0).opacity(0.2).translate(0.0, 8.0),
        Beat::new(0.125).opacity(1.0).translate(0.0, 0.0).easing(Easing::LINEAR),
    ];
    const SECOND: &[Beat] = &[
        Beat::new(0.0).opacity(0.3).translate(-6.0, 0.0),
        Beat::new(0.125).opacity(0.9).translate(6.0, 0.0).easing(Easing::LINEAR),
    ];
    #[derive(Clone, Copy)]
    struct State {
        key: &'static str,
        seq: Option<Sequence>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = el().size(160.0, 80.0).fill(BG).child(
            el().key("pulse")
                .absolute(64.0, 16.0)
                .size(8.0, 8.0)
                .fill(Color::WHITE)
                .a11y_hidden()
                .sequence(Sequence::new(ACTIVE_16HZ).repeating()),
        );
        if let Some(seq) = s.seq {
            root = root.child(
                el().key(s.key)
                    .absolute(16.0, 16.0)
                    .size(16.0, 16.0)
                    .fill(ACCENT)
                    .a11y_hidden()
                    .sequence(seq),
            );
        }
        root
    }

    let make = || {
        let mut rt = Runtime::new(
            State { key: "card-a", seq: Some(Sequence::new(FIRST)) },
            view,
            (160.0, 80.0),
            Env::new(true, 1.0),
        );
        attach_manual_clock(&mut rt, 1.0);
        rt.frame(0.0);
        rt
    };
    let (mut fast, mut ref_rt) = (make(), make());
    let mut now = 1.0;
    let step_both = |fast: &mut Runtime<State>, ref_rt: &mut Runtime<State>, now: &mut f64, n: usize| {
        for _ in 0..n {
            *now += STEP;
            fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(*now);
            ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(*now);
            ref_rt.core_mut().clear_idle_stamp_for_test();
            fast.frame(STEP);
            ref_rt.frame(STEP);
        }
    };
    let assert_loop_only = |fast: &mut Runtime<State>, ref_rt: &mut Runtime<State>, now: &mut f64, label: &str| {
        *now += STEP;
        fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(*now);
        ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(*now);
        fast.core_mut()
            .loop_step(STEP)
            .unwrap_or_else(|why| panic!("{label}: loop_step refused: {why}"));
        ref_rt.core_mut().clear_idle_stamp_for_test();
        ref_rt.frame(STEP);
        assert_bit_identical(fast, ref_rt, label);
    };

    step_both(&mut fast, &mut ref_rt, &mut now, 3);
    assert_loop_only(&mut fast, &mut ref_rt, &mut now, "after first");

    // Retargeting the sequence spec on the same key restarts it and blocks loop_step while moving.
    for rt in [&mut fast, &mut ref_rt] {
        rt.update(|s, _| s.seq = Some(Sequence::new(SECOND)));
    }
    step_both(&mut fast, &mut ref_rt, &mut now, 1);
    assert_eq!(fast.core_mut().loop_step(STEP), Err("a sequence that moves"));
    step_both(&mut fast, &mut ref_rt, &mut now, 2);
    assert_loop_only(&mut fast, &mut ref_rt, &mut now, "after retarget");

    // Swapping the key replays the same sequence spec cleanly; wait for the default presence
    // spring to finish before asserting loop-only stepping.
    for rt in [&mut fast, &mut ref_rt] {
        rt.update(|s, _| s.key = "card-b");
    }
    step_both(&mut fast, &mut ref_rt, &mut now, 1);
    assert_eq!(fast.core_mut().loop_step(STEP), Err("a sequence that moves"));
    step_both(&mut fast, &mut ref_rt, &mut now, 2);
    assert_eq!(fast.core().paint.keep.or_init().cycles.drawn_loops.len(), 1);
    step_both(&mut fast, &mut ref_rt, &mut now, 14);
    assert_loop_only(&mut fast, &mut ref_rt, &mut now, "after new key");

    // Unmounting the one-shot keeps the sibling stepping loop-only once exit settles.
    for rt in [&mut fast, &mut ref_rt] {
        rt.update(|s, _| s.seq = None);
    }
    step_both(&mut fast, &mut ref_rt, &mut now, 16);
    assert_loop_only(&mut fast, &mut ref_rt, &mut now, "after unmount");
}

#[test]
fn finished_finite_slides_and_marquee_keep_loop_counts_balanced() {
    fn marquee_view(_: &(), _: &mut Cx<()>) -> El {
        let slide = LoopSpec::slide(0.125, [0.0, 0.0], [0.5, 0.0]).easing(Easing::LINEAR);
        el().size(160.0, 64.0)
            .fill(BG)
            .child(
                el().absolute(8.0, 8.0).size(80.0, 16.0).clip_soft(0.0).child(
                    el().key("mq").size(40.0, 16.0).fill(ACCENT).looping(slide).loop_times(1),
                ),
            )
            .child(
                el().key("pulse")
                    .absolute(120.0, 8.0)
                    .size(8.0, 8.0)
                    .fill(Color::WHITE)
                    .a11y_hidden()
                    .sequence(Sequence::new(ACTIVE_16HZ).repeating()),
            )
    }
    let mut mq = Runtime::new((), marquee_view, (160.0, 64.0), Env::new(true, 1.0));
    attach_manual_clock(&mut mq, 1.0);
    mq.frame(0.0);
    assert_eq!(mq.core().paint.keep.or_init().cycles.slides.len(), 1);
    for k in 1..=3u32 {
        mq.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.0 + f64::from(k) * STEP);
        mq.frame(STEP);
    }
    mq.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.0 + 4.0 * STEP);
    assert!(mq.core().paint.keep.or_init().cycles.slides.is_empty());
    assert_eq!(mq.core().paint.keep.or_init().cycles.drawn_loops.len(), 1);
    assert!(mq.core_mut().loop_step(STEP).is_ok(), "finished marquee must not block sibling");

    // Mismatched counter-slide counts must never record a 2-loop slide when only 1 half remains.
    fn pair_view(&(win_times, child_times): &(u32, u32), _: &mut Cx<(u32, u32)>) -> El {
        let band = LoopSpec::slide(0.125, [0.0, 0.0], [1.0, 0.0]).easing(Easing::LINEAR);
        let counter = LoopSpec::slide(0.125, [0.0, 0.0], [-0.5, 0.0]).easing(Easing::LINEAR);
        el().size(240.0, 48.0)
            .fill(BG)
            .child(
                el().key("win")
                    .absolute(16.0, 12.0)
                    .size(60.0, 24.0)
                    .clip_fade(8.0, 0.0, 8.0, 0.0)
                    .looping(band)
                    .loop_times(win_times)
                    .child(
                        el().key("ctr")
                            .absolute(0.0, 0.0)
                            .size(120.0, 24.0)
                            .looping(counter)
                            .loop_times(child_times)
                            .child(el().size(120.0, 24.0).fill(ACCENT)),
                    ),
            )
            .child(
                el().key("pulse")
                    .absolute(200.0, 12.0)
                    .size(8.0, 8.0)
                    .fill(Color::WHITE)
                    .a11y_hidden()
                    .sequence(Sequence::new(ACTIVE_16HZ).repeating()),
            )
    }
    for counts in [(1, 1), (1, 2), (2, 1)] {
        let mut rt = Runtime::new(counts, pair_view, (240.0, 48.0), Env::new(true, 1.0));
        attach_manual_clock(&mut rt, 1.0);
        rt.frame(0.0);
        for k in 1..=6u32 {
            rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.0 + f64::from(k) * STEP);
            if rt.core_mut().loop_step(STEP).is_err() {
                rt.frame(STEP);
            }
        }
        rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.0 + 7.0 * STEP);
        assert!(rt.core().paint.keep.or_init().cycles.slides.is_empty(), "{counts:?}");
        assert_eq!(rt.core().paint.keep.or_init().cycles.drawn_loops.len(), 1, "{counts:?}");
        assert!(rt.core_mut().loop_step(STEP).is_ok(), "{counts:?}: sibling must step loop-only");
    }
}
