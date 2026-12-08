//! Deterministic clock-injected unit tests for cross-platform `FrameCap` (`App::ambient_fps` and
//! `App::unfocused_fps` pacing on Windows and Linux).

use std::time::Duration;

use super::{FrameCap, FrameCapDecision, STEERED_IDLE, STEERED_RUN_GAP, STEERED_RUN_MAX, Steering};
use crate::app::ambient_period_from_fps;
use crate::time::Instant;

fn sim_continuous(
    cap: &mut FrameCap,
    start: Instant,
    total: Duration,
    timer_jitter: Duration,
    render_work: Duration,
) -> usize {
    let end = start + total;
    let mut now = start;
    let mut draws = 0;
    while now < end {
        match cap.request_at(now) {
            FrameCapDecision::Allow => {
                draws += 1;
                let submitted = now + render_work;
                cap.note_presented(now, submitted);
                now = submitted;
            }
            FrameCapDecision::Defer { until } => {
                let wake = until + timer_jitter;
                if wake >= end {
                    break;
                }
                assert!(cap.take_due(wake), "deferred redraw must be due at {wake:?}");
                now = wake;
            }
        }
    }
    draws
}

#[test]
fn default_none_zero_and_non_finite_caps_are_uncapped() {
    let t0 = crate::time::now();
    let step_240 = Duration::from_nanos(1_000_000_000 / 240);

    for (ambient, unfocused) in [
        (None, None),
        (Some(Duration::ZERO), Some(Duration::ZERO)),
        (ambient_period_from_fps(0.0), ambient_period_from_fps(0.0)),
        (ambient_period_from_fps(-30.0), ambient_period_from_fps(-0.0)),
        (ambient_period_from_fps(f32::NAN), ambient_period_from_fps(f32::INFINITY)),
        (ambient_period_from_fps(f32::NEG_INFINITY), None),
    ] {
        for focused in [true, false] {
            let mut cap = FrameCap::new(ambient, unfocused, focused);
            assert!(!cap.enabled(), "expected uncapped for ({ambient:?}, {unfocused:?})");
            assert_eq!(cap.cap_period_at(t0), None);
            for i in 0..16 {
                let now = t0 + step_240 * i;
                assert_eq!(cap.request_at(now), FrameCapDecision::Allow);
                assert_eq!(cap.deadline(now), None);
                cap.note_presented(now, now + Duration::from_micros(500));
            }
        }
    }

    // Positive finite values below 1 Hz clamp to 1.0 Hz (1 s period).
    let sub_hz = FrameCap::new(ambient_period_from_fps(0.25), None, true);
    assert!(sub_hz.enabled());
    assert_eq!(sub_hz.cap_period_at(t0), Some(Duration::from_secs(1)));
}

#[test]
fn focused_active_input_stays_uncapped_then_caps_after_idle_or_run_max() {
    let t0 = crate::time::now();
    let step_240 = Duration::from_nanos(1_000_000_000 / 240);
    let p30 = ambient_period_from_fps(30.0);
    let p10 = ambient_period_from_fps(10.0);

    // Continuous live input keeps 240 Hz completely uncapped.
    let mut active = FrameCap::new(p30, p10, true);
    for i in 0..240 {
        let now = t0 + step_240 * i;
        if i % 8 == 0 {
            assert!(!active.note_input(now));
        }
        assert_eq!(active.cap_period_at(now), None);
        assert_eq!(active.request_at(now), FrameCapDecision::Allow);
        active.note_presented(now, now + Duration::from_micros(400));
    }

    // Single input + unbroken 240 Hz run stays uncapped through STEERED_RUN_MAX (2 s), then caps.
    let mut run = FrameCap::new(p30, p10, true);
    assert!(!run.note_input(t0));
    let mut now = t0;
    while now <= t0 + STEERED_RUN_MAX {
        assert_eq!(run.request_at(now), FrameCapDecision::Allow, "must stay steered at {:?}", now - t0);
        run.note_presented(now, now + Duration::from_micros(400));
        now += step_240;
    }
    assert!(
        matches!(run.request_at(now), FrameCapDecision::Defer { .. }),
        "must engage ambient_fps past STEERED_RUN_MAX (2 s)"
    );
    assert_eq!(run.cap_period_at(now), p30);

    // Single input followed by a pause > STEERED_RUN_GAP stays steered through STEERED_IDLE (600 ms),
    // then caps at 601 ms.
    let mut gapped = FrameCap::new(p30, None, true);
    assert!(!gapped.note_input(t0));
    let after_gap = t0 + STEERED_RUN_GAP + Duration::from_millis(50);
    assert_eq!(gapped.cap_period_at(after_gap), None);
    assert_eq!(gapped.cap_period_at(t0 + STEERED_IDLE), None);
    let past_idle = t0 + STEERED_IDLE + Duration::from_millis(1);
    assert_eq!(gapped.cap_period_at(past_idle), p30);
}

