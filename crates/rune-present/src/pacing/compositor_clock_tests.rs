use std::time::Duration;

use rune_core::time::now as clock_now;

use super::*;

#[test]
fn rested_wake_draws_immediately_then_enters_one_per_tick_active_pacing() {
    let t0 = clock_now();
    let period = Duration::from_nanos(1_000_000_000 / 60);
    let mut pacer = CompositorPacer::new(Some(60.0));
    assert_eq!(pacer.state(), CompositorPacerState::Idle);
    assert!(pacer.defers_start(t0));

    // First input after idle draws immediately without waiting a full vblank.
    let (adm, _) = pacer.claim(10, false, t0);
    assert_eq!(adm, CompositorAdmission::RestedNow);
    assert!(adm.admitted());
    assert_eq!(pacer.state(), CompositorPacerState::Active);
    assert_eq!(
        pacer.evaluate_flip_guard(Some(10), t0),
        FlipSequentialDecision::PRESERVING
    );
    pacer.note_presented(Some(10), t0 + Duration::from_millis(2));

    // Duplicate wake in the same tick_seq returns Wait(SameTick).
    let (dup, _) = pacer.claim(10, false, t0 + Duration::from_millis(4));
    assert_eq!(dup, CompositorAdmission::Wait(CompositorSkip::SameTick));
    assert!(!dup.admitted());

    // Next compositor tick one refresh later admits cleanly and allows preserving copy-ring.
    let t1 = t0 + period;
    let (next, _) = pacer.claim(11, true, t1);
    assert_eq!(next, CompositorAdmission::Tick { tick_seq: 11 });
    assert_eq!(
        pacer.evaluate_flip_guard(Some(11), t1),
        FlipSequentialDecision::PRESERVING
    );
    pacer.note_presented(Some(11), t1 + Duration::from_millis(2));

    // After settling idle and resting >= 1.5 * period, next wake draws immediately and preserves.
    pacer.coast_immediate();
    assert_eq!(pacer.state(), CompositorPacerState::Idle);
    let t_rested = t1 + Duration::from_millis(50);
    let (rested, _) = pacer.claim(11, false, t_rested);
    assert_eq!(rested, CompositorAdmission::RestedNow);
    assert_eq!(
        pacer.evaluate_flip_guard(Some(11), t_rested),
        FlipSequentialDecision::PRESERVING
    );
}

#[test]
fn urgent_mid_vblank_present_bypasses_wait_once_and_triggers_flip_sequential_guard() {
    let t0 = clock_now();
    let period = Duration::from_nanos(1_000_000_000 / 60);
    let mut pacer = CompositorPacer::new(Some(60.0));

    let (first, _) = pacer.claim(5, false, t0);
    assert_eq!(first, CompositorAdmission::RestedNow);
    pacer.note_presented(Some(5), t0 + Duration::from_millis(1));

    // Without urgent admission, a same-tick wake waits.
    let (blocked, _) = pacer.claim(5, false, t0 + Duration::from_millis(4));
    assert_eq!(blocked, CompositorAdmission::Wait(CompositorSkip::SameTick));

    // Arming UrgentAdmission bypasses Wait once on the same tick.
    pacer.admit_once();
    assert!(pacer.is_urgent());
    let t_urgent = t0 + Duration::from_millis(5);
    let (urgent, _) = pacer.claim(5, false, t_urgent);
    assert_eq!(urgent, CompositorAdmission::UrgentNow);
    assert!(urgent.urgent_admitted());
    assert!(!pacer.is_urgent(), "urgent admission must be one-shot");

    // FlipSequentialGuard must force whole present + copy-ring reseed for same-tick present.
    let decision = pacer.evaluate_flip_guard(Some(5), t_urgent);
    assert_eq!(decision, FlipSequentialDecision::FORCE_WHOLE);
    assert!(decision.force_whole_present_and_reseed);
    assert!(!decision.allows_preserving_copy_ring());
    assert!(!decision.allows_present_rects());
    pacer.note_presented(Some(5), t_urgent + Duration::from_millis(1));

    // Unconfirmed tick within < 1.5 * period also fails closed.
    assert_eq!(
        pacer.evaluate_flip_guard(None, t_urgent + Duration::from_millis(10)),
        FlipSequentialDecision::FORCE_WHOLE
    );

    // Once a newer tick arrives past min_tick_gap, preserving copy-ring & Present1 resume.
    let t_next = t_urgent + period;
    let (paced, _) = pacer.claim(6, true, t_next);
    assert_eq!(paced, CompositorAdmission::Tick { tick_seq: 6 });
    let next_decision = pacer.evaluate_flip_guard(Some(6), t_next);
    assert_eq!(next_decision, FlipSequentialDecision::PRESERVING);
    assert!(next_decision.allows_preserving_copy_ring());
    assert!(next_decision.allows_present_rects());
}

