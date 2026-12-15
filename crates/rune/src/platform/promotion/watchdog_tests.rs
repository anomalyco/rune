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
            !wd.observe(now, true, Some(r120()), hw, Some(p60), cpu_fast, false),
            "must not rebuild before tick {WATCHDOG_WEDGED_TICKS}"
        );
        assert_eq!(wd.slow_streak(), i + 1);
    }

    // Tick 6 triggers rebuild and arms the initial 1 s cooldown.
    let rebuild_at = t0 + p60 * u32::from(WATCHDOG_WEDGED_TICKS - 1);
    assert!(wd.observe(rebuild_at, true, Some(r120()), hw, Some(p60), cpu_fast, false));
    assert_eq!(wd.slow_streak(), 0);
    assert_eq!(wd.backoff_step(), 1);
    assert_eq!(wd.cooldown_until(), Some(rebuild_at + Duration::from_secs(1)));

    // After rebuild, first 120 Hz tick (8.33 ms < 12.5 ms) resets streak and backoff immediately.
    let healed_at = rebuild_at + hw;
    assert!(!wd.observe(healed_at, true, Some(r120()), hw, Some(hw), cpu_fast, false));
    assert_eq!(wd.slow_streak(), 0);
    assert_eq!(wd.backoff_step(), 0);
    assert_eq!(wd.cooldown_until(), None);

    // Also catches 40 Hz (25.00 ms) wedging in 6 consecutive active ticks.
    for i in 0..(WATCHDOG_WEDGED_TICKS - 1) {
        let now = healed_at + p40 * u32::from(i + 1);
        assert!(!wd.observe(now, true, Some(r120()), hw, Some(p40), cpu_fast, false));
    }
    let rebuild_40 = healed_at + p40 * u32::from(WATCHDOG_WEDGED_TICKS);
    assert!(wd.observe(rebuild_40, true, Some(r120()), hw, Some(p40), cpu_fast, false));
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
        assert!(!wd.observe(now, true, Some(r120()), hw, Some(p60), cpu_fast, false));
    }
    assert!(wd.observe(now, true, Some(r120()), hw, Some(p60), cpu_fast, false));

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
                !wd.observe(before, true, Some(r120()), hw, Some(p60), cpu_fast, false),
                "must stay gated during {cooldown:?} cooldown"
            );
        }

        // At cooldown expiry, rebuild fires once and advances to the next backoff tier.
        now += cooldown;
        assert!(
            wd.observe(now, true, Some(r120()), hw, Some(p60), cpu_fast, false),
            "must fire once {cooldown:?} cooldown expires"
        );
    }

    // Even on a non-voting tick (`desired = None`), any healthy `< 1.5x` tick resets backoff
    // immediately so a subsequent wedged burst does not wait 30 s.
    let just_under_threshold = Duration::from_nanos(12_499_999);
    now += Duration::from_millis(10);
    assert!(!wd.observe(now, true, None, hw, Some(just_under_threshold), None, false));
    assert_eq!(wd.backoff_step(), 0);
    assert_eq!(wd.cooldown_until(), None);
    assert_eq!(wd.slow_streak(), 0);

    for _ in 0..(WATCHDOG_WEDGED_TICKS - 1) {
        assert!(!wd.observe(now, true, Some(r120()), hw, Some(p60), cpu_fast, false));
    }
    assert!(wd.observe(now, true, Some(r120()), hw, Some(p60), cpu_fast, false));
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
        assert!(!wd.observe(t0 + p60 * i, true, Some(r120()), hw, Some(p60), None, false));
        assert_eq!(wd.slow_streak(), 0);
    }

    // CPU overrun (`Some(work)` where `work >= hw_period`) produces zero rebuilds across 20 slow ticks.
    for i in 0..20u32 {
        let cpu_over = Some(if i % 2 == 0 { hw } else { Duration::from_millis(12) });
        assert!(!wd.observe(t0 + p60 * i, true, Some(r120()), hw, Some(p60), cpu_over, false));
        assert_eq!(wd.slow_streak(), 0);
    }

    // A single CPU overrun at tick 5 clears the accumulated streak so tick 6..10 still don't fire.
    for _ in 0..5 {
        assert!(!wd.observe(t0, true, Some(r120()), hw, Some(p60), cpu_fast, false));
    }
    assert_eq!(wd.slow_streak(), 5);
    assert!(!wd.observe(t0, true, Some(r120()), hw, Some(p60), Some(hw), false));
    assert_eq!(wd.slow_streak(), 0);

    // An invalid/missing cadence sample (`actual_period = None`) resets the streak so non-consecutive
    // slow ticks cannot accumulate into a rebuild.
    for _ in 0..5 {
        assert!(!wd.observe(t0, true, Some(r120()), hw, Some(p60), cpu_fast, false));
    }
    assert_eq!(wd.slow_streak(), 5);
    assert!(!wd.observe(t0, true, Some(r120()), hw, None, cpu_fast, false));
    assert_eq!(wd.slow_streak(), 0);

    // Missing `cpu_work` (`None`) mid-streak also clears the streak.
    for _ in 0..5 {
        assert!(!wd.observe(t0, true, Some(r120()), hw, Some(p60), cpu_fast, false));
    }
    assert_eq!(wd.slow_streak(), 5);
    assert!(!wd.observe(t0, true, Some(r120()), hw, Some(p60), None, false));
    assert_eq!(wd.slow_streak(), 0);

    // Pausing to idle (`reset_streak`) clears the streak without dropping active OS-cap backoff.
    for _ in 0..5 {
        assert!(!wd.observe(t0, true, Some(r120()), hw, Some(p60), cpu_fast, false));
    }
    wd.reset_streak();
    assert_eq!(wd.slow_streak(), 0);

    // Non-voting (60 Hz / Low Power Mode `None`), sub-60 Hz cap (`30 Hz`), and non-Ca/inactive
    // links (`active_ca == false`) never trigger rebuilds.
    let r30 = FrameRateRange { minimum: 15.0, maximum: 30.0, preferred: 30.0 };
    let r60 = FrameRateRange { minimum: 30.0, maximum: 60.0, preferred: 60.0 };
    for _ in 0..12 {
        assert!(!wd.observe(t0, true, None, hw, Some(p60), cpu_fast, false));
        assert!(!wd.observe(t0, true, Some(r30), hw, Some(p60), cpu_fast, false));
        assert!(!wd.observe(t0, true, Some(r60), hw, Some(p60), cpu_fast, false));
        assert!(!wd.observe(t0, false, Some(r120()), hw, Some(p60), cpu_fast, false));
    }
    assert_eq!(wd.backoff_step(), 0);
}

