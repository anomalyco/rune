//! Deterministic tests for `ca_actual_interval_ns`, pause-bracketed `CaLinkState::plan_range_update`,
//! and the closed-loop [`ProMotionWatchdog`] state machine.

use std::time::Duration;

use super::{
    CaLinkState, FrameRateRange, ProMotionWatchdog, WATCHDOG_COOLDOWNS, WATCHDOG_WEDGED_TICKS,
    ca_actual_interval_ns, ca_period_ns,
};

fn r120() -> FrameRateRange {
    FrameRateRange { minimum: 80.0, maximum: 120.0, preferred: 120.0 }
}

#[test]
fn ca_actual_interval_ns_measures_delivered_cadence_while_ca_period_stays_on_duration() {
    let p120 = 1.0 / 120.0;
    let p60 = 1.0 / 60.0;
    let p40 = 1.0 / 40.0;

    // Wedged 120 Hz link: `duration` stays 8.33 ms while `targetTimestamp - timestamp` stretches
    // to 16.67 ms (60 Hz) or 25.00 ms (40 Hz).
    let hw_ns = ca_period_ns(100.0, 100.0 + p60, p120).expect("hw period anchored to duration");
    assert!((1.0 / Duration::from_nanos(hw_ns).as_secs_f64() - 120.0).abs() < 0.01);

    let actual_60 = ca_actual_interval_ns(100.0, 100.0 + p60).expect("60 Hz actual interval");
    assert!((1.0 / Duration::from_nanos(actual_60).as_secs_f64() - 60.0).abs() < 0.01);

    let actual_40 = ca_actual_interval_ns(100.0, 100.0 + p40).expect("40 Hz actual interval");
    assert!((1.0 / Duration::from_nanos(actual_40).as_secs_f64() - 40.0).abs() < 0.01);

    let actual_120 = ca_actual_interval_ns(100.0, 100.0 + p120).expect("120 Hz actual interval");
    assert!((1.0 / Duration::from_nanos(actual_120).as_secs_f64() - 120.0).abs() < 0.01);

    // Exact 1.0 s upper bound is accepted; > 1.0 s, zero, negative, non-finite, and zero timestamp
    // are rejected.
    assert_eq!(ca_actual_interval_ns(10.0, 11.0), Some(1_000_000_000));
    assert_eq!(ca_actual_interval_ns(10.0, 11.001), None);
    assert_eq!(ca_actual_interval_ns(10.0, 10.0), None);
    assert_eq!(ca_actual_interval_ns(10.0, 9.5), None);
    assert_eq!(ca_actual_interval_ns(0.0, p60), None);
    assert_eq!(ca_actual_interval_ns(-1.0, p60), None);
    assert_eq!(ca_actual_interval_ns(f64::NAN, 10.0 + p60), None);
    assert_eq!(ca_actual_interval_ns(10.0, f64::INFINITY), None);
}

#[test]
fn ca_link_state_plan_range_update_brackets_only_live_mutations() {
    let hi = r120();
    let r144 = FrameRateRange { minimum: 80.0, maximum: 144.0, preferred: 144.0 };
    let mut state = CaLinkState::new(true);

    // While paused, range updates do NOT require a pause/unpause bracket.
    assert_eq!(state.plan_range_update(Some(hi)), Some((hi, false)));
    assert_eq!(state.plan_range_update(Some(hi)), None);

    // Unpause: live mutations MUST pause-bracket (`pause_bracket == true`) and keep `paused == false`.
    assert!(state.set_paused(false));
    assert_eq!(state.plan_range_update(Some(r144)), Some((r144, true)));
    assert!(!state.is_paused());
    assert_eq!(state.plan_range_update(Some(r144)), None);
    assert_eq!(state.plan_range_update(None), Some((FrameRateRange::DEFAULT, true)));
    assert!(!state.is_paused());

    // Pause again: subsequent updates skip bracketing; invalidation suppresses all writes.
    assert!(state.set_paused(true));
    assert_eq!(state.plan_range_update(Some(hi)), Some((hi, false)));
    assert!(state.invalidate());
    assert_eq!(state.plan_range_update(None), None);

    // Links lacking `setPreferredFrameRateRange:` emit no range updates even while live.
    let mut no_range = CaLinkState::new(false);
    assert!(no_range.set_paused(false));
    assert_eq!(no_range.plan_range_update(Some(hi)), None);
}

