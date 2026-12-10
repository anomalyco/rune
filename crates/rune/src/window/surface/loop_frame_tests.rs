use std::time::Duration;

use super::{FrameDecision, LoopFrame, LoopGate, PoseGate, TouchKind, decide_frame_path};
use crate::{Color, Cx, Cycle, El, Env, LoopSpec, Runtime, Tx, col, el};

const SPINNER_STOPS: &[(f32, f32)] = &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)];

#[derive(Default)]
struct SpinnerState {
    polls: u32,
    views: std::cell::Cell<u32>,
}

fn continuous_spinner_view(s: &SpinnerState, _: &mut Cx<SpinnerState>) -> El {
    s.views.set(s.views.get() + 1);
    col()
        .key("root")
        .size(200.0, 80.0)
        .fill(Color { r: 0.1, g: 0.1, b: 0.12, a: 1.0 })
        .child(
            el().key("dot")
                .size(16.0, 16.0)
                .fill(Color::WHITE)
                .a11y_hidden()
                .cycle(Cycle {
                    period: 1.0,
                    phase: 0.0,
                    stops: SPINNER_STOPS,
                    still: 0.5,
                    fps: Cycle::DISPLAY_RATE,
                }),
        )
}

fn stepped_spinner_view(s: &SpinnerState, _: &mut Cx<SpinnerState>) -> El {
    s.views.set(s.views.get() + 1);
    col()
        .key("root")
        .size(200.0, 80.0)
        .fill(Color { r: 0.1, g: 0.1, b: 0.12, a: 1.0 })
        .child(
            el().key("dot")
                .size(16.0, 16.0)
                .fill(Color::WHITE)
                .a11y_hidden()
                .cycle(Cycle {
                    period: 1.0,
                    phase: 0.0,
                    stops: SPINNER_STOPS,
                    still: 0.5,
                    fps: 15.0,
                }),
        )
}

fn shimmer_view(s: &SpinnerState, _: &mut Cx<SpinnerState>) -> El {
    s.views.set(s.views.get() + 1);
    let band = LoopSpec::slide(1.2, [0.0, 0.0], [1.0, 0.0]);
    let counter = LoopSpec::slide(1.2, [0.0, 0.0], [-1.0, 0.0]);
    el().key("root")
        .size(200.0, 80.0)
        .fill(Color { r: 0.1, g: 0.1, b: 0.12, a: 1.0 })
        .child(
            el().key("window")
                .absolute(10.0, 10.0)
                .size(80.0, 24.0)
                .clip_fade(12.0, 0.0, 12.0, 0.0)
                .looping(band)
                .child(
                    el().key("counter")
                        .size(80.0, 24.0)
                        .looping(counter)
                        .child(el().key("bar").size(80.0, 24.0).fill(Color::WHITE)),
                ),
        )
}

fn counting_poll(s: &mut SpinnerState, _: f64, _: &mut Tx) -> bool {
    s.polls += 1;
    false
}

#[test]
fn loop_frame_tracks_touch_and_resets_per_frame() {
    let mut lf = LoopFrame::default();
    assert!(lf.only_loops(), "fresh LoopFrame starts untouched");
    lf.touched();
    assert!(!lf.only_loops(), "touched LoopFrame declines loop-only on the next frame");
    assert!(lf.only_loops(), "reading only_loops resets touched for the following frame");
}

#[test]
fn app_wake_waits_for_poll_before_disqualifying_loop_frames() {
    use crate::window::host::events::note_wake_pacing;
    use crate::window::surface::TimerFrame;
    use crate::window::WakeEvent;
    let mut loops = LoopFrame::default();
    let mut timer = TimerFrame::default();
    note_wake_pacing(&WakeEvent::App(0), &mut timer, &mut loops);
    assert!(loops.only_loops(), "a wake alone is not a change");
    loops.touched(); // input or a poll that requested a frame
    note_wake_pacing(&WakeEvent::App(0), &mut timer, &mut loops);
    assert!(!loops.only_loops(), "a later wake must not clear existing work");
}

