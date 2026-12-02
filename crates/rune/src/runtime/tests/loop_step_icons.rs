use std::time::Duration;

use super::*;
use crate::el::{icon, row};
use crate::render::{KIND_GLYPH, KIND_RECT};
use crate::text::Icon;
use crate::{Color, Cycle, TextStyle, text};

static ANIM_PULSE: Icon = Icon {
    name: "loop-step-anim-pulse",
    view: 24.0,
    body: r#"<path d="M2 12H22" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="butt"><animate attributeName="opacity" values="0.2;1;0.2" dur="1s" repeatCount="indefinite"/></path>"#,
};

/// Finite animated icon that holds at full opacity until `t = 0.4s`, then snaps to `0.2` and
/// finishes — letting tests verify wake arbitration before, at, and after completion.
static ANIM_HOLD_FINITE: Icon = Icon {
    name: "loop-step-anim-hold-finite",
    view: 24.0,
    body: r#"<path d="M2 12H22" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="butt"><set attributeName="opacity" to="0.2" begin="0.4s"/></path>"#,
};

static SPIN_ARC: Icon = Icon {
    name: "loop-step-spin-arc",
    view: 16.0,
    body: r#"<path d="M8 2A6 6 0 0 1 13.258 10.89" stroke="currentColor" stroke-width="2" stroke-linecap="round" fill="none"/>"#,
};

const CYCLE_STOPS: &[(f32, f32)] = &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)];

#[derive(Clone, Copy)]
enum Mode {
    IconOnly,
    SteppedCycleOnly(f32),
    IconAndSteppedCycle(&'static Icon, f32),
    IconAndContinuousCycle,
    IconAndShimmer,
    IconAndPacedRotation(f32),
}

fn cycle_dot(fps: f32) -> El {
    el().key("dot")
        .size(16.0, 16.0)
        .fill(Color::WHITE)
        .a11y_hidden()
        .cycle(Cycle { period: 1.0, phase: 0.0, stops: CYCLE_STOPS, still: 0.5, fps })
}

fn mode_view(mode: &Mode, _: &mut Cx<Mode>) -> El {
    let mut root = row().key("root").size(240.0, 60.0).gap(12.0);
    match *mode {
        Mode::IconOnly => {
            root = root.child(icon(&ANIM_PULSE, 24.0).key("anim").color(Color::WHITE));
        }
        Mode::SteppedCycleOnly(fps) => {
            root = root.child(cycle_dot(fps));
        }
        Mode::IconAndSteppedCycle(ic, fps) => {
            root = root
                .child(icon(ic, 24.0).key("anim").color(Color::WHITE))
                .child(cycle_dot(fps));
        }
        Mode::IconAndContinuousCycle => {
            root = root
                .child(icon(&ANIM_PULSE, 24.0).key("anim").color(Color::WHITE))
                .child(cycle_dot(Cycle::DISPLAY_RATE));
        }
        Mode::IconAndPacedRotation(fps) => {
            root = root
                .child(icon(&ANIM_PULSE, 24.0).key("anim").color(Color::WHITE))
                .child(
                    icon(&SPIN_ARC, 16.0)
                        .key("rot")
                        .color(Color::WHITE)
                        .looping(rune_motion::LoopSpec::rotation(1.0).fps(fps)),
                );
        }
        Mode::IconAndShimmer => {
            let font = TextStyle::new(13.0, 400.0);
            let w = 30.0f32;
            let spec = |a: f32, b: f32| {
                rune_motion::LoopSpec::slide(1.0, [a, 0.0], [b, 0.0])
                    .easing(rune_motion::Easing::LINEAR)
            };
            let lit = el()
                .key("lit")
                .absolute(0.0, 0.0)
                .w(w)
                .h_full()
                .looping(spec(1.0, -52.0 / w))
                .child(text("Working").font(font).color(Color::WHITE).absolute(0.0, 0.0));
            let sheen = el()
                .key("sheen")
                .absolute(0.0, 0.0)
                .w(w)
                .h_full()
                .clip_fade(w / 2.0, 0.0, w / 2.0, 0.0)
                .looping(spec(-1.0, 52.0 / w))
                .child(lit);
            let label = row()
                .child(text("Working").key("label").font(font).color(Color { r: 1.0, g: 1.0, b: 1.0, a: 0.4 }))
                .child(sheen);
            root = root
                .child(icon(&ANIM_PULSE, 24.0).key("anim").color(Color::WHITE))
                .child(label);
        }
    }
    root
}

fn find_icon_slot(rt: &Runtime<Mode>) -> usize {
    rt.instances.iter().position(|i| i.params[1] == KIND_GLYPH).expect("animated icon glyph instance")
}

fn find_cycle_slot(rt: &Runtime<Mode>) -> usize {
    rt.instances.iter().position(|i| i.params[1] == KIND_RECT).expect("opacity cycle rect instance")
}

fn set_wall_clock<S: 'static>(rt: &mut Runtime<S>, secs: f64) {
    rt.wall_start = Some(crate::time::now() - Duration::from_secs_f64(secs));
}