#[test]
fn wedged_promotion_at_60hz_and_40hz_self_heals_after_six_active_ticks() {
    let t0 = crate::time::now();
    let hw = Duration::from_nanos(1_000_000_000 / 120); // 8.33 ms
    let p60 = Duration::from_nanos(1_000_000_000 / 60); // 16.67 ms
    let p40 = Duration::from_nanos(1_000_000_000 / 40); // 25.00 ms
    let cpu_fast = Some(Duration::from_millis(2));
    let mut wd = ProMotionWatchdog::new();

    // Ticks 1..5 at 60 Hz under {80, 120, 120} with fast CPU work build the streak without firing.
    for i in 0..(WATCHDOG_WEDGED_TICKS - 1) {
        let now = t0 + p60 * u32::from(i);
        assert!(
            !wd.observe(now, true, Some(r120()), hw, Some(p60), cpu_fast),
            "must not rebuild before tick {WATCHDOG_WEDGED_TICKS}"
        );
        assert_eq!(wd.slow_streak(), i + 1);
    }

    // Tick 6 triggers rebuild and arms the initial 1 s cooldown.
    let rebuild_at = t0 + p60 * u32::from(WATCHDOG_WEDGED_TICKS - 1);
    assert!(wd.observe(rebuild_at, true, Some(r120()), hw, Some(p60), cpu_fast));
    assert_eq!(wd.slow_streak(), 0);
    assert_eq!(wd.backoff_step(), 1);
    assert_eq!(wd.cooldown_until(), Some(rebuild_at + Duration::from_secs(1)));

    // After rebuild, first 120 Hz tick (8.33 ms < 12.5 ms) resets streak and backoff immediately.
    let healed_at = rebuild_at + hw;
    assert!(!wd.observe(healed_at, true, Some(r120()), hw, Some(hw), cpu_fast));
    assert_eq!(wd.slow_streak(), 0);
    assert_eq!(wd.backoff_step(), 0);
    assert_eq!(wd.cooldown_until(), None);

    // Also catches 40 Hz (25.00 ms) wedging in 6 consecutive active ticks.
    for i in 0..(WATCHDOG_WEDGED_TICKS - 1) {
        let now = healed_at + p40 * u32::from(i + 1);
        assert!(!wd.observe(now, true, Some(r120()), hw, Some(p40), cpu_fast));
    }
    let rebuild_40 = healed_at + p40 * u32::from(WATCHDOG_WEDGED_TICKS);
    assert!(wd.observe(rebuild_40, true, Some(r120()), hw, Some(p40), cpu_fast));
}

#[test]
fn external_60hz_cap_backs_off_exponentially_and_resets_immediately_on_fast_tick_or_external_reset() {
    let mut now = crate::time::now();
    let hw = Duration::from_nanos(1_000_000_000 / 120);
    let p60 = Duration::from_nanos(1_000_000_000 / 60);
    let cpu_fast = Some(Duration::from_millis(1));
    let mut wd = ProMotionWatchdog::new();

    // First wedged burst rebuilds immediately after 6 ticks.
    for _ in 0..(WATCHDOG_WEDGED_TICKS - 1) {
        assert!(!wd.observe(now, true, Some(r120()), hw, Some(p60), cpu_fast));
    }
    assert!(wd.observe(now, true, Some(r120()), hw, Some(p60), cpu_fast));

    // Verify exact 1s -> 2s -> 4s -> 8s -> 30s -> 30s cooldown schedule.
    let expected = [
        Duration::from_secs(1),
        Duration::from_secs(2),
        Duration::from_secs(4),
        Duration::from_secs(8),
        Duration::from_secs(30),
        Duration::from_secs(30),
    ];
    assert_eq!(WATCHDOG_COOLDOWNS, [
        Duration::from_secs(1),
        Duration::from_secs(2),
        Duration::from_secs(4),
        Duration::from_secs(8),
        Duration::from_secs(30),
    ]);

    for cooldown in expected {
        assert_eq!(wd.cooldown_until(), Some(now + cooldown));

        // Even after >= 6 slow ticks, rebuild stays suppressed 1 ms before cooldown expiry.
        let before = now + cooldown - Duration::from_millis(1);
        for _ in 0..WATCHDOG_WEDGED_TICKS {
            assert!(
                !wd.observe(before, true, Some(r120()), hw, Some(p60), cpu_fast),
                "must stay gated during {cooldown:?} cooldown"
            );
        }

        // At cooldown expiry, rebuild fires once and advances to the next backoff tier.
        now = now + cooldown;
        assert!(
            wd.observe(now, true, Some(r120()), hw, Some(p60), cpu_fast),
            "must fire once {cooldown:?} cooldown expires"
        );
    }

    // Even on a non-voting tick (`desired = None`), any healthy `< 1.5x` tick resets backoff
    // immediately so a subsequent wedged burst does not wait 30 s.
    let just_under_threshold = Duration::from_nanos(12_499_999);
    now = now + Duration::from_millis(10);
    assert!(!wd.observe(now, true, None, hw, Some(just_under_threshold), None));
    assert_eq!(wd.backoff_step(), 0);
    assert_eq!(wd.cooldown_until(), None);
    assert_eq!(wd.slow_streak(), 0);

    for _ in 0..(WATCHDOG_WEDGED_TICKS - 1) {
        assert!(!wd.observe(now, true, Some(r120()), hw, Some(p60), cpu_fast));
    }
    assert!(wd.observe(now, true, Some(r120()), hw, Some(p60), cpu_fast));
    assert_eq!(wd.cooldown_until(), Some(now + Duration::from_secs(1)));

    // Explicit Occluded(false) / sleep-wake / Space change calls `reset()`, clearing cooldown too.
    wd.reset();
    assert_eq!(wd.backoff_step(), 0);
    assert_eq!(wd.cooldown_until(), None);
    assert_eq!(wd.slow_streak(), 0);
}