#[test]
fn focused_ambient_paces_at_ambient_fps_with_phase_lock_and_no_burst() {
    let t0 = crate::time::now();
    let p60 = ambient_period_from_fps(60.0);
    let p30 = ambient_period_from_fps(30.0);
    let p15 = ambient_period_from_fps(15.0);

    // 60 Hz ambient with 0.3 ms OS timer wake jitter hits exact 60 frames in 1 second.
    let mut cap60 = FrameCap::new(p60, p15, true);
    let draws60 = sim_continuous(
        &mut cap60,
        t0,
        Duration::from_secs(1),
        Duration::from_micros(300),
        Duration::from_millis(1),
    );
    assert_eq!(draws60, 60, "ambient_fps(60.0) should pace at 60 Hz with phase lock");

    // Focused window with both ambient_fps(30) and unfocused_fps(15) uses ambient_fps(30).
    let mut cap30 = FrameCap::new(p30, p15, true);
    assert_eq!(cap30.cap_period_at(t0), p30);
    let draws30 = sim_continuous(
        &mut cap30,
        t0,
        Duration::from_secs(1),
        Duration::from_micros(300),
        Duration::from_millis(1),
    );
    assert_eq!(draws30, 30, "focused window must use ambient_fps(30.0), not unfocused_fps(15.0)");

    // Only unfocused_fps configured: focused ambient stays uncapped.
    let mut only_unfocused = FrameCap::new(None, p15, true);
    assert_eq!(only_unfocused.cap_period_at(t0), None);
    assert_eq!(only_unfocused.request_at(t0), FrameCapDecision::Allow);
    only_unfocused.note_presented(t0, t0 + Duration::from_millis(1));
    assert_eq!(only_unfocused.request_at(t0 + Duration::from_millis(4)), FrameCapDecision::Allow);

    // Slow frame exceeding `target + period / 4` resets anchor to `frame_start` (no catch-up burst).
    let mut stalled = FrameCap::new(p30, None, true);
    let Some(period) = p30 else { panic!("expected 30 Hz period") };
    assert_eq!(stalled.request_at(t0), FrameCapDecision::Allow);
    stalled.note_presented(t0, t0 + Duration::from_millis(1));
    let late = t0 + period + period / 2;
    assert_eq!(stalled.request_at(late), FrameCapDecision::Allow);
    stalled.note_presented(late, late + Duration::from_millis(1));
    assert_eq!(
        stalled.request_at(late + Duration::from_millis(2)),
        FrameCapDecision::Defer { until: late + period }
    );
}

#[test]
fn unfocused_paces_and_composes_monotonically_and_drops_steering_on_blur() {
    let t0 = crate::time::now();
    let p60 = ambient_period_from_fps(60.0);
    let p30 = ambient_period_from_fps(30.0);
    let p20 = ambient_period_from_fps(20.0);
    let p15 = ambient_period_from_fps(15.0);

    // ambient 60 + unfocused 30 -> 30 Hz when unfocused.
    let mut cap = FrameCap::new(p60, p30, false);
    assert_eq!(cap.cap_period_at(t0), p30);
    assert_eq!(
        sim_continuous(&mut cap, t0, Duration::from_secs(1), Duration::from_micros(200), Duration::from_millis(1)),
        30
    );

    // ambient 20 + unfocused 30 -> lower ambient_fps (20 Hz) wins when unfocused.
    let lower_ambient = FrameCap::new(p20, p30, false);
    assert_eq!(lower_ambient.cap_period_at(t0), p20);

    // ambient 30 + unfocused None -> ambient 30 Hz still applies when unfocused.
    let ambient_only = FrameCap::new(p30, None, false);
    assert_eq!(ambient_only.cap_period_at(t0), p30);

    // ambient None + unfocused 15 -> 15 Hz when unfocused.
    let unfocused_only = FrameCap::new(None, p15, false);
    assert_eq!(unfocused_only.cap_period_at(t0), p15);

    // Losing focus while actively steered drops Steering to Ambient immediately.
    let mut blur = FrameCap::new(p60, p30, true);
    assert!(!blur.note_input(t0));
    assert_eq!(blur.request_at(t0), FrameCapDecision::Allow);
    blur.note_presented(t0, t0 + Duration::from_millis(1));
    assert!(blur.steering().is_steered(t0 + Duration::from_millis(5)));
    assert!(!blur.set_focused(false));
    assert!(!blur.focused());
    assert_eq!(blur.steering(), Steering::Ambient);
    assert_eq!(
        blur.request_at(t0 + Duration::from_millis(5)),
        FrameCapDecision::Defer { until: t0 + p30.unwrap_or_else(|| unreachable!()) }
    );
}