#[test]
fn loop_step_animated_icon_beside_stepped_cycle_patches_both_and_matches_full_frame() {
    let mut rt = Runtime::new(
        Mode::IconAndSteppedCycle(&ANIM_PULSE, 10.0),
        mode_view,
        (240.0, 60.0),
        Env::new(true, 1.0),
    );
    set_wall_clock(&mut rt, 0.0);
    assert!(!rt.frame(0.0), "stepped cycle beside animated icon sleeps on loop_wake");
    let paint0 = rt.core().paint_count();
    let icon_idx = find_icon_slot(&rt);
    let cycle_idx = find_cycle_slot(&rt);
    let uv0 = rt.instances[icon_idx].uv;
    let alpha0 = rt.instances[cycle_idx].params[3];

    // First wake is the icon's ~1/30 s tick (earlier than the 10 Hz cycle's 0.1 s).
    let due1 = rt.wake_deadline().expect("wake armed");
    assert!(due1 < 0.05, "expected icon's ~1/30 s wake before 10 Hz cycle, got {due1}");

    set_wall_clock(&mut rt, due1 + 0.001);
    let patched = rt.core_mut().loop_step(due1 + 0.001).expect("loop_step must accept icon beside cycle");
    assert_eq!(rt.core().paint_count(), paint0, "loop_step must skip full repaint");
    assert!(patched.windows(2).all(|w| w[0] < w[1]), "patched indices must be strictly ascending: {patched:?}");
    assert!(patched.contains(&(icon_idx as u32)), "animated icon slot must be patched: {patched:?}");
    assert!(patched.contains(&(cycle_idx as u32)), "opacity cycle slot must be patched: {patched:?}");
    assert_ne!(rt.instances[icon_idx].uv, uv0, "animated icon double-buffered UV must flip");
    assert!((rt.instances[cycle_idx].params[3] - alpha0).abs() > 1e-3, "opacity cycle alpha must advance");

    // RUNE_LOOP_CHECK=1 parity path on the virtual clock: zero refusal, zero difference.
    let mut checked = Runtime::new(
        Mode::IconAndSteppedCycle(&ANIM_PULSE, 10.0),
        mode_view,
        (240.0, 60.0),
        Env::new(true, 1.0),
    );
    assert!(!checked.frame(0.0));
    let mut comparisons = 0usize;
    for _ in 0..8 {
        let dt = 1.0 / 20.0;
        let step = checked.core_mut().loop_step_checked(dt);
        assert_eq!(step, Err("checked against an ordinary frame"), "loop_step check must not refuse icon + cycle");
        checked.frame(dt);
        let diff = checked.core_mut().loop_checked().expect("checked step must compare against ordinary frame");
        assert_eq!(diff, (0, 0.0), "loop_step prediction must match ordinary frame exactly");
        comparisons += 1;
    }
    assert_eq!(comparisons, 8);
}

