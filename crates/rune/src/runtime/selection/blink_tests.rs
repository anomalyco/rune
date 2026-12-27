use super::*;
use crate::platform::caret_blink::CaretBlinkTiming;

fn fp(node: u64, focus: usize, text_len: usize) -> CaretFingerprint {
    CaretFingerprint {
        node: NodeId(node),
        anchor: focus,
        focus,
        upstream: false,
        text_len,
        around_hash: 0,
        extra_hash: 0,
    }
}

#[test]
fn blink_cycle_alternates_visible_and_hidden_and_rests_after_idle_timeout() {
    let mut blink = CaretBlink::default();
    let target = fp(1, 0, 5);
    let mode = BlinkMode::Hard(CaretBlinkTiming { on: 0.5, off: 0.5 });

    // t = 0.0: starts visible and arms wake at on_period.
    let eff = blink.step(BlinkEvent::Observe { target, mode, now: 0.0 });
    assert!(blink.is_visible());
    assert_eq!(blink.alpha(), 1.0);
    assert!(!blink.is_pulsing());
    assert_eq!(eff, Effects::one(BlinkEffect::WakeAt(0.5)));

    // Mid-on phase: stays visible, same wake deadline and same attempt.
    let a0 = blink.due().unwrap().0;
    let eff = blink.step(BlinkEvent::Observe { target, mode, now: 0.25 });
    assert!(blink.is_visible());
    assert_eq!(eff, Effects::one(BlinkEffect::WakeAt(0.5)));
    assert_eq!(blink.due().unwrap().0, a0);

    // t = 0.5: toggles hidden and arms wake at on + off.
    let eff = blink.step(BlinkEvent::Observe { target, mode, now: 0.5 });
    assert!(!blink.is_visible());
    assert_eq!(blink.alpha(), 0.0);
    assert_eq!(eff, Effects::one(BlinkEffect::WakeAt(1.0)));

    // t = 1.0: toggles visible again.
    let eff = blink.step(BlinkEvent::Observe { target, mode, now: 1.0 });
    assert!(blink.is_visible());
    assert_eq!(blink.alpha(), 1.0);
    assert_eq!(eff, Effects::one(BlinkEffect::WakeAt(1.5)));

    // Just before idle cutoff: hidden, wake capped at IDLE_TIMEOUT_SECS (10 s on Linux, 60 s elsewhere).
    let cutoff = IDLE_TIMEOUT_SECS;
    let eff = blink.step(BlinkEvent::Observe { target, mode, now: cutoff - 0.5 });
    assert!(!blink.is_visible());
    assert_eq!(eff, Effects::one(BlinkEffect::WakeAt(cutoff)));

    // At idle cutoff: rests solid with ZERO wakes.
    let eff = blink.step(BlinkEvent::Observe { target, mode, now: cutoff });
    assert!(blink.is_visible());
    assert_eq!(blink.alpha(), 1.0);
    assert_eq!(eff, Effects::none());
    assert_eq!(blink.due(), None);
    assert!(matches!(blink.state(), BlinkState::Resting { .. }));

    // Staying idle past 60 s keeps resting solid with zero wakes.
    let eff = blink.step(BlinkEvent::Observe { target, mode, now: 120.0 });
    assert!(blink.is_visible());
    assert_eq!(eff, Effects::none());
}

#[test]
fn asymmetric_timing_uses_distinct_on_and_off_periods() {
    let mut blink = CaretBlink::default();
    let target = fp(2, 3, 10);
    let mode = BlinkMode::Hard(CaretBlinkTiming { on: 0.6, off: 0.4 });

    let eff = blink.step(BlinkEvent::Observe { target, mode, now: 1.0 });
    assert!(blink.is_visible());
    assert_eq!(eff, Effects::one(BlinkEffect::WakeAt(1.6)));

    let eff = blink.step(BlinkEvent::Observe { target, mode, now: 1.6 });
    assert!(!blink.is_visible());
    assert_eq!(eff, Effects::one(BlinkEffect::WakeAt(2.0)));

    let eff = blink.step(BlinkEvent::Observe { target, mode, now: 2.0 });
    assert!(blink.is_visible());
    assert_eq!(eff, Effects::one(BlinkEffect::WakeAt(2.6)));
}