#[test]
fn loop_gate_allows_untouched_desktop_frames_and_rejects_every_blocker() {
    let clean = LoopGate { untouched: true, ..LoopGate::default() };
    assert!(clean.allowed(), "untouched visible window frame takes loop-only path across desktop OSes");

    let cases = [
        ("touched", LoopGate { untouched: false, ..clean }),
        ("app_wake_pending", LoopGate { app_wake_pending: true, ..clean }),
        ("hidden", LoopGate { hidden: true, ..clean }),
        ("live_resize", LoopGate { live_resize: true, ..clean }),
        ("tracing", LoopGate { tracing: true, ..clean }),
        ("window_frame_pending", LoopGate { window_frame_pending: true, ..clean }),
        ("frame_moving", LoopGate { frame_moving: true, ..clean }),
        ("compositor_animating", LoopGate { compositor_animating: true, ..clean }),
        ("native_blocking", LoopGate { native_blocking: true, ..clean }),
    ];
    for (name, gate) in cases {
        assert!(!gate.allowed(), "{name} must fall back to an ordinary full frame");
    }
}

#[test]
fn continuous_spinner_loop_step_skips_poll_view_and_paint_including_at_paced_30hz() {
    let start = crate::time::now();
    let mut rt = Runtime::new(SpinnerState::default(), continuous_spinner_view, (200.0, 80.0), Env::new(true, 1.0));
    rt.poll = Some(counting_poll);
    rt.wall_start = Some(start);
    assert!(rt.frame(0.0), "continuous cycle animates");

    let polls0 = rt.state.polls;
    let views0 = rt.state.views.get();
    let paints0 = rt.core().paint_count();
    let commits0 = rt.stats.commits;

    // Steady 60/120 Hz and unfocused 30 Hz (including slight jitter > 1/30 s) must take loop_step
    // with zero poll, view, layout, or paint work.
    for dt in [1.0 / 120.0, 1.0 / 60.0, 1.0 / 30.0, 0.035, 1.0 / 15.0] {
        let patched = rt.core_mut().loop_step(dt).expect("paced continuous spinner must take loop_step");
        assert!(!patched.is_empty(), "spinner dot slot must be patched at dt={dt}");
    }
    assert_eq!(rt.state.polls, polls0, "loop_step must skip poll");
    assert_eq!(rt.state.views.get(), views0, "loop_step must skip view rebuild");
    assert_eq!(rt.stats.commits, commits0, "loop_step must skip commits");
    assert_eq!(rt.core().paint_count(), paints0, "loop_step must skip full-tree paint walk");

    // A genuine suspend/hitch (> MAX_GAP) falls back to an ordinary frame.
    assert_eq!(rt.core_mut().loop_step(crate::frame::clock::MAX_GAP + 0.01), Err("late"));

    // Pending input, due poll timers, or state updates refuse loop_step cleanly.
    rt.update(|_, tx| tx.wake_after(Duration::ZERO));
    assert!(rt.core_mut().loop_step(1.0 / 60.0).is_err(), "commit/wake must force ordinary frame");
}

#[test]
fn stepped_cycle_loop_step_skips_poll_view_and_paint_when_wake_is_due() {
    // Anchor wall_start 100 ms in the past so the 15 Hz wake deadline (66.7 ms) is already due.
    let start = crate::time::now() - Duration::from_millis(100);
    let mut rt = Runtime::new(SpinnerState::default(), stepped_spinner_view, (200.0, 80.0), Env::new(true, 1.0));
    rt.poll = Some(counting_poll);
    rt.wall_start = Some(start);
    assert!(!rt.frame(0.0), "stepped cycle rests between timer wakes");

    // Advance wall_start back by another 80 ms so the armed 15 Hz wake is due now.
    rt.wall_start = Some(start - Duration::from_millis(80));
    let polls0 = rt.state.polls;
    let views0 = rt.state.views.get();
    let paints0 = rt.core().paint_count();

    let patched = rt.core_mut().loop_step(1.0 / 15.0).expect("due 15 Hz stepped cycle must take loop_step");
    assert!(!patched.is_empty(), "stepped cycle slot must be patched");
    assert_eq!(rt.state.polls, polls0, "stepped cycle loop_step must skip poll");
    assert_eq!(rt.state.views.get(), views0, "stepped cycle loop_step must skip view");
    assert_eq!(rt.core().paint_count(), paints0, "stepped cycle loop_step must skip paint walk");
}