#[test]
fn loop_step_next_wake_is_earlier_of_animated_icon_and_stepped_cycle() {
    // 1. Fast animated icon (30 Hz) beside slow stepped cycle (4 Hz): icon wake wins.
    let mut fast_icon = Runtime::new(
        Mode::IconAndSteppedCycle(&ANIM_PULSE, 4.0),
        mode_view,
        (240.0, 60.0),
        Env::new(true, 1.0),
    );
    set_wall_clock(&mut fast_icon, 0.0);
    assert!(!fast_icon.frame(0.0));
    let w1 = fast_icon.wake_deadline().expect("wake armed");
    assert!(w1 < 0.05, "icon wake (~0.033s) must precede 4 Hz cycle (0.25s): {w1}");
    set_wall_clock(&mut fast_icon, w1 + 0.001);
    assert!(fast_icon.core_mut().loop_step(w1 + 0.001).is_ok());
    let w2 = fast_icon.wake_deadline().expect("next wake armed");
    assert!(
        w2 - fast_icon.clock < 0.05,
        "after step, next wake must still track the earlier icon wake (~0.033s, got {})",
        w2 - fast_icon.clock
    );

    // 2. Holding finite icon (changes & finishes at t = 0.4s) beside 6 Hz stepped cycle (dt = 1/6s).
    let mut hold = Runtime::new(
        Mode::IconAndSteppedCycle(&ANIM_HOLD_FINITE, 6.0),
        mode_view,
        (240.0, 60.0),
        Env::new(true, 1.0),
    );
    set_wall_clock(&mut hold, 0.0);
    assert!(!hold.frame(0.0));
    let paint0 = hold.core().paint_count();
    let icon_idx = find_icon_slot(&hold);
    let cycle_idx = find_cycle_slot(&hold);
    let uv0 = hold.instances[icon_idx].uv;

    // Wake 1 (~0.167s): cycle is earlier than icon's 0.4s hold.
    let w1 = hold.wake_deadline().expect("wake 1");
    assert!((w1 - 1.0 / 6.0).abs() < 1e-3, "expected 6 Hz cycle wake (~0.167s), got {w1}");
    let dt1 = (w1 + 0.0005) - hold.clock;
    set_wall_clock(&mut hold, w1 + 0.0005);
    let p1 = hold.core_mut().loop_step(dt1).expect("step 1");
    assert!(p1.contains(&(cycle_idx as u32)));
    assert!(!p1.contains(&(icon_idx as u32)), "holding icon must not patch before t = 0.4s");

    // Wake 2 (~0.334s): cycle is still earlier than icon's 0.4s hold.
    let w2 = hold.wake_deadline().expect("wake 2");
    assert!((w2 - (hold.clock + 1.0 / 6.0)).abs() < 1e-3, "expected second cycle wake (~0.334s), got {w2}");
    let dt2 = (w2 + 0.0005) - hold.clock;
    set_wall_clock(&mut hold, w2 + 0.0005);
    let p2 = hold.core_mut().loop_step(dt2).expect("step 2");
    assert!(p2.contains(&(cycle_idx as u32)));
    assert!(!p2.contains(&(icon_idx as u32)));

    // Wake 3: icon's 0.4s deadline is now EARLIER than cycle's next tick (~0.501s).
    let w3 = hold.wake_deadline().expect("wake 3");
    assert!((w3 - 0.4).abs() < 0.005, "expected earlier icon wake at 0.4s (before cycle's ~0.5s), got {w3}");
    let dt3 = (w3 + 0.001) - hold.clock;
    set_wall_clock(&mut hold, w3 + 0.001);
    let p3 = hold.core_mut().loop_step(dt3).expect("step 3");
    assert!(p3.contains(&(icon_idx as u32)), "icon must patch at t = 0.4s");
    assert!(p3.contains(&(cycle_idx as u32)), "cycle must patch at t = 0.4s");
    assert_ne!(hold.instances[icon_idx].uv, uv0, "icon UV must flip at t = 0.4s");

    // Icon has finished; stepped cycle must keep waking on its own 6 Hz schedule.
    let w4 = hold.wake_deadline().expect("cycle wake survives finished icon");
    assert!(
        (w4 - (hold.clock + 1.0 / 6.0)).abs() < 1e-3,
        "after finite icon finishes, next wake must be cycle's 1/6s tick, got {}",
        w4 - hold.clock
    );
    let dt4 = (w4 + 0.0005) - hold.clock;
    set_wall_clock(&mut hold, w4 + 0.0005);
    let p4 = hold.core_mut().loop_step(dt4).expect("step 4 after icon finished");
    assert!(p4.contains(&(cycle_idx as u32)));
    assert!(!p4.contains(&(icon_idx as u32)), "finished icon must stop patching");
    assert_eq!(hold.core().paint_count(), paint0, "all steps ran without a full repaint");
}