#[test]
fn activity_and_fingerprint_changes_reset_hidden_or_resting_caret_to_full_on_period() {
    let mut blink = CaretBlink::default();
    let target = fp(1, 0, 5);
    let mode = BlinkMode::Hard(CaretBlinkTiming { on: 0.53, off: 0.53 });

    assert!(matches!(blink.step(BlinkEvent::Observe { target, mode, now: 0.0 }), Effects::One(_)));
    assert!(matches!(blink.step(BlinkEvent::Observe { target, mode, now: 0.53 }), Effects::One(_)));
    assert!(!blink.is_visible());

    // Explicit activity while hidden resets to visible for a full on period.
    blink.activity();
    let eff = blink.step(BlinkEvent::Observe { target, mode, now: 0.7 });
    assert!(blink.is_visible());
    let wake = match eff { Effects::One(BlinkEffect::WakeAt(d)) => d, _ => panic!("expected wake") };
    assert!((wake - 1.23).abs() < 1e-9);

    // Move caret while hidden: fingerprint change resets cycle automatically.
    assert!(matches!(blink.step(BlinkEvent::Observe { target, mode, now: 1.23 }), Effects::One(_)));
    assert!(!blink.is_visible());
    let moved = fp(1, 1, 5);
    let eff = blink.step(BlinkEvent::Observe { target: moved, mode, now: 1.4 });
    assert!(blink.is_visible());
    let wake = match eff { Effects::One(BlinkEffect::WakeAt(d)) => d, _ => panic!("expected wake") };
    assert!((wake - 1.93).abs() < 1e-9);

    // Reach resting, then edit: restarts blinking from visible.
    assert_eq!(blink.step(BlinkEvent::Observe { target: moved, mode, now: 65.0 }), Effects::none());
    assert!(matches!(blink.state(), BlinkState::Resting { .. }));
    let edited = fp(1, 2, 6);
    let eff = blink.step(BlinkEvent::Observe { target: edited, mode, now: 66.0 });
    assert!(blink.is_visible());
    let wake = match eff { Effects::One(BlinkEffect::WakeAt(d)) => d, _ => panic!("expected wake") };
    assert!((wake - 66.53).abs() < 1e-9);
}

#[test]
fn stale_tick_attempt_is_ignored() {
    let mut blink = CaretBlink::default();
    let target = fp(1, 0, 5);
    let timing = CaretBlinkTiming::DEFAULT;
    let mode = BlinkMode::Hard(timing);

    assert!(matches!(blink.step(BlinkEvent::Observe { target, mode, now: 0.0 }), Effects::One(_)));
    let old_attempt = blink.due().unwrap().0;

    // Activity resets and starts a fresh attempt at t = 0.3 (due 0.8).
    blink.activity();
    assert!(matches!(blink.step(BlinkEvent::Observe { target, mode, now: 0.3 }), Effects::One(_)));
    assert!(blink.is_visible());

    // Old attempt arriving at t = 0.5 must change nothing.
    let eff = blink.step(BlinkEvent::Tick { attempt: old_attempt, now: 0.5, timing });
    assert_eq!(eff, Effects::none());
    assert!(blink.is_visible());
    assert_eq!(blink.due().unwrap().1, 0.8);
}

#[test]
fn deactivate_clears_state_and_returns_solid_with_zero_wakes() {
    let mut blink = CaretBlink::default();
    let target = fp(1, 0, 5);
    let mode = BlinkMode::Hard(CaretBlinkTiming::DEFAULT);

    assert!(matches!(blink.step(BlinkEvent::Observe { target, mode, now: 0.0 }), Effects::One(_)));
    assert!(matches!(blink.step(BlinkEvent::Observe { target, mode, now: 0.5 }), Effects::One(_)));
    assert!(!blink.is_visible());

    let eff = blink.step(BlinkEvent::Deactivate);
    assert_eq!(eff, Effects::none());
    assert!(blink.is_visible());
    assert_eq!(blink.alpha(), 1.0);
    assert!(!blink.is_pulsing());
    assert_eq!(blink.due(), None);
    assert_eq!(blink.state(), BlinkState::Inactive);
}