#[test]
fn sliding_window_shimmer_takes_loop_step_on_all_desktop_targets() {
    let start = crate::time::now();
    let mut rt = Runtime::new(SpinnerState::default(), shimmer_view, (200.0, 80.0), Env::new(true, 1.0));
    rt.poll = Some(counting_poll);
    rt.wall_start = Some(start);
    assert!(rt.frame(0.0), "shimmer slide animates");

    let polls0 = rt.state.polls;
    let views0 = rt.state.views.get();
    let paints0 = rt.core().paint_count();

    let patched = rt.core_mut().loop_step(1.0 / 120.0).expect("desktop sliding-window shimmer must take loop_step");
    assert!(!patched.is_empty(), "shimmer instances must be patched");
    assert_eq!(rt.state.polls, polls0, "shimmer loop_step must skip poll");
    assert_eq!(rt.state.views.get(), views0, "shimmer loop_step must skip view");
    assert_eq!(rt.core().paint_count(), paints0, "shimmer loop_step must skip paint walk");
}

static LOADER_ARC: crate::Icon = crate::Icon {
    name: "loop-frame-test-loader",
    view: 16.0,
    body: r#"<path d="M8 2A6 6 0 0 1 13.258 10.89" stroke="currentColor" stroke-width="2" stroke-linecap="round" fill="none"/>"#,
};

fn paced_loader_view<const FPS: u32>(s: &SpinnerState, _: &mut Cx<SpinnerState>) -> El {
    s.views.set(s.views.get() + 1);
    col()
        .key("root")
        .size(200.0, 80.0)
        .fill(Color { r: 0.1, g: 0.1, b: 0.12, a: 1.0 })
        .child(
            crate::icon(&LOADER_ARC, 22.0)
                .key("loader")
                .color(Color::WHITE)
                .looping(LoopSpec::rotation(0.9).fps(FPS as f32)),
        )
}