#[test]
fn loop_step_animated_icon_beside_continuous_cycle_and_shimmer_slide() {
    // 1. Animated icon beside continuous Cycle::DISPLAY_RATE.
    let mut rt = Runtime::new(
        Mode::IconAndContinuousCycle,
        mode_view,
        (240.0, 60.0),
        Env::new(true, 1.0),
    );
    set_wall_clock(&mut rt, 0.0);
    assert!(rt.frame(0.0), "continuous cycle keeps animating == true");
    let paint0 = rt.core().paint_count();
    let icon_idx = find_icon_slot(&rt);
    let cycle_idx = find_cycle_slot(&rt);

    // Late frame (> MAX_GAP) must still be refused when a continuous loop is animating.
    set_wall_clock(&mut rt, 0.5);
    assert_eq!(rt.core_mut().loop_step(0.5), Err("late"));

    // Tick 1 at 1/60 s: continuous cycle updates, 30 Hz icon holds until 1/30 s.
    set_wall_clock(&mut rt, 1.0 / 60.0);
    let p1 = rt.core_mut().loop_step(1.0 / 60.0).expect("continuous cycle + icon step 1");
    assert!(p1.contains(&(cycle_idx as u32)));
    assert!(!p1.contains(&(icon_idx as u32)));

    // Tick 2 at 2/60 = 1/30 s: both continuous cycle and 30 Hz icon patch together.
    set_wall_clock(&mut rt, 2.0 / 60.0);
    let p2 = rt.core_mut().loop_step(1.0 / 60.0).expect("continuous cycle + icon step 2");
    assert!(p2.contains(&(cycle_idx as u32)));
    assert!(p2.contains(&(icon_idx as u32)));
    assert_eq!(rt.core().paint_count(), paint0);

    // RUNE_LOOP_CHECK=1 parity across 6 ticks (both icon-hold and icon-flip ticks).
    let mut checked = Runtime::new(
        Mode::IconAndContinuousCycle,
        mode_view,
        (240.0, 60.0),
        Env::new(true, 1.0),
    );
    assert!(checked.frame(0.0));
    for _ in 0..6 {
        let dt = 1.0 / 60.0;
        assert_eq!(checked.core_mut().loop_step_checked(dt), Err("checked against an ordinary frame"));
        checked.frame(dt);
        assert_eq!(checked.core_mut().loop_checked(), Some((0, 0.0)));
    }

    // 2. Animated icon beside a counter-sliding shimmer (LoopSpec::slide).
    let mut shimmer = Runtime::new(
        Mode::IconAndShimmer,
        mode_view,
        (240.0, 60.0),
        Env::new(true, 1.0),
    );
    assert!(shimmer.frame(0.0));
    // Run one ordinary frame so the shimmer's anchor settles, then verify parity across icon flips.
    assert!(shimmer.frame(1.0 / 120.0));
    let mut checked_steps = 0usize;
    for _ in 0..12 {
        let dt = 1.0 / 120.0;
        let res = shimmer.core_mut().loop_step_checked(dt);
        assert_ne!(res, Err("an animated icon beside a loop"), "must not refuse icon beside shimmer");
        shimmer.frame(dt);
        if let Some(diff) = shimmer.core_mut().loop_checked() {
            assert_eq!(diff, (0, 0.0), "shimmer + animated icon step must match ordinary frame");
            checked_steps += 1;
        }
    }
    assert!(checked_steps > 0, "expected shimmer + animated icon steps to be checked");

    // 3. Animated icon beside a paced LoopSpec::rotation icon leaf (PR #3029 integration).
    let mut rot_rt = Runtime::new(
        Mode::IconAndPacedRotation(10.0),
        mode_view,
        (240.0, 60.0),
        Env::new(true, 1.0),
    );
    assert!(!rot_rt.frame(0.0));
    for _ in 0..6 {
        let dt = 1.0 / 20.0;
        assert_eq!(rot_rt.core_mut().loop_step_checked(dt), Err("checked against an ordinary frame"));
        assert!(!rot_rt.frame(dt));
        assert_eq!(rot_rt.core_mut().loop_checked(), Some((0, 0.0)));
    }
}