#[test]
fn pulse_mode_follows_cosine_curve_resets_on_activity_and_rests_at_idle_cutoff() {
    let mut blink = CaretBlink::default();
    let target = fp(7, 2, 12);
    let mode = BlinkMode::Pulse { period: 1.0 };
    let mid = 0.5 * (1.0 + PULSE_MIN_ALPHA);

    assert_eq!(blink.step(BlinkEvent::Observe { target, mode, now: 10.0 }), Effects::none());
    assert!(blink.is_pulsing());
    assert!(blink.is_target_node(NodeId(7)));
    assert_eq!(blink.due(), None);
    assert!((blink.alpha() - 1.0).abs() < 1e-6);

    assert_eq!(blink.step(BlinkEvent::Observe { target, mode, now: 10.25 }), Effects::none());
    assert!((blink.alpha() - mid).abs() < 1e-5);

    assert_eq!(blink.step(BlinkEvent::Observe { target, mode, now: 10.5 }), Effects::none());
    assert!((blink.alpha() - PULSE_MIN_ALPHA).abs() < 1e-5);

    assert_eq!(blink.step(BlinkEvent::Observe { target, mode, now: 10.75 }), Effects::none());
    assert!((blink.alpha() - mid).abs() < 1e-5);

    assert_eq!(blink.step(BlinkEvent::Observe { target, mode, now: 11.0 }), Effects::none());
    assert!((blink.alpha() - 1.0).abs() < 1e-5);

    // Activity at trough snaps right back to 1.0.
    assert_eq!(blink.step(BlinkEvent::Observe { target, mode, now: 11.5 }), Effects::none());
    assert!((blink.alpha() - PULSE_MIN_ALPHA).abs() < 1e-5);
    blink.activity();
    assert_eq!(blink.step(BlinkEvent::Observe { target, mode, now: 11.5 }), Effects::none());
    assert!((blink.alpha() - 1.0).abs() < 1e-6);

    // Period change restarts at full opacity.
    assert_eq!(blink.step(BlinkEvent::Observe { target, mode, now: 12.0 }), Effects::none());
    assert!((blink.alpha() - PULSE_MIN_ALPHA).abs() < 1e-5);
    let faster = BlinkMode::Pulse { period: 0.5 };
    assert_eq!(blink.step(BlinkEvent::Observe { target, mode: faster, now: 12.0 }), Effects::none());
    assert!((blink.alpha() - 1.0).abs() < 1e-6);

    // Switching from pulse to hard blink arms a discrete wake and stops pulsing.
    let hard = BlinkMode::Hard(CaretBlinkTiming { on: 0.5, off: 0.5 });
    let eff = blink.step(BlinkEvent::Observe { target, mode: hard, now: 12.1 });
    assert!(!blink.is_pulsing());
    assert_eq!(eff, Effects::one(BlinkEffect::WakeAt(12.6)));

    // Returning to pulse and idling 60 s rests solid with zero pulsing.
    assert_eq!(blink.step(BlinkEvent::Observe { target, mode, now: 20.0 }), Effects::none());
    assert!(blink.is_pulsing());
    assert_eq!(blink.step(BlinkEvent::Observe { target, mode, now: 80.0 }), Effects::none());
    assert!(!blink.is_pulsing());
    assert_eq!(blink.alpha(), 1.0);
    assert!(matches!(blink.state(), BlinkState::Resting { .. }));

    // Invalid/non-positive pulse periods deactivate cleanly.
    assert_eq!(blink.step(BlinkEvent::Observe { target, mode: BlinkMode::Pulse { period: 0.0 }, now: 81.0 }), Effects::none());
    assert_eq!(blink.state(), BlinkState::Inactive);
    assert_eq!(blink.alpha(), 1.0);
    assert_eq!(pulse_alpha(f64::NAN, 1.0), 1.0);
    assert_eq!(pulse_alpha(0.5, 0.0), 1.0);
    assert_eq!(pulse_alpha(0.5, f64::INFINITY), 1.0);
}