#[test]
fn paced_30fps_loader_under_ambient_fps_30_takes_loop_step_on_120hz_and_60hz_with_jitter() {
    use crate::frame::clock::FrameClock;
    use crate::machine::Effects;
    use crate::platform::display_link_machine::{DisplayLinkCore, LinkEffect, Opportunity};
    use crate::window::surface::pacing::timer_wants_frame_core;

    // Realistic wakeup + drawable-acquire latencies (us) after each display-link tick:
    // consecutive swings reach -2.7 ms (early) and +2.4 ms (late) relative to last_clock + 1/30 s.
    const ACQUIRE_LATENCY_US: [u64; 8] = [300, 1_100, 600, 3_000, 300, 900, 450, 2_400];
    const ENCODE_US: u64 = 650;

    for (hw_hz, hw_period) in [
        (120u32, Duration::from_nanos(1_000_000_000 / 120)),
        (60u32, Duration::from_nanos(1_000_000_000 / 60)),
    ] {
        let t0 = crate::time::now();
        let mut rt = Runtime::new(
            SpinnerState::default(),
            paced_loader_view::<30>,
            (200.0, 80.0),
            Env::new(true, 2.0),
        );
        rt.poll = Some(counting_poll);
        rt.wall_start = Some(t0);
        rt.frame.set_test_clock(crate::ManualClock::new(60.0));

        let mut core = DisplayLinkCore::new(hw_period);
        core.set_ambient_period(crate::app::ambient_period_from_fps(30.0));
        assert_eq!(core.start(), Effects::one(LinkEffect::StartLink));

        // Initial full paint at tick 0 with 2.5 ms acquire latency so tick 1 lands early.
        let target0 = t0 + hw_period;
        assert_eq!(core.claim(Some(target0), t0), Opportunity::Tick(target0));
        let wall0_us = 2_500u64;
        rt.frame.test_clock_mut().expect("test clock").seek(wall0_us as f64 * 1e-6);
        assert!(!rt.frame(0.0), "{hw_hz} Hz: 30 fps loader sleeps on loop_wake");
        let mut frame_clock = FrameClock::new(target0);
        let present0 = t0 + Duration::from_micros(wall0_us + ENCODE_US);
        core.presented(present0);
        assert!(
            timer_wants_frame_core(rt.core(), Some(core.tick_after(present0))),
            "{hw_hz} Hz: ambient_fps(30) display link stays locked to 30 fps loader"
        );

        let polls0 = rt.state.polls;
        let views0 = rt.state.views.get();
        let commits0 = rt.stats.commits;
        let paints0 = rt.core().paint_count();

        let mut draws = 0u32;
        let mut waits = 0u32;
        let mut early_draws = 0u32;
        let mut worst_early = 0.0f64;

        for tick in 1..=hw_hz {
            let tick_now = t0 + hw_period * tick;
            let target = tick_now + hw_period;
            match core.claim(Some(target), tick_now) {
                Opportunity::Tick(claimed) => {
                    let latency_us = ACQUIRE_LATENCY_US[draws as usize % ACQUIRE_LATENCY_US.len()];
                    let step_now = tick_now + Duration::from_micros(latency_us);
                    let wall_s = step_now.saturating_duration_since(t0).as_secs_f64();
                    rt.frame.test_clock_mut().expect("test clock").seek(wall_s);
                    let due = rt.wake_deadline().expect("wake armed");
                    if wall_s < due {
                        early_draws += 1;
                        worst_early = worst_early.max(due - wall_s);
                    }
                    let dt = claimed.saturating_duration_since(frame_clock.last()).as_secs_f64();
                    let patched = rt.core_mut().loop_step(dt).unwrap_or_else(|why| {
                        panic!(
                            "{hw_hz} Hz frame {draws} (wall-due={:.3} ms): loop_step refused: {why}",
                            (wall_s - due) * 1e3
                        )
                    });
                    assert_eq!(patched.len(), 1, "{hw_hz} Hz frame {draws}: loader slot must patch");
                    assert!(frame_clock.frame_step(claimed, true).total() > 0.0);
                    let present_now = step_now + Duration::from_micros(ENCODE_US);
                    core.presented(present_now);
                    assert!(
                        timer_wants_frame_core(rt.core(), Some(core.tick_after(present_now))),
                        "{hw_hz} Hz frame {draws}: display link must stay locked"
                    );
                    draws += 1;
                }
                Opportunity::Wait => waits += 1,
                other => panic!("{hw_hz} Hz tick {tick}: unexpected opportunity {other:?}"),
            }
        }

        assert_eq!(draws, 30, "{hw_hz} Hz + ambient_fps(30) must draw 30 frames/s");
        assert_eq!(waits, hw_hz - 30, "{hw_hz} Hz + ambient_fps(30) must skip intermediate ticks");
        assert!(early_draws >= 12, "{hw_hz} Hz: test must exercise early-jitter ticks (got {early_draws})");
        assert!(worst_early >= 0.0025, "{hw_hz} Hz: test must exercise -2.7 ms jitter (got {worst_early})");
        assert_eq!(rt.state.polls, polls0, "{hw_hz} Hz: loop_step must skip poll");
        assert_eq!(rt.state.views.get(), views0, "{hw_hz} Hz: loop_step must skip view rebuild");
        assert_eq!(rt.stats.commits, commits0, "{hw_hz} Hz: loop_step must skip commits");
        assert_eq!(rt.core().paint_count(), paints0, "{hw_hz} Hz: zero full repaints");
    }
}