#[test]
fn user_input_wakes_deferred_redraw_immediately_focused_and_unfocused() {
    let t0 = crate::time::now();
    let Some(p10) = ambient_period_from_fps(10.0) else { panic!("expected 10 Hz period") };
    let Some(p1) = ambient_period_from_fps(1.0) else { panic!("expected 1 Hz period") };

    // Focused ambient deferral released immediately on input (also covers request-before-note_input
    // ordering used by `on_cursor_moved`).
    let mut focused = FrameCap::new(Some(p10), Some(p1), true);
    assert_eq!(focused.request_at(t0), FrameCapDecision::Allow);
    focused.note_presented(t0, t0 + Duration::from_millis(1));
    assert_eq!(
        focused.request_at(t0 + Duration::from_millis(5)),
        FrameCapDecision::Defer { until: t0 + p10 }
    );
    assert!(focused.deferred());
    assert_eq!(focused.deadline(t0 + Duration::from_millis(5)), Some(t0 + p10));

    let wake_at = t0 + Duration::from_millis(6);
    assert!(focused.note_input(wake_at), "input must wake deferred redraw immediately");
    assert!(!focused.deferred());
    assert_eq!(focused.deadline(wake_at), None);
    assert_eq!(focused.request_at(wake_at), FrameCapDecision::Allow);

    // Unfocused window deferral (1 Hz) released immediately by wheel/pointer over inactive window.
    let mut unfocused = FrameCap::new(Some(p10), Some(p1), false);
    assert_eq!(unfocused.request_at(t0), FrameCapDecision::Allow);
    unfocused.note_presented(t0, t0 + Duration::from_millis(1));
    assert_eq!(
        unfocused.request_at(t0 + Duration::from_millis(10)),
        FrameCapDecision::Defer { until: t0 + p1 }
    );
    let scroll_at = t0 + Duration::from_millis(12);
    assert!(unfocused.note_input(scroll_at));
    assert_eq!(unfocused.request_at(scroll_at), FrameCapDecision::Allow);
    unfocused.note_presented(scroll_at, scroll_at + Duration::from_millis(1));
    assert_eq!(
        unfocused.request_at(scroll_at + Duration::from_millis(4)),
        FrameCapDecision::Allow,
        "continued scroll stays uncapped while steered"
    );
}