#[test]
fn mixed_refresh_120hz_dwm_throttles_60hz_window_to_60hz_via_target_gap() {
    let t0 = clock_now();
    let dwm_120hz = Duration::from_nanos(1_000_000_000 / 120); // ~8.333 ms
    let mut pacer = CompositorPacer::new(Some(60.0));

    // Start on tick 1.
    let (first, _) = pacer.claim(1, false, t0);
    assert_eq!(first, CompositorAdmission::RestedNow);
    pacer.note_presented(Some(1), t0 + Duration::from_millis(2));

    let mut admitted_ticks = Vec::new();
    let mut skipped_target_gap = 0usize;
    for step in 1u64..=10 {
        let now = t0 + dwm_120hz.saturating_mul(step as u32);
        let tick_seq = 1 + step;
        let (adm, _) = pacer.claim(tick_seq, true, now);
        match adm {
            CompositorAdmission::Tick { tick_seq } => {
                assert_eq!(
                    pacer.evaluate_flip_guard(Some(tick_seq), now),
                    FlipSequentialDecision::PRESERVING
                );
                pacer.note_presented(Some(tick_seq), now + Duration::from_millis(1));
                admitted_ticks.push(tick_seq);
            }
            CompositorAdmission::Wait(CompositorSkip::TargetGap) => {
                skipped_target_gap += 1;
            }
            other => panic!("unexpected admission on step {step}: {other:?}"),
        }
    }

    assert_eq!(
        admitted_ticks,
        vec![3, 5, 7, 9, 11],
        "60 Hz window on 120 Hz DWM clock must skip odd ticks and pace cleanly at 60 Hz"
    );
    assert_eq!(skipped_target_gap, 5);
}

#[test]
fn mixed_refresh_144hz_dwm_throttles_60hz_window_without_overshoot() {
    let t0 = clock_now();
    let dwm_144hz = Duration::from_nanos(1_000_000_000 / 144); // ~6.944 ms
    let mut pacer = CompositorPacer::new(Some(60.0));

    let (first, _) = pacer.claim(1, false, t0);
    assert_eq!(first, CompositorAdmission::RestedNow);
    pacer.note_presented(Some(1), t0 + Duration::from_millis(1));

    // Simulate 1.0 s of 144 Hz DWM ticks (144 ticks after t0): must not overshoot 60 Hz (no 72 FPS).
    let mut admitted = 0usize;
    let mut skipped_target_gap = 0usize;
    for step in 1u64..=144 {
        let now = t0 + dwm_144hz.saturating_mul(step as u32);
        let tick_seq = 1 + step;
        let (adm, _) = pacer.claim(tick_seq, true, now);
        match adm {
            CompositorAdmission::Tick { tick_seq } => {
                assert_eq!(
                    pacer.evaluate_flip_guard(Some(tick_seq), now),
                    FlipSequentialDecision::PRESERVING
                );
                pacer.note_presented(Some(tick_seq), now + Duration::from_millis(1));
                admitted += 1;
            }
            CompositorAdmission::Wait(CompositorSkip::TargetGap) => {
                skipped_target_gap += 1;
            }
            other => panic!("unexpected admission on 144 Hz step {step}: {other:?}"),
        }
    }

    assert!(
        admitted <= 60,
        "144 Hz DWM clock on 60 Hz monitor must not exceed 60 presents/sec (got {admitted})"
    );
    assert_eq!(admitted, 60, "phase-locked pacer should track 60 Hz cleanly");
    assert_eq!(skipped_target_gap, 84);
}