#[test]
fn ca_120hz_late_phase_and_lagged_scroll_admits_100pct_vs_legacy_collapse() {
    use super::resolve_ca_tick;
    use crate::platform::display_link_machine::{
        DisplayLinkCore, Opportunity, PacingSkip, tick_is_fresh_for_scroll,
    };

    let hw = Duration::from_nanos(1_000_000_000 / 120); // 8.333 ms
    let hw_secs = hw.as_secs_f64();
    let age_secs = 0.000_2; // 0.2 ms fresh callback age
    let t0 = crate::time::now();
    let media0 = 1_000.0_f64;

    // 1. Prove legacy `tick_is_fresh_for_scroll` on unshifted `+1.5 ms` lead collapses 120 Hz
    // scrolling to 40–60 fps because `1.5 ms <= min_tick_lead (2.083 ms)`.
    let mut legacy_core = DisplayLinkCore::new(hw);
    let _ = legacy_core.start();
    legacy_core.note_precise_scroll(t0, true);
    let mut legacy_admitted = 0usize;
    let mut legacy_stale = 0usize;
    for i in 0..120u32 {
        let now = t0 + hw * i;
        let fresh = tick_is_fresh_for_scroll(
            Duration::from_micros(200),
            Duration::from_micros(1_500),
            hw,
            false,
            true,
        );
        let tick = fresh.then_some(now + Duration::from_micros(1_500));
        let (opp, skip) = legacy_core.claim_with_skip(tick, !fresh, now);
        if opp.target().is_some() {
            legacy_admitted += 1;
            legacy_core.presented(now + Duration::from_millis(2));
        }
        if skip == Some(PacingSkip::Stale) {
            legacy_stale += 1;
        }
    }
    assert!(
        legacy_admitted <= 60 && legacy_stale >= 60,
        "legacy freshness must reproduce 40-60 fps collapse: admitted={legacy_admitted}, stale={legacy_stale}"
    );

    // 2. Prove `resolve_ca_tick` admits 100% `Opportunity::Tick` at 8.333 ms with 0 Stale and 0
    // TargetGap across normal (+7.8 ms), late-phase (+1.5 ms), jittering (2.05 <-> 2.13 ms),
    // and lagged (-0.7 ms) 120 Hz streams.
    let cases: [(&str, fn(u32) -> f64, bool); 4] = [
        ("normal +7.8ms", |_| 0.007_8, false),
        ("late-phase +1.5ms", |_| 0.001_5, true),
        ("jitter 2.05<->2.13ms", |i| if i % 2 == 0 { 0.002_05 } else { 0.002_13 }, true),
        ("lagged -0.7ms", |_| -0.000_7, true),
    ];
    for (label, lead_fn, expect_shift) in cases {
        let mut core = DisplayLinkCore::new(hw);
        let _ = core.start();
        core.note_precise_scroll(t0, true);
        let mut phase_shift = false;
        let mut prev_target: Option<crate::time::Instant> = None;

        for i in 0..120u32 {
            let now = t0 + hw * i;
            let media_now = media0 + f64::from(i) * hw_secs;
            let lead_secs = lead_fn(i);
            let raw_target = (media_now + lead_secs).to_bits();
            let raw_fired = (media_now - age_secs).to_bits();
            let res = resolve_ca_tick(
                now,
                media_now,
                raw_target,
                raw_fired,
                hw,
                false,
                true,
                &mut phase_shift,
            );
            assert!(!res.stale, "{label} tick {i} must not be stale");
            assert_eq!(res.phase_shifted, expect_shift, "{label} tick {i} phase_shifted");
            assert!(
                res.tick_age_us.abs_diff(200) <= 1,
                "{label} tick {i} tick_age_us={}",
                res.tick_age_us
            );
            assert!(
                res.raw_lead_us.abs_diff((lead_secs * 1_000_000.0).round() as i32) <= 1,
                "{label} tick {i} raw_lead_us={}",
                res.raw_lead_us
            );
            let target = res.target.expect("fresh target");
            if let Some(prev) = prev_target {
                let dt_us = target.saturating_duration_since(prev).as_micros();
                assert!(
                    (8_100..=8_600).contains(&dt_us),
                    "{label} tick {i} projected spacing {dt_us} us drifted off 8.333 ms grid"
                );
            }
            prev_target = Some(target);

            let (opp, skip) = core.claim_with_skip(Some(target), false, now);
            assert_eq!(opp, Opportunity::Tick(target), "{label} tick {i} must admit Tick");
            assert_eq!(skip, None, "{label} tick {i} must emit zero skips");
            core.presented(now + Duration::from_millis(2));
        }

        // Hysteresis exits ONLY once raw_lead >= hw_period / 2 (4.167 ms at 120 Hz).
        if expect_shift {
            assert!(phase_shift);
            let stay = resolve_ca_tick(
                t0 + hw * 120,
                media0 + 120.0 * hw_secs,
                (media0 + 120.0 * hw_secs + 0.004_0).to_bits(),
                (media0 + 120.0 * hw_secs - age_secs).to_bits(),
                hw,
                false,
                true,
                &mut phase_shift,
            );
            assert!(stay.phase_shifted && phase_shift, "{label} must hold latch below hw/2");

            let exit = resolve_ca_tick(
                t0 + hw * 121,
                media0 + 121.0 * hw_secs,
                (media0 + 121.0 * hw_secs + 0.004_5).to_bits(),
                (media0 + 121.0 * hw_secs - age_secs).to_bits(),
                hw,
                false,
                true,
                &mut phase_shift,
            );
            assert!(!exit.phase_shifted && !phase_shift, "{label} must clear latch at >= hw/2");
        }
    }

    // Multi-period lag (deficit > hw_period) and extreme lag (> 16 periods) clamp cleanly.
    let mut phase_shift = false;
    let multi = resolve_ca_tick(
        t0,
        media0,
        (media0 - 0.010).to_bits(), // -10 ms -> needs +2 * hw (+6.667 ms lead)
        (media0 - age_secs).to_bits(),
        hw,
        false,
        false,
        &mut phase_shift,
    );
    assert!(multi.phase_shifted && !multi.stale);
    let multi_lead = multi.target.unwrap().saturating_duration_since(t0);
    assert!(multi_lead > Duration::from_millis(6) && multi_lead < Duration::from_millis(7));

    // Ancient timestamp (> 16 periods behind, non-multiple of hw) preserves VSync phase alignment.
    let ancient = resolve_ca_tick(
        t0,
        media0,
        (media0 - 0.503).to_bits(), // 61 * 8.333333 ms - 503 ms = +5.333 ms lead
        (media0 - age_secs).to_bits(),
        hw,
        false,
        false,
        &mut phase_shift,
    );
    assert!(ancient.phase_shifted && !ancient.stale);
    let ancient_lead = ancient.target.unwrap().saturating_duration_since(t0);
    assert!(
        ancient_lead.abs_diff(Duration::from_micros(5_333)) <= Duration::from_micros(2),
        "ancient target must preserve VSync phase (+5.333 ms), got {ancient_lead:?}"
    );
}

