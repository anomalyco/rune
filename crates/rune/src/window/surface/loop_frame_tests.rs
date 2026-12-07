use std::time::Duration;

use super::{LoopFrame, LoopGate};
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