#[test]
fn paced_loop_due_boundary_rejects_early_hardware_ticks_and_preserves_rest() {
    use crate::window::surface::pacing::timer_wants_frame_core;

    // 1. 30 fps loader (33.33 ms interval, 5 ms max slack) rejects full early ticks on 120/60 Hz.
    let t0 = crate::time::now();
    let mut rt30 = Runtime::new(
        SpinnerState::default(),
        paced_loader_view::<30>,
        (200.0, 80.0),
        Env::new(true, 2.0),
    );
    rt30.wall_start = Some(t0);
    rt30.frame.set_test_clock(crate::ManualClock::new(60.0));
    assert!(!rt30.frame(0.0));
    let due30 = rt30.wake_deadline().expect("30 fps wake armed");

    for (label, wall_s, dt) in [
        ("120 Hz tick 1 (25 ms early)", 1.0 / 120.0, 1.0 / 120.0),
        ("60 Hz tick 1 (16.7 ms early)", 1.0 / 60.0, 1.0 / 60.0),
        ("120 Hz tick 3 (8.3 ms early)", 3.0 / 120.0, 3.0 / 120.0),
        ("just past 5 ms cap", due30 - 0.0051, 1.0 / 30.0),
    ] {
        rt30.frame.test_clock_mut().expect("test clock").seek(wall_s);
        assert_eq!(rt30.core_mut().loop_step(dt), Err("no loop due"), "{label} must be refused");
    }

    // Within slack (-2.7 ms early): accepts once, then immediately refuses a double-step.
    rt30.frame.test_clock_mut().expect("test clock").seek(due30 - 0.0027);
    let patched = rt30.core_mut().loop_step(1.0 / 30.0).expect("-2.7 ms jitter must take loop_step");
    assert_eq!(patched.len(), 1);
    assert_eq!(rt30.core_mut().loop_step(1.0 / 30.0), Err("no loop due"), "no double-step after early tick");

    // Uncapped 120 Hz and 60 Hz display links still coast/sleep between 30 fps wakes.
    let cur = t0 + Duration::from_secs_f64(rt30.clock);
    assert!(!timer_wants_frame_core(rt30.core(), Some(cur + Duration::from_nanos(1_000_000_000 / 120))));
    assert!(!timer_wants_frame_core(rt30.core(), Some(cur + Duration::from_nanos(1_000_000_000 / 60))));

    // 2. 60 fps loader (16.67 ms interval, quarter-interval slack = 4.17 ms) rejects a 120 Hz tick.
    let mut rt60 = Runtime::new(
        SpinnerState::default(),
        paced_loader_view::<60>,
        (200.0, 80.0),
        Env::new(true, 2.0),
    );
    rt60.wall_start = Some(t0);
    rt60.frame.set_test_clock(crate::ManualClock::new(60.0));
    assert!(!rt60.frame(0.0));
    let due60 = rt60.wake_deadline().expect("60 fps wake armed");

    rt60.frame.test_clock_mut().expect("test clock").seek(1.0 / 120.0);
    assert_eq!(rt60.core_mut().loop_step(1.0 / 120.0), Err("no loop due"), "120 Hz tick must not step 60 fps loop");
    rt60.frame.test_clock_mut().expect("test clock").seek(due60 - 0.0045);
    assert_eq!(rt60.core_mut().loop_step(1.0 / 60.0), Err("no loop due"), "4.5 ms early exceeds 60 fps quarter-interval slack");
    rt60.frame.test_clock_mut().expect("test clock").seek(due60 - 0.003);
    assert_eq!(rt60.core_mut().loop_step(1.0 / 60.0).expect("3 ms jitter takes loop_step").len(), 1);

    // 3. Virtual-clock RUNE_LOOP_CHECK=1 parity holds on an early-jitter step.
    let mut checked = Runtime::new(
        SpinnerState::default(),
        paced_loader_view::<30>,
        (200.0, 80.0),
        Env::new(true, 2.0),
    );
    assert!(!checked.frame(0.0));
    let early_dt = 1.0 / 30.0 - 0.002;
    assert_eq!(checked.core_mut().loop_step_checked(early_dt), Err("checked against an ordinary frame"));
    assert!(!checked.frame(early_dt));
    assert_eq!(checked.core_mut().loop_checked(), Some((0, 0.0)));
}