#[test]
fn focus_gain_wakes_deferred_redraw_immediately_then_resumes_ambient_cap() {
    let t0 = crate::time::now();
    let Some(p60) = ambient_period_from_fps(60.0) else { panic!("expected 60 Hz period") };
    let Some(p1) = ambient_period_from_fps(1.0) else { panic!("expected 1 Hz period") };

    // Unfocused with ambient 60 Hz + unfocused 1 Hz: focus gain at +5 ms flushes immediately even
    // before p60 (16.67 ms) elapses, without entering Steered, so the next frame paces at 60 Hz.
    let mut cap = FrameCap::new(Some(p60), Some(p1), false);
    assert_eq!(cap.request_at(t0), FrameCapDecision::Allow);
    cap.note_presented(t0, t0 + Duration::from_millis(1));
    assert_eq!(
        cap.request_at(t0 + Duration::from_millis(4)),
        FrameCapDecision::Defer { until: t0 + p1 }
    );
    let focus_at = t0 + Duration::from_millis(5);
    assert!(cap.set_focused(true), "focus gain must wake deferred redraw immediately");
    assert!(cap.focused());
    assert_eq!(cap.steering(), Steering::Ambient);
    assert_eq!(cap.request_at(focus_at), FrameCapDecision::Allow);
    cap.note_presented(focus_at, focus_at + Duration::from_millis(1));
    assert_eq!(
        cap.request_at(focus_at + Duration::from_millis(4)),
        FrameCapDecision::Defer { until: focus_at + p60 }
    );

    // Duplicate `set_focused(true)` while already focused must not bypass `ambient_fps`.
    assert!(!cap.set_focused(true));
    assert!(cap.deferred());
    assert_eq!(
        cap.request_at(focus_at + Duration::from_millis(6)),
        FrameCapDecision::Defer { until: focus_at + p60 }
    );

    // Unfocused with only unfocused_fps(1.0): focus gain wakes immediately and stays uncapped.
    let mut unfocused_only = FrameCap::new(None, Some(p1), false);
    assert_eq!(unfocused_only.request_at(t0), FrameCapDecision::Allow);
    unfocused_only.note_presented(t0, t0 + Duration::from_millis(1));
    assert_eq!(
        unfocused_only.request_at(t0 + Duration::from_millis(10)),
        FrameCapDecision::Defer { until: t0 + p1 }
    );
    assert!(unfocused_only.set_focused(true));
    assert_eq!(unfocused_only.request_at(t0 + Duration::from_millis(11)), FrameCapDecision::Allow);
    unfocused_only.note_presented(t0 + Duration::from_millis(11), t0 + Duration::from_millis(12));
    assert_eq!(unfocused_only.request_at(t0 + Duration::from_millis(15)), FrameCapDecision::Allow);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gate_redraw_handles_continuous_animation_streaming_duplicate_asks_and_starve() {
    use super::gate_redraw;
    use crate::window::surface::redraw::{Redraw, RedrawEffect, RedrawEvent, STARVE};

    let t0 = crate::time::now();
    let Some(p30) = ambient_period_from_fps(30.0) else { panic!("expected 30 Hz period") };
    let mut cap = FrameCap::new(Some(p30), None, true);

    // Continuous animation: ask inside paint -> Wants -> TurnEnds defers to Idle so STARVE cannot fire.
    let (r, e) = gate_redraw(Redraw::Idle, RedrawEvent::Ask(t0), &mut cap);
    assert_eq!((r, e), (Redraw::Asked { at: t0 }, RedrawEffect::Request));
    let r = Redraw::Painting;
    cap.note_presented(t0, t0 + Duration::from_millis(1));
    let (r, e) = gate_redraw(r, RedrawEvent::Ask(t0 + Duration::from_millis(1)), &mut cap);
    assert_eq!((r, e), (Redraw::PaintingAgain, RedrawEffect::None));
    let (r, e) = gate_redraw(
        Redraw::Wants,
        RedrawEvent::TurnEnds { now: t0 + Duration::from_millis(2), paints: true },
        &mut cap,
    );
    assert_eq!((r, e), (Redraw::Idle, RedrawEffect::None));
    assert!(cap.deferred());

    // Even after STARVE (16 ms < 33.3 ms), the deferred frame stays Idle and never triggers PaintNow.
    let at_starve = t0 + STARVE + Duration::from_millis(2);
    let (r, e) = gate_redraw(r, RedrawEvent::TurnEnds { now: at_starve, paints: true }, &mut cap);
    assert_eq!((r, e), (Redraw::Idle, RedrawEffect::None));

    // Streaming `WakeEvent::App` asks coalesce without hitting the OS until due.
    for ms in [5, 10, 20, 30] {
        let (next, eff) = gate_redraw(Redraw::Idle, RedrawEvent::Ask(t0 + Duration::from_millis(ms)), &mut cap);
        assert_eq!((next, eff), (Redraw::Idle, RedrawEffect::None));
    }

    // Overdue deferred frame reports `Some(now)` so `WaitUntil` never sleeps indefinitely.
    let due = t0 + p30;
    let overdue = due + Duration::from_millis(5);
    assert_eq!(cap.deadline(overdue), Some(overdue));
    assert!(cap.take_due(due));
    let (r, e) = gate_redraw(Redraw::Idle, RedrawEvent::Ask(due), &mut cap);
    assert_eq!((r, e), (Redraw::Asked { at: due }, RedrawEffect::Request));

    // Duplicate ask while already `Asked` passes through untouched.
    let (r, e) = gate_redraw(r, RedrawEvent::Ask(due + Duration::from_millis(1)), &mut cap);
    assert_eq!((r, e), (Redraw::Asked { at: due }, RedrawEffect::Request));

    // Once admitted (`Asked`), Windows STARVE paint fairness still triggers `PaintNow`.
    let (r, e) = gate_redraw(
        r,
        RedrawEvent::TurnEnds { now: due + STARVE, paints: true },
        &mut cap,
    );
    assert_eq!((r, e), (Redraw::Painting, RedrawEffect::PaintNow));

    // An OS-initiated paint while deferred clears the pending deferral.
    cap.note_presented(due, due + Duration::from_millis(1));
    let _ = gate_redraw(Redraw::Idle, RedrawEvent::Ask(due + Duration::from_millis(5)), &mut cap);
    assert!(cap.deferred());
    cap.note_presented(due + Duration::from_millis(8), due + Duration::from_millis(9));
    assert!(!cap.deferred());
}

#[test]
fn urgent_reset_clear_and_runtime_deadline_clamping() {
    let t0 = crate::time::now();
    let Some(p30) = ambient_period_from_fps(30.0) else { panic!("expected 30 Hz period") };
    let Some(p1) = ambient_period_from_fps(1.0) else { panic!("expected 1 Hz period") };
    let sub_frame = Duration::from_nanos(1_000_000_000 / 60);

    let mut cap = FrameCap::new(Some(p30), Some(p1), false);
    assert_eq!(cap.request_at(t0), FrameCapDecision::Allow);
    cap.note_presented(t0, t0 + Duration::from_millis(1));

    let now = t0 + Duration::from_millis(2);
    // Per-frame poll (`wake_after(ZERO)`) clamps up to `t0 + p1`.
    assert_eq!(
        cap.clamp_runtime_deadline(now, Some((Some(t0), t0)), Some(t0 + Duration::from_millis(8)), None, sub_frame),
        Some(t0 + p1)
    );
    // Visual motion loop (60 Hz) clamps up to `t0 + p1`.
    assert_eq!(
        cap.clamp_runtime_deadline(now, None, None, Some(t0 + sub_frame), sub_frame),
        Some(t0 + p1)
    );
    // Slow non-frame app timer (200 ms) is NOT clamped while no redraw is deferred.
    let slow = t0 + Duration::from_millis(200);
    assert_eq!(
        cap.clamp_runtime_deadline(now, Some((Some(t0), slow)), Some(slow), None, sub_frame),
        Some(slow)
    );
    // Once a redraw IS deferred, slow timers clamp to avoid spurious wake/stall churn.
    assert_eq!(cap.request_at(now), FrameCapDecision::Defer { until: t0 + p1 });
    assert_eq!(
        cap.clamp_runtime_deadline(now, Some((Some(t0), slow)), Some(slow), None, sub_frame),
        Some(t0 + p1)
    );

    // `clear_deferred` drops deferral while keeping `last_frame`.
    cap.clear_deferred();
    assert!(!cap.deferred());
    assert_eq!(cap.request_at(t0 + Duration::from_millis(5)), FrameCapDecision::Defer { until: t0 + p1 });

    // `admit_once` releases one deferred redraw and resumes capping afterwards.
    assert!(cap.admit_once());
    assert_eq!(cap.request_at(t0 + Duration::from_millis(6)), FrameCapDecision::Allow);
    cap.note_presented(t0 + Duration::from_millis(6), t0 + Duration::from_millis(7));
    assert_eq!(
        cap.request_at(t0 + Duration::from_millis(10)),
        FrameCapDecision::Defer { until: t0 + Duration::from_millis(6) + p1 }
    );

    // `reset_timing` (hide/uncover) allows immediate draw while keeping config and focus.
    cap.reset_timing();
    assert!(!cap.deferred());
    assert!(!cap.focused());
    assert!(cap.enabled());
    assert_eq!(cap.request_at(t0 + Duration::from_millis(12)), FrameCapDecision::Allow);
}