#[test]
fn resolve_ca_tick_rejects_stalled_idle_unclaimed_and_missing_fired_ticks() {
    use super::resolve_ca_tick;

    let hw120 = Duration::from_nanos(1_000_000_000 / 120); // 8.333 ms, max_age = 6.250 ms
    let hw60 = Duration::from_nanos(1_000_000_000 / 60); // 16.667 ms, max_age = 12.500 ms
    let t0 = crate::time::now();
    let media_now = 500.0_f64;
    let mut phase_shift = false;

    // Empty slot (`raw_target == 0`): not stale, no target.
    let empty = resolve_ca_tick(t0, media_now, 0, 0, hw120, false, false, &mut phase_shift);
    assert_eq!(empty.target, None);
    assert!(!empty.stale);
    assert!(!empty.phase_shifted);

    // Genuine stall / idle unclaimed tick (`age > 6.250 ms` at 120 Hz): rejected as stale.
    let stale_120 = resolve_ca_tick(
        t0,
        media_now,
        (media_now + 0.001_5).to_bits(),
        (media_now - 0.006_3).to_bits(),
        hw120,
        true,
        true,
        &mut phase_shift,
    );
    assert_eq!(stale_120.target, None);
    assert!(stale_120.stale);
    assert!(!stale_120.phase_shifted);
    assert!(!phase_shift, "stale rejection must not latch phase_shift");
    assert!(stale_120.tick_age_us.abs_diff(6_300) <= 1);

    // Same freshness cutoff scales at 60 Hz (`12.500 ms`): 12.4 ms accepted, 12.6 ms rejected.
    let ok_60 = resolve_ca_tick(
        t0,
        media_now,
        (media_now + 0.002_0).to_bits(),
        (media_now - 0.012_4).to_bits(),
        hw60,
        true,
        false,
        &mut phase_shift,
    );
    assert!(ok_60.target.is_some() && !ok_60.stale && ok_60.phase_shifted);
    phase_shift = false;

    let stale_60 = resolve_ca_tick(
        t0,
        media_now,
        (media_now + 0.002_0).to_bits(),
        (media_now - 0.012_6).to_bits(),
        hw60,
        true,
        false,
        &mut phase_shift,
    );
    assert_eq!(stale_60.target, None);
    assert!(stale_60.stale);

    // Missing `media_fired` (`raw_fired == 0`) fails closed to `tick_is_fresh_for_scroll` on
    // unshifted `raw_lead`: ample lead accepted without projection, low lead rejected as stale.
    let no_fired_ok = resolve_ca_tick(
        t0,
        media_now,
        (media_now + 0.007_8).to_bits(),
        0,
        hw120,
        false,
        true,
        &mut phase_shift,
    );
    assert!(no_fired_ok.target.is_some() && !no_fired_ok.stale && !no_fired_ok.phase_shifted);

    let no_fired_low = resolve_ca_tick(
        t0,
        media_now,
        (media_now + 0.001_5).to_bits(),
        0,
        hw120,
        false,
        true,
        &mut phase_shift,
    );
    assert_eq!(no_fired_low.target, None);
    assert!(no_fired_low.stale);
    assert!(!no_fired_low.phase_shifted);
}