#[test]
fn cpu_overrun_missing_timing_invalid_cadence_and_non_voting_never_trigger_spurious_rebuilds() {
    let t0 = crate::time::now();
    let hw = Duration::from_nanos(1_000_000_000 / 120); // 8.33 ms
    let p60 = Duration::from_nanos(1_000_000_000 / 60);
    let cpu_fast = Some(Duration::from_millis(2));
    let mut wd = ProMotionWatchdog::new();

    // Missing CPU work (`None`, e.g. overlays or frames without drawable timing) produces 0 rebuilds.
    for i in 0..12u32 {
        assert!(!wd.observe(t0 + p60 * i, true, Some(r120()), hw, Some(p60), None));
        assert_eq!(wd.slow_streak(), 0);
    }

    // CPU overrun (`Some(work)` where `work >= hw_period`) produces zero rebuilds across 20 slow ticks.
    for i in 0..20u32 {
        let cpu_over = Some(if i % 2 == 0 { hw } else { Duration::from_millis(12) });
        assert!(!wd.observe(t0 + p60 * i, true, Some(r120()), hw, Some(p60), cpu_over));
        assert_eq!(wd.slow_streak(), 0);
    }

    // A single CPU overrun at tick 5 clears the accumulated streak so tick 6..10 still don't fire.
    for _ in 0..5 {
        assert!(!wd.observe(t0, true, Some(r120()), hw, Some(p60), cpu_fast));
    }
    assert_eq!(wd.slow_streak(), 5);
    assert!(!wd.observe(t0, true, Some(r120()), hw, Some(p60), Some(hw)));
    assert_eq!(wd.slow_streak(), 0);

    // An invalid/missing cadence sample (`actual_period = None`) resets the streak so non-consecutive
    // slow ticks cannot accumulate into a rebuild.
    for _ in 0..5 {
        assert!(!wd.observe(t0, true, Some(r120()), hw, Some(p60), cpu_fast));
    }
    assert_eq!(wd.slow_streak(), 5);
    assert!(!wd.observe(t0, true, Some(r120()), hw, None, cpu_fast));
    assert_eq!(wd.slow_streak(), 0);

    // Missing `cpu_work` (`None`) mid-streak also clears the streak.
    for _ in 0..5 {
        assert!(!wd.observe(t0, true, Some(r120()), hw, Some(p60), cpu_fast));
    }
    assert_eq!(wd.slow_streak(), 5);
    assert!(!wd.observe(t0, true, Some(r120()), hw, Some(p60), None));
    assert_eq!(wd.slow_streak(), 0);

    // Pausing to idle (`reset_streak`) clears the streak without dropping active OS-cap backoff.
    for _ in 0..5 {
        assert!(!wd.observe(t0, true, Some(r120()), hw, Some(p60), cpu_fast));
    }
    wd.reset_streak();
    assert_eq!(wd.slow_streak(), 0);

    // Non-voting (60 Hz / Low Power Mode `None`), sub-60 Hz cap (`30 Hz`), and non-Ca/inactive
    // links (`active_ca == false`) never trigger rebuilds.
    let r30 = FrameRateRange { minimum: 15.0, maximum: 30.0, preferred: 30.0 };
    let r60 = FrameRateRange { minimum: 30.0, maximum: 60.0, preferred: 60.0 };
    for _ in 0..12 {
        assert!(!wd.observe(t0, true, None, hw, Some(p60), cpu_fast));
        assert!(!wd.observe(t0, true, Some(r30), hw, Some(p60), cpu_fast));
        assert!(!wd.observe(t0, true, Some(r60), hw, Some(p60), cpu_fast));
        assert!(!wd.observe(t0, false, Some(r120()), hw, Some(p60), cpu_fast));
    }
    assert_eq!(wd.backoff_step(), 0);
}