#[test]
fn loop_step_standalone_animated_icon_and_standalone_cycle_keep_working() {
    // 1. Standalone animated icon: fast step + RUNE_LOOP_CHECK=1 parity.
    let mut icon_rt = Runtime::new(Mode::IconOnly, mode_view, (240.0, 60.0), Env::new(true, 1.0));
    set_wall_clock(&mut icon_rt, 0.0);
    assert!(!icon_rt.frame(0.0));
    let paint0 = icon_rt.core().paint_count();
    let icon_idx = find_icon_slot(&icon_rt);
    let due = icon_rt.wake_deadline().expect("icon wake");
    set_wall_clock(&mut icon_rt, due + 0.001);
    let patched = icon_rt.core_mut().loop_step(due + 0.001).expect("standalone icon step");
    assert_eq!(patched, vec![icon_idx as u32]);
    assert_eq!(icon_rt.core().paint_count(), paint0);
    assert!(icon_rt.wake_deadline().is_some_and(|w| w > icon_rt.clock));

    let mut icon_checked = Runtime::new(Mode::IconOnly, mode_view, (240.0, 60.0), Env::new(true, 1.0));
    assert!(!icon_checked.frame(0.0));
    let dt = 0.05;
    assert_eq!(icon_checked.core_mut().loop_step_checked(dt), Err("checked against an ordinary frame"));
    icon_checked.frame(dt);
    assert_eq!(icon_checked.core_mut().loop_checked(), Some((0, 0.0)));

    // 2. Standalone stepped opacity cycle: fast step + RUNE_LOOP_CHECK=1 parity.
    let mut cycle_rt = Runtime::new(
        Mode::SteppedCycleOnly(15.0),
        mode_view,
        (240.0, 60.0),
        Env::new(true, 1.0),
    );
    set_wall_clock(&mut cycle_rt, 0.0);
    assert!(!cycle_rt.frame(0.0));
    let paint0 = cycle_rt.core().paint_count();
    let cycle_idx = find_cycle_slot(&cycle_rt);
    let due = cycle_rt.wake_deadline().expect("cycle wake");
    set_wall_clock(&mut cycle_rt, due + 0.001);
    let patched = cycle_rt.core_mut().loop_step(due + 0.001).expect("standalone cycle step");
    assert_eq!(patched, vec![cycle_idx as u32]);
    assert_eq!(cycle_rt.core().paint_count(), paint0);
    assert!(cycle_rt.wake_deadline().is_some_and(|w| w > cycle_rt.clock));

    let mut cycle_checked = Runtime::new(
        Mode::SteppedCycleOnly(15.0),
        mode_view,
        (240.0, 60.0),
        Env::new(true, 1.0),
    );
    assert!(!cycle_checked.frame(0.0));
    let dt = 0.1;
    assert_eq!(cycle_checked.core_mut().loop_step_checked(dt), Err("checked against an ordinary frame"));
    cycle_checked.frame(dt);
    assert_eq!(cycle_checked.core_mut().loop_checked(), Some((0, 0.0)));

    // 3. Live wall-clock late wake (wall > deadline) with icon + cycle still matches full frame
    // when the fallback frame uses RESUME_STEP dt (verifying check_clock + check_t handoff).
    let mut live_checked = Runtime::new(
        Mode::IconAndSteppedCycle(&ANIM_HOLD_FINITE, 6.0),
        mode_view,
        (240.0, 60.0),
        Env::new(true, 1.0),
    );
    set_wall_clock(&mut live_checked, 0.0);
    assert!(!live_checked.frame(0.0));
    // Jump wall clock past the finite icon's 0.4s switch (well past the 1/6s cycle deadline).
    set_wall_clock(&mut live_checked, 0.42);
    assert_eq!(live_checked.core_mut().loop_step_checked(0.42), Err("checked against an ordinary frame"));
    live_checked.frame(1.0 / 120.0);
    assert_eq!(live_checked.core_mut().loop_checked(), Some((0, 0.0)));
}