#[test]
fn target_lagged_rebuilds_after_six_ticks_with_backoff_while_future_late_phase_and_cpu_overrun_do_not() {
    let mut now = crate::time::now();
    let hw = Duration::from_nanos(1_000_000_000 / 120); // 8.333 ms
    let cpu_fast = Some(Duration::from_millis(2));
    let mut wd = ProMotionWatchdog::new();

    // Healthy future late-phase ticks (`actual_period = hw`, `target_lagged = false`) emit 0 rebuilds.
    for i in 0..24u32 {
        assert!(!wd.observe(now + hw * i, true, Some(r120()), hw, Some(hw), cpu_fast, false));
        assert_eq!(wd.slow_streak(), 0);
    }

    // 6 consecutive lagged ticks (`target_lagged = true`, even at nominal 120 Hz spacing) trigger
    // a watchdog rebuild with exponential `1s -> 2s -> 4s -> 8s -> 30s` backoff.
    for i in 0..(WATCHDOG_WEDGED_TICKS - 1) {
        assert!(!wd.observe(now, true, Some(r120()), hw, Some(hw), cpu_fast, true));
        assert_eq!(wd.slow_streak(), i + 1);
    }
    assert!(wd.observe(now, true, Some(r120()), hw, Some(hw), cpu_fast, true));
    assert_eq!(wd.backoff_step(), 1);
    assert_eq!(wd.cooldown_until(), Some(now + WATCHDOG_COOLDOWNS[0]));

    for &cooldown in &WATCHDOG_COOLDOWNS {
        assert_eq!(wd.cooldown_until(), Some(now + cooldown));
        let before = now + cooldown - Duration::from_millis(1);
        for _ in 0..WATCHDOG_WEDGED_TICKS {
            assert!(!wd.observe(before, true, Some(r120()), hw, Some(hw), cpu_fast, true));
        }
        now += cooldown;
        assert!(wd.observe(now, true, Some(r120()), hw, Some(hw), cpu_fast, true));
    }

    // First non-lagged healthy tick resets backoff and cooldown immediately.
    now += hw;
    assert!(!wd.observe(now, true, Some(r120()), hw, Some(hw), cpu_fast, false));
    assert_eq!(wd.backoff_step(), 0);
    assert_eq!(wd.cooldown_until(), None);

    // Lagged ticks with missing `actual_period` also self-heal after 6 ticks when within CPU budget.
    for _ in 0..(WATCHDOG_WEDGED_TICKS - 1) {
        assert!(!wd.observe(now, true, Some(r120()), hw, None, cpu_fast, true));
    }
    assert!(wd.observe(now, true, Some(r120()), hw, None, cpu_fast, true));
    wd.reset();

    // CPU overrun (`work >= hw_period`) or missing CPU sample never rebuilds even on lagged ticks.
    for _ in 0..12 {
        assert!(!wd.observe(now, true, Some(r120()), hw, Some(hw), Some(hw), true));
        assert!(!wd.observe(now, true, Some(r120()), hw, Some(hw), None, true));
        assert_eq!(wd.slow_streak(), 0);
    }
    assert_eq!(wd.backoff_step(), 0);
}