#[test]
fn hard_state_and_peek_hard_step_track_visible_hidden_resting_and_reject_mismatches() {
    let mut blink = CaretBlink::default();
    let target = fp(9, 4, 12);
    let other = fp(9, 5, 12);
    let timing = CaretBlinkTiming { on: 0.5, off: 0.5 };
    let mode = BlinkMode::Hard(timing);

    assert_eq!(blink.hard_state(), None);
    assert_eq!(blink.peek_hard_step(target, 0.0, timing, 0.0), None);

    let _ = blink.step(BlinkEvent::Observe { target, mode, now: 1.0 });
    assert_eq!(blink.hard_state(), Some((target, 1.0)));
    assert_eq!(blink.peek_hard_step(target, 1.0, timing, 1.25), Some((1.0, Some(1.5))));
    assert_eq!(blink.peek_hard_step(target, 1.0, timing, 1.5), Some((0.0, Some(2.0))));
    assert_eq!(blink.peek_hard_step(target, 1.0, timing, 2.0), Some((1.0, Some(2.5))));
    assert_eq!(blink.peek_hard_step(target, 1.0, timing, 61.0), Some((1.0, None)));

    // Mismatched target, started, backwards clock, or invalid timing fail closed.
    assert_eq!(blink.peek_hard_step(other, 1.0, timing, 1.5), None);
    assert_eq!(blink.peek_hard_step(target, 1.1, timing, 1.5), None);
    assert_eq!(blink.peek_hard_step(target, 1.0, timing, 0.5), None);
    assert_eq!(
        blink.peek_hard_step(target, 1.0, CaretBlinkTiming { on: 0.0, off: 0.5 }, 1.5),
        None
    );

    // Tick into Resting: hard_state becomes None while peek_hard_step still resolves Resting >= cutoff.
    let cutoff = IDLE_TIMEOUT_SECS;
    let (attempt, _) = blink.due().unwrap();
    let _ = blink.step(BlinkEvent::Tick { attempt, now: 1.0 + cutoff, timing });
    assert_eq!(blink.hard_state(), None);
    assert!(matches!(blink.state(), BlinkState::Resting { .. }));
    assert_eq!(blink.peek_hard_step(target, 1.0, timing, 1.0 + cutoff), Some((1.0, None)));
    assert_eq!(blink.peek_hard_step(target, 1.0, timing, cutoff), None);

    // Activity resets cleanly and fails closed.
    blink.activity();
    assert_eq!(blink.peek_hard_step(target, 1.0, timing, 1.0 + cutoff), None);
}

#[test]
fn custom_idle_timeout_supports_zero_short_and_infinite() {
    use rune_core::runtime_pods::caret_blink::duration_to_timeout_secs;
    use std::time::Duration;

    let _: fn(Duration) = crate::set_caret_blink_timeout;
    assert_eq!(duration_to_timeout_secs(Duration::ZERO), 0.0);
    assert_eq!(duration_to_timeout_secs(Duration::from_secs(10)), 10.0);
    assert!(duration_to_timeout_secs(Duration::MAX).is_infinite());

    let target = fp(3, 0, 4);
    let hard = BlinkMode::Hard(CaretBlinkTiming { on: 0.5, off: 0.5 });

    // Zero timeout rests immediately with zero wakes for both hard blink and pulse.
    let mut blink = CaretBlink::default();
    assert_eq!(blink.step_with_timeout(BlinkEvent::Observe { target, mode: hard, now: 0.0 }, 0.0), Effects::none());
    assert!(matches!(blink.state(), BlinkState::Resting { .. }));
    assert_eq!(blink.due(), None);

    let mut pulse = CaretBlink::default();
    assert_eq!(pulse.step_with_timeout(BlinkEvent::Observe { target, mode: BlinkMode::Pulse { period: 1.0 }, now: 0.0 }, 0.0), Effects::none());
    assert!(matches!(pulse.state(), BlinkState::Resting { .. }));

    // Custom 10 s timeout caps the last wake and rests at 10.0.
    let mut ten = CaretBlink::default();
    assert_eq!(ten.step_with_timeout(BlinkEvent::Observe { target, mode: hard, now: 0.0 }, 10.0), Effects::one(BlinkEffect::WakeAt(0.5)));
    assert_eq!(ten.step_with_timeout(BlinkEvent::Observe { target, mode: hard, now: 9.5 }, 10.0), Effects::one(BlinkEffect::WakeAt(10.0)));
    assert_eq!(ten.step_with_timeout(BlinkEvent::Observe { target, mode: hard, now: 10.0 }, 10.0), Effects::none());
    assert!(matches!(ten.state(), BlinkState::Resting { .. }));

    // Infinite timeout keeps blinking past 1,000 s.
    let mut forever = CaretBlink::default();
    assert_eq!(forever.step_with_timeout(BlinkEvent::Observe { target, mode: hard, now: 0.0 }, f64::INFINITY), Effects::one(BlinkEffect::WakeAt(0.5)));
    assert_eq!(forever.step_with_timeout(BlinkEvent::Observe { target, mode: hard, now: 1000.5 }, f64::INFINITY), Effects::one(BlinkEffect::WakeAt(1001.0)));
    assert!(!forever.is_visible());
}