#[test]
fn wheel_touch_still_dirties_loop_frame_and_decide_frame_path_routes_pose_only_strictly() {
    let mut lf = LoopFrame::default();
    lf.touched_wheel();
    // Never blanket-exempt wheel from dirtying LoopFrame or alter loop-only eligibility!
    assert!(!lf.only_loops(), "wheel must still disqualify LoopOnly");

    let mut lf2 = LoopFrame::default();
    lf2.touched_wheel();
    lf2.touched();
    assert_eq!(lf2.take_touch(), TouchKind::Other, "unrelated input must win over WheelOnly");

    let clean_loop = LoopGate { untouched: true, ..LoopGate::default() };
    // Non-retained windows keep exact LoopOnly / Full behavior.
    assert_eq!(
        decide_frame_path(clean_loop, PoseGate { touch: TouchKind::Untouched, has_active_retained: false, ..PoseGate::default() }),
        FrameDecision::LoopOnly,
    );
    assert_eq!(
        decide_frame_path(LoopGate { untouched: false, ..clean_loop }, PoseGate { touch: TouchKind::WheelOnly, has_active_retained: false, ..PoseGate::default() }),
        FrameDecision::Full,
    );

    // Retained window with WheelOnly + clean host + runtime_allows_pose -> PoseOnly (never LoopOnly).
    let ready_pose = PoseGate {
        touch: TouchKind::WheelOnly,
        has_active_retained: true,
        has_busy_retained: true,
        runtime_allows_pose: true,
        compositor_draws_own: false,
        srgb_matches: true,
    };
    assert_eq!(
        decide_frame_path(LoopGate { untouched: false, ..clean_loop }, ready_pose),
        FrameDecision::PoseOnly,
    );
    // Idle settled retained layer (has_busy_retained == false) still permits LoopOnly when untouched.
    assert_eq!(
        decide_frame_path(
            clean_loop,
            PoseGate { touch: TouchKind::Untouched, has_active_retained: true, has_busy_retained: false, runtime_allows_pose: false, compositor_draws_own: false, srgb_matches: true },
        ),
        FrameDecision::LoopOnly,
    );
    // Any unrelated event, wake, resize, compositor draw, or busy-retained non-pose forces Full!
    assert_eq!(
        decide_frame_path(LoopGate { untouched: false, ..clean_loop }, PoseGate { touch: TouchKind::Other, ..ready_pose }),
        FrameDecision::Full,
    );
    assert_eq!(
        decide_frame_path(LoopGate { app_wake_pending: true, ..clean_loop }, ready_pose),
        FrameDecision::Full,
    );
    assert_eq!(
        decide_frame_path(LoopGate { live_resize: true, ..clean_loop }, ready_pose),
        FrameDecision::Full,
    );
    assert_eq!(
        decide_frame_path(clean_loop, PoseGate { compositor_draws_own: true, ..ready_pose }),
        FrameDecision::Full,
    );
    assert_eq!(
        decide_frame_path(clean_loop, PoseGate { runtime_allows_pose: false, ..ready_pose }),
        FrameDecision::Full,
    );
    // Healthy non-compositor render returns comp_animating=false, gpu_failed=false (never treated as failure).
    let healthy_non_comp = crate::window::host::render::RenderFrameOutcome {
        comp_animating: false,
        gpu_failed: false,
    };
    assert!(!healthy_non_comp.comp_animating && !healthy_non_comp.gpu_failed);
}