#[test]
fn animated_icon_alone_in_faded_box_steps_and_matches_ordinary_frames() {
    fn alone_in_faded_box(_: &(), _: &mut Cx<()>) -> El {
        el().size(100.0, 100.0).child(
            el().absolute(10.0, 10.0)
                .size(24.0, 24.0)
                .opacity(0.5)
                .child(icon(&ANIM_PULSE, 24.0).color(Color::WHITE)),
        )
    }
    fn nested_faded_boxes(_: &(), _: &mut Cx<()>) -> El {
        el().size(100.0, 100.0).child(
            el().absolute(10.0, 10.0).size(24.0, 24.0).opacity(0.5).child(
                el().size(24.0, 24.0)
                    .opacity(0.4)
                    .child(icon(&ANIM_PULSE, 24.0).color(Color::WHITE)),
            ),
        )
    }
    fn faded_with_raised_sibling(_: &(), _: &mut Cx<()>) -> El {
        el().size(100.0, 100.0)
            .child(
                el().absolute(10.0, 10.0)
                    .size(24.0, 24.0)
                    .opacity(0.5)
                    .child(icon(&ANIM_PULSE, 24.0).color(Color::WHITE)),
            )
            .child(el().size(6.0, 6.0).raise())
    }

    type ViewFn = fn(&(), &mut Cx<()>) -> El;
    let cases: &[(&str, ViewFn)] = &[
        ("alone_folded", alone_in_faded_box),
        ("nested_folded", nested_faded_boxes),
        ("raised_folded", faded_with_raised_sibling),
    ];

    for &(label, view) in cases {
        let mut rt = Runtime::new((), view, (100.0, 100.0), Env::new(true, 1.0));
        set_wall_clock(&mut rt, 0.0);
        assert!(!rt.frame(0.0));
        assert!(
            !rt.instances.iter().any(|q| q.params[1] == crate::render::KIND_LAYER),
            "{label}: faded box around lone animated icon must fold"
        );
        let paint0 = rt.core().paint_count();
        let due = rt.wake_deadline().expect("icon wake");
        set_wall_clock(&mut rt, due + 0.001);
        let patched = rt
            .core_mut()
            .loop_step(due + 0.001)
            .unwrap_or_else(|why| panic!("{label}: loop_step refused: {why}"));
        assert_eq!(patched, vec![0], "{label}: must patch folded slot 0");
        assert_eq!(rt.core().paint_count(), paint0, "{label}: no repaint on loop_step");

        let mut checked = Runtime::new((), view, (100.0, 100.0), Env::new(true, 1.0));
        assert!(!checked.frame(0.0));
        for frame in 1..=6 {
            let dt = 0.05;
            assert_eq!(
                checked.core_mut().loop_step_checked(dt),
                Err("checked against an ordinary frame"),
                "{label} checked frame {frame}: must check, not refuse"
            );
            checked.frame(dt);
            assert_eq!(
                checked.core_mut().loop_checked(),
                Some((0, 0.0)),
                "{label} checked frame {frame}: differing instances"
            );
        }
    }
}

#[test]
fn animated_icon_alone_in_faded_box_under_same_icon_steps_the_right_instance() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().size(100.0, 100.0)
            .child(
                el().absolute(10.0, 10.0)
                    .size(24.0, 24.0)
                    .opacity(0.5)
                    .child(icon(&ANIM_PULSE, 24.0).color(Color::WHITE)),
            )
            .child(icon(&ANIM_PULSE, 24.0).absolute(10.0, 10.0).color(Color::WHITE))
    }

    let mut rt = Runtime::new((), view, (100.0, 100.0), Env::new(true, 1.0));
    set_wall_clock(&mut rt, 0.0);
    assert!(!rt.frame(0.0));
    assert_eq!(rt.instances.len(), 2, "faded box must fold, leaving two icon glyphs");
    let due = rt.wake_deadline().expect("icon wake");
    set_wall_clock(&mut rt, due + 0.001);
    let patched = rt
        .core_mut()
        .loop_step(due + 0.001)
        .unwrap_or_else(|why| panic!("stacked icon loop_step refused: {why}"));
    assert_eq!(patched, vec![0, 1], "stacked icons must patch both slots 0 and 1");

    let mut checked = Runtime::new((), view, (100.0, 100.0), Env::new(true, 1.0));
    assert!(!checked.frame(0.0));
    for frame in 1..=6 {
        let dt = 0.05;
        assert_eq!(
            checked.core_mut().loop_step_checked(dt),
            Err("checked against an ordinary frame"),
            "checked stacked icon frame {frame}: must check, not refuse"
        );
        checked.frame(dt);
        assert_eq!(
            checked.core_mut().loop_checked(),
            Some((0, 0.0)),
            "checked stacked icon frame {frame}: differing instances"
        );
    }
}