#[test]
fn quiet_unchanged_display_tick_unclaims_and_stops_immediately_without_coasting() {
    let t0 = clock_now();
    let period = Duration::from_nanos(1_000_000_000 / 60);
    let mut pacer = CompositorPacer::new(Some(60.0));

    let (first, _) = pacer.claim(20, false, t0);
    assert_eq!(first, CompositorAdmission::RestedNow);
    pacer.note_presented(Some(20), t0 + Duration::from_millis(1));

    // Next DisplayTick arrives, tentatively claims tick 21, then frame turns out unchanged.
    let t1 = t0 + period;
    let (tick_adm, rollback) = pacer.claim(21, true, t1);
    assert_eq!(tick_adm, CompositorAdmission::Tick { tick_seq: 21 });

    // Roll back the tentative claim and immediately return to Idle (zero coasting ticks).
    pacer.unclaim(rollback);
    pacer.coast_immediate();
    assert_eq!(pacer.state(), CompositorPacerState::Idle);

    // Real input arriving 2 ms later in the same vblank can still claim tick 21 without waiting.
    let t_input = t1 + Duration::from_millis(2);
    let (input_adm, _) = pacer.claim(21, false, t_input);
    assert_eq!(input_adm, CompositorAdmission::Tick { tick_seq: 21 });
    assert_eq!(pacer.state(), CompositorPacerState::Active);
}

#[test]
fn consecutive_clock_timeouts_and_errors_degrade_cleanly_to_fallback_and_recover_on_reset() {
    let t0 = clock_now();
    let mut pacer = CompositorPacer::new(Some(120.0));

    let (first, _) = pacer.claim(1, false, t0);
    assert_eq!(first, CompositorAdmission::RestedNow);
    assert!(pacer.is_active());
    assert!(pacer.is_usable());

    // Two timeouts do not degrade yet, and a healthy tick clears the streak.
    assert!(!pacer.on_clock_timeout());
    assert!(!pacer.on_clock_timeout());
    assert_eq!(pacer.failure_streak(), 2);
    pacer.on_clock_tick();
    assert_eq!(pacer.failure_streak(), 0);
    assert!(pacer.is_active());

    // MAX_CONSECUTIVE_FAILURES timeouts/errors degrade cleanly into Fallback.
    assert!(!pacer.on_clock_timeout());
    assert!(!pacer.on_clock_error());
    assert!(pacer.on_clock_timeout());
    assert_eq!(pacer.state(), CompositorPacerState::Fallback);
    assert!(pacer.is_fallback());
    assert!(!pacer.is_usable());
    assert!(!pacer.is_active());

    // Subsequent claims return Wait(Fallback) and stop() preserves Fallback.
    let (fallback_adm, _) = pacer.claim(2, true, t0 + Duration::from_millis(200));
    assert_eq!(
        fallback_adm,
        CompositorAdmission::Wait(CompositorSkip::Fallback)
    );
    pacer.stop();
    assert!(pacer.is_fallback());

    // Recover / reset restores Idle so display wake or surface reattach can resume pacing.
    pacer.recover();
    assert_eq!(pacer.state(), CompositorPacerState::Idle);
    assert!(pacer.is_usable());
    assert_eq!(pacer.failure_streak(), 0);
}

#[test]
fn period_from_hz_validates_bounds_and_falls_back_to_60hz() {
    assert_eq!(period_from_hz(None), DEFAULT_FALLBACK_PERIOD);
    assert_eq!(period_from_hz(Some(0.0)), DEFAULT_FALLBACK_PERIOD);
    assert_eq!(period_from_hz(Some(-60.0)), DEFAULT_FALLBACK_PERIOD);
    assert_eq!(period_from_hz(Some(f64::NAN)), DEFAULT_FALLBACK_PERIOD);
    assert_eq!(period_from_hz(Some(f64::INFINITY)), DEFAULT_FALLBACK_PERIOD);
    assert_eq!(period_from_hz(Some(10.0)), DEFAULT_FALLBACK_PERIOD);
    assert_eq!(period_from_hz(Some(5_000.0)), DEFAULT_FALLBACK_PERIOD);

    let p120 = period_from_hz(Some(120.0));
    assert!(p120.abs_diff(Duration::from_nanos(8_333_333)) < Duration::from_micros(10));
    let p240 = period_from_hz(Some(240.0));
    assert!(p240.abs_diff(Duration::from_nanos(4_166_667)) < Duration::from_micros(10));
}

#[test]
fn tick_after_falls_back_to_now_when_period_exceeds_instant_range() {
    let t0 = clock_now();
    let mut pacer = CompositorPacer::new(Some(60.0));
    assert_eq!(pacer.tick_after(t0), t0 + pacer.period());
    pacer.period = Duration::MAX;
    assert_eq!(pacer.tick_after(t0), t0);
}
