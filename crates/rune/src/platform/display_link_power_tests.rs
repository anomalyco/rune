//! Headless tests for macOS thermal-state pacing, Low Power Mode on external high-refresh
//! displays, periodic power polling, and visible unfocused-window pacing (`App::unfocused_fps`).

use std::time::Duration;
use crate::machine::Effects;
use crate::time::Instant;

use super::*;

fn drive_ticks(
    core: &mut DisplayLinkCore,
    t0: Instant,
    hw_period: Duration,
    frame_work: Duration,
    ticks: u32,
    mut before_tick: impl FnMut(&mut DisplayLinkCore, u32, Instant),
) -> (u32, u32) {
    let _ = core.start();
    let mut draws = 0u32;
    let mut waits = 0u32;
    for i in 0..ticks {
        let now = t0 + hw_period * i;
        before_tick(core, i, now);
        let target = now + hw_period;
        match core.claim(Some(target), now) {
            Opportunity::Tick(_) | Opportunity::Now | Opportunity::UrgentNow => {
                core.presented(now + frame_work);
                draws += 1;
            }
            Opportunity::Wait => waits += 1,
        }
    }
    (draws, waits)
}

#[test]
fn thermal_state_nominal_leaves_100hz_and_120hz_pacing_uncapped() {
    let t0 = crate::time::now();
    let frame_work = Duration::from_micros(900);

    for (hz, ticks) in [(120u64, 120u32), (100u64, 100u32)] {
        let period = Duration::from_nanos(1_000_000_000 / hz);
        let mut core = DisplayLinkCore::new(period);
        assert_eq!(core.thermal(), ThermalState::Nominal);
        let (draws, waits) = drive_ticks(&mut core, t0, period, frame_work, ticks, |_, _, _| {});
        assert_eq!(draws, ticks, "ThermalState::Nominal must keep full {hz} Hz");
        assert_eq!(waits, 0);
    }
}

#[test]
fn thermal_state_fair_caps_unsteered_motion_while_preserving_full_steered_rate() {
    let t0 = crate::time::now();
    let period_120 = Duration::from_nanos(1_000_000_000 / 120);
    let period_100 = Duration::from_nanos(1_000_000_000 / 100);
    let frame_work = Duration::from_micros(900);

    // 120 Hz panel under Fair thermal pressure: unsteered halves to 60 Hz, steered keeps 120 Hz.
    let mut unsteered_120 = DisplayLinkCore::new(period_120);
    unsteered_120.set_thermal(ThermalState::Fair);
    let (draws, waits) = drive_ticks(&mut unsteered_120, t0, period_120, frame_work, 120, |_, _, _| {});
    assert_eq!(draws, 60, "Fair thermal pressure caps unsteered 120 Hz to 60 Hz");
    assert_eq!(waits, 60);

    let mut steered_120 = DisplayLinkCore::new(period_120);
    steered_120.set_thermal(ThermalState::Fair);
    let (draws, waits) = drive_ticks(&mut steered_120, t0, period_120, frame_work, 120, |c, i, now| {
        if i % 2 == 0 { c.note_input(now); }
    });
    assert_eq!(draws, 120, "Fair thermal pressure keeps user-steered input at full 120 Hz");
    assert_eq!(waits, 0);

    // 100 Hz external 4K display under Fair thermal pressure: unsteered halves to 50 Hz.
    let mut unsteered_100 = DisplayLinkCore::new(period_100);
    unsteered_100.set_thermal(ThermalState::Fair);
    let (draws, waits) = drive_ticks(&mut unsteered_100, t0, period_100, frame_work, 100, |_, _, _| {});
    assert_eq!(draws, 50, "Fair thermal pressure caps unsteered 100 Hz external display to 50 Hz");
    assert_eq!(waits, 50);
}

#[test]
fn thermal_state_serious_and_critical_step_down_steered_and_unsteered_rates() {
    let t0 = crate::time::now();
    let period_120 = Duration::from_nanos(1_000_000_000 / 120);
    let period_100 = Duration::from_nanos(1_000_000_000 / 100);
    let period_60 = Duration::from_nanos(1_000_000_000 / 60);
    let frame_work = Duration::from_micros(900);

    // Serious: steered caps at 60 Hz (50 Hz on 100 Hz), unsteered caps at 30 Hz (25 Hz on 100 Hz).
    let mut serious_120_ambient = DisplayLinkCore::new(period_120);
    serious_120_ambient.set_thermal(ThermalState::Serious);
    let (draws, waits) = drive_ticks(&mut serious_120_ambient, t0, period_120, frame_work, 120, |_, _, _| {});
    assert_eq!(draws, 30, "Serious thermal pressure quarters unsteered 120 Hz to 30 Hz");
    assert_eq!(waits, 90);

    let mut serious_120_steered = DisplayLinkCore::new(period_120);
    serious_120_steered.set_thermal(ThermalState::Serious);
    let (draws, _) = drive_ticks(&mut serious_120_steered, t0, period_120, frame_work, 120, |c, i, now| {
        if i % 2 == 0 { c.note_input(now); }
    });
    assert_eq!(draws, 60, "Serious thermal pressure caps steered 120 Hz to 60 Hz");

    let mut serious_100_ambient = DisplayLinkCore::new(period_100);
    serious_100_ambient.set_thermal(ThermalState::Serious);
    let (draws, waits) = drive_ticks(&mut serious_100_ambient, t0, period_100, frame_work, 100, |_, _, _| {});
    assert_eq!(draws, 25, "Serious thermal pressure quarters unsteered 100 Hz external display to 25 Hz");
    assert_eq!(waits, 75);

    let mut serious_60_ambient = DisplayLinkCore::new(period_60);
    serious_60_ambient.set_thermal(ThermalState::Serious);
    let (draws, waits) = drive_ticks(&mut serious_60_ambient, t0, period_60, frame_work, 60, |_, _, _| {});
    assert_eq!(draws, 30, "Serious thermal pressure halves unsteered 60 Hz panel to 30 Hz");
    assert_eq!(waits, 30);

    // Critical: steered caps at 30 Hz, unsteered caps at 20 Hz (divides 60, 100, and 120 Hz evenly).
    for (hz, ticks) in [(120u64, 120u32), (100u64, 100u32), (60u64, 60u32)] {
        let period = Duration::from_nanos(1_000_000_000 / hz);
        let mut crit_ambient = DisplayLinkCore::new(period);
        crit_ambient.set_thermal(ThermalState::Critical);
        let (draws, _) = drive_ticks(&mut crit_ambient, t0, period, frame_work, ticks, |_, _, _| {});
        assert_eq!(draws, 20, "Critical thermal pressure must cap unsteered {hz} Hz to 20 Hz");
    }

    let mut crit_120_steered = DisplayLinkCore::new(period_120);
    crit_120_steered.set_thermal(ThermalState::Critical);
    let (draws, _) = drive_ticks(&mut crit_120_steered, t0, period_120, frame_work, 120, |c, i, now| {
        if i % 2 == 0 { c.note_input(now); }
    });
    assert_eq!(draws, 30, "Critical thermal pressure caps steered 120 Hz to 30 Hz");
}

#[test]
fn thermal_pressure_adapts_and_recovers_mid_stream_without_stopping_link() {
    let t0 = crate::time::now();
    let period_100 = Duration::from_nanos(1_000_000_000 / 100);
    let frame_work = Duration::from_micros(900);
    let mut core = DisplayLinkCore::new(period_100);

    // 4 seconds of continuous unsteered streaming across Nominal -> Fair -> Serious -> Nominal.
    let mut per_second = [0u32; 4];
    let _ = core.start();
    for i in 0..400u32 {
        let sec = (i / 100) as usize;
        if i % 100 == 0 {
            let thermal = match sec {
                0 => ThermalState::Nominal,
                1 => ThermalState::Fair,
                2 => ThermalState::Serious,
                _ => ThermalState::Nominal,
            };
            core.set_thermal(thermal);
        }
        let now = t0 + period_100 * i;
        if matches!(core.claim(Some(now + period_100), now), Opportunity::Tick(_) | Opportunity::Now) {
            core.presented(now + frame_work);
            per_second[sec] += 1;
        }
    }
    assert_eq!(per_second, [100, 50, 25, 100], "continuous stream must step down and recover cleanly");
    assert_eq!(core.coast(), Effects::one(LinkEffect::ArmCoast { ticks_left: 15 }));
}

#[test]
fn power_poll_due_refreshes_once_per_interval() {
    let t0 = crate::time::now();
    assert!(power_poll_due(None, t0), "first check is always due");
    assert!(!power_poll_due(Some(t0), t0 + Duration::from_millis(999)));
    assert!(power_poll_due(Some(t0), t0 + POWER_POLL_INTERVAL));
    assert!(power_poll_due(Some(t0), t0 + POWER_POLL_INTERVAL + Duration::from_millis(250)));
}

#[test]
fn low_power_mode_caps_external_100hz_display_to_50hz() {
    let t0 = crate::time::now();
    let period_100 = Duration::from_nanos(1_000_000_000 / 100);
    let frame_work = Duration::from_micros(900);

    let mut core = DisplayLinkCore::new(period_100);
    core.set_capped(true);
    let (draws, waits) = drive_ticks(&mut core, t0, period_100, frame_work, 100, |_, _, _| {});
    assert_eq!(draws, 50, "Low Power Mode halves 100 Hz external display to 50 Hz");
    assert_eq!(waits, 50);
    assert!((core.refresh_hz() - 60.0).abs() < 0.1);
}

#[test]
fn unfocused_fps_caps_visible_unfocused_window_without_pausing_and_lifts_on_input_or_focus() {
    let t0 = crate::time::now();
    let period_120 = Duration::from_nanos(1_000_000_000 / 120);
    let frame_work = Duration::from_micros(900);

    let mut core = DisplayLinkCore::new(period_120);
    core.set_ambient_period(crate::app::ambient_period_from_fps(60.0));
    core.set_unfocused_period(crate::app::ambient_period_from_fps(30.0));
    assert!(core.focused());

    // Focused + unsteered: ambient_fps (60 Hz) applies, unfocused_fps does not.
    let (draws, _) = drive_ticks(&mut core, t0, period_120, frame_work, 120, |_, _, _| {});
    assert_eq!(draws, 60, "focused window uses ambient_fps(60.0), not unfocused_fps(30.0)");

    // Window loses focus: unfocused_fps (30 Hz) applies without pausing the stream.
    let t1 = t0 + period_120 * 120;
    core.set_focused(false);
    assert!(!core.focused());
    let (draws, waits) = drive_ticks(&mut core, t1, period_120, frame_work, 120, |_, _, _| {});
    assert_eq!(draws, 30, "unfocused visible window caps to unfocused_fps(30.0) without pausing");
    assert_eq!(waits, 90);

    // Live input reaching the unfocused window (e.g. scrolling an inactive window on macOS)
    // lifts the cap immediately back to full 120 Hz.
    let t2 = t1 + period_120 * 120;
    let (draws, waits) = drive_ticks(&mut core, t2, period_120, frame_work, 120, |c, i, now| {
        if i % 2 == 0 { c.note_input(now); }
    });
    assert_eq!(draws, 120, "live scroll/pointer input over an unfocused window stays at 120 Hz");
    assert_eq!(waits, 0);

    // Regaining focus restores focused ambient pacing (60 Hz when unsteered).
    let t3 = t2 + period_120 * 120 + Duration::from_secs(3);
    core.set_focused(true);
    let (draws, _) = drive_ticks(&mut core, t3, period_120, frame_work, 120, |_, _, _| {});
    assert_eq!(draws, 60, "regaining focus lifts unfocused_fps back to ambient_fps(60.0)");
}

#[test]
fn losing_focus_drops_stale_steering_immediately_for_ambient_and_unfocused_caps() {
    let t0 = crate::time::now();
    let period_120 = Duration::from_nanos(1_000_000_000 / 120);
    let frame_work = Duration::from_micros(900);

    let mut core = DisplayLinkCore::new(period_120);
    core.set_ambient_period(crate::app::ambient_period_from_fps(60.0));
    core.set_unfocused_period(crate::app::ambient_period_from_fps(30.0));
    let _ = core.start();

    // User presses Enter at t = 0 and presents one frame (enters Steered { run: Active }).
    core.note_input(t0);
    assert!(matches!(core.claim(Some(t0 + period_120), t0), Opportunity::Tick(_)));
    core.presented(t0 + frame_work);
    assert!(core.steering().is_steered(t0 + period_120));

    // User immediately Cmd-Tabs away 5 ms later: Steering drops to Ambient at once so the
    // very next tick respects unfocused_fps(30.0) without waiting out 600 ms / 2 s.
    core.set_focused(false);
    assert_eq!(core.steering(), Steering::Ambient);
    assert_eq!(core.claim(Some(t0 + period_120 * 2), t0 + period_120), Opportunity::Wait);
    assert_eq!(core.claim(Some(t0 + period_120 * 3), t0 + period_120 * 2), Opportunity::Wait);
    assert_eq!(core.claim(Some(t0 + period_120 * 4), t0 + period_120 * 3), Opportunity::Wait);
    assert!(matches!(core.claim(Some(t0 + period_120 * 5), t0 + period_120 * 4), Opportunity::Tick(_)));
}

#[test]
fn caps_compose_monotonically_across_ambient_unfocused_low_power_and_thermal() {
    let t0 = crate::time::now();
    let period_120 = Duration::from_nanos(1_000_000_000 / 120);
    let frame_work = Duration::from_micros(900);

    // ambient_fps(20.0) beats higher unfocused_fps(30.0) when unfocused -> 20 Hz wins.
    let mut ambient_lower = DisplayLinkCore::new(period_120);
    ambient_lower.set_ambient_period(crate::app::ambient_period_from_fps(20.0));
    ambient_lower.set_unfocused_period(crate::app::ambient_period_from_fps(30.0));
    ambient_lower.set_focused(false);
    let (draws, _) = drive_ticks(&mut ambient_lower, t0, period_120, frame_work, 120, |_, _, _| {});
    assert_eq!(draws, 20, "lower ambient_fps(20.0) must win over unfocused_fps(30.0)");

    // Serious thermal (30 Hz ambient) beats unfocused_fps(60.0) -> 30 Hz wins.
    let mut thermal_lower = DisplayLinkCore::new(period_120);
    thermal_lower.set_unfocused_period(crate::app::ambient_period_from_fps(60.0));
    thermal_lower.set_focused(false);
    thermal_lower.set_thermal(ThermalState::Serious);
    let (draws, _) = drive_ticks(&mut thermal_lower, t0, period_120, frame_work, 120, |_, _, _| {});
    assert_eq!(draws, 30, "Serious thermal 30 Hz must win over unfocused_fps(60.0)");

    // unfocused_fps(15.0) beats Serious thermal (30 Hz) and Low Power Mode (60 Hz) -> 15 Hz wins.
    let mut unfocused_lowest = DisplayLinkCore::new(period_120);
    unfocused_lowest.set_capped(true);
    unfocused_lowest.set_thermal(ThermalState::Serious);
    unfocused_lowest.set_ambient_period(crate::app::ambient_period_from_fps(60.0));
    unfocused_lowest.set_unfocused_period(crate::app::ambient_period_from_fps(15.0));
    unfocused_lowest.set_focused(false);
    let (draws, _) = drive_ticks(&mut unfocused_lowest, t0, period_120, frame_work, 120, |_, _, _| {});
    assert_eq!(draws, 15, "unfocused_fps(15.0) must win over thermal 30 Hz and Low Power 60 Hz");
}

/// macOS 14+ `CADisplayLink` ticks aim one refresh ahead, so one seen 12.5 ms late at 60 Hz has less
/// than `min_tick_lead` left. However late every tick is, motion draws each refresh once.
#[test]
fn a_display_whose_ticks_all_come_late_still_shows_every_refresh() {
    let period = Duration::from_nanos(1_000_000_000 / 60);
    let t0 = crate::time::now();
    for late_us in [0, 4_000, 8_000, 12_000, 12_800, 14_500, 16_400] {
        let late = Duration::from_micros(late_us);
        let mut core = DisplayLinkCore::new(period);
        let _ = core.start();
        let mut targets = Vec::new();
        for i in 0..120u32 {
            let (fired, now) = (t0 + period * i, t0 + period * i + late);
            let lead = (fired + period).saturating_duration_since(now);
            let tick = tick_aim(late, period, tick_is_fresh(late, lead, period, false)).map(|later| fired + period + later);
            if let Opportunity::Tick(target) = core.claim(tick, now) {
                assert!(target > now, "a frame aimed at a refresh that has passed ({late:?} late)");
                targets.push(target);
                core.presented(now + Duration::from_millis(1));
            }
        }
        assert!(targets.len() >= 119, "{} of 120 refreshes drawn with ticks {late:?} late", targets.len());
        assert!(targets.windows(2).all(|t| t[1] - t[0] >= period * 3 / 4), "two frames for one refresh ({late:?} late)");
    }
    // One late tick among good ones doesn't draw twice for a refresh, or lose one.
    assert_eq!(tick_aim(period, period, false), None, "a newer tick is due");
}

#[test]
fn active_precise_trackpad_scroll_avoids_coasting_cutoff_and_returns_to_idle_rest() {
    let t0 = crate::time::now();
    let p120 = Duration::from_nanos(1_000_000_000 / 120); // 8.333 ms (idle coast max 6.25 ms, active max 7.83 ms)
    let p60 = Duration::from_nanos(1_000_000_000 / 60); // 16.667 ms (idle coast max 12.5 ms, active max 16.17 ms)
    let lead2 = |period: Duration, age: Duration| (period * 2).saturating_sub(age);

    // Active precise scroll widens Coasting -> Active freshness past the 3/4 * hw_period idle
    // coasting cutoff up to the active window while still rejecting stalled or low-lead ticks.
    assert!(!tick_is_fresh_for_scroll(Duration::from_millis(7), lead2(p120, Duration::from_millis(7)), p120, true, false));
    assert!(tick_is_fresh_for_scroll(Duration::from_millis(7), lead2(p120, Duration::from_millis(7)), p120, true, true));
    assert!(!tick_is_fresh_for_scroll(Duration::from_millis(9), lead2(p120, Duration::from_millis(9)), p120, true, true));
    assert!(!tick_is_fresh_for_scroll(Duration::from_millis(14), lead2(p60, Duration::from_millis(14)), p60, true, false));
    assert!(tick_is_fresh_for_scroll(Duration::from_millis(14), lead2(p60, Duration::from_millis(14)), p60, true, true));
    assert!(!tick_is_fresh_for_scroll(Duration::from_millis(17), lead2(p60, Duration::from_millis(17)), p60, true, true));
    assert!(!tick_is_fresh_for_scroll(Duration::from_millis(3), Duration::from_millis(2), p120, true, true));

    // Simulate 120 Hz and 60 Hz continuous precise trackpad scrolling where each delta lands past
    // hw/4 (3 ms at 120 Hz, 6 ms at 60 Hz) after a coasting tick: zero stalls, zero restarts, and
    // clean zero-CPU coasting to Stopped once scrolling ends.
    for (period, phase_offset, count) in [
        (p120, Duration::from_millis(3), 120u32),
        (p60, Duration::from_millis(6), 60u32),
    ] {
        let mut core = DisplayLinkCore::new(period);
        assert_eq!(core.start(), Effects::one(LinkEffect::StartLink));
        let mut draws = 0u32;
        let mut last_t = t0;
        let expected_ticks = keep_alive_ticks(period);
        for i in 0..count {
            let tick_at = t0 + period * i;
            let now = tick_at + phase_offset;
            last_t = now;
            let was_coasting = !core.paced();
            let start_eff = core.start();
            assert_eq!(start_eff, if i == 0 { Effects::none() } else { Effects::one(LinkEffect::ResumeActive) });
            core.note_precise_scroll(now, true);
            let age = now.saturating_duration_since(tick_at);
            let target = tick_at + period * 2;
            let lead = target.saturating_duration_since(now);
            assert!(
                tick_is_fresh_for_scroll(age, lead, period, was_coasting, core.is_precise_scrolling(now)),
                "active precise scroll delta at +{age:?} must stay fresh on Coasting -> Active"
            );
            assert_eq!(core.claim(Some(target), now), Opportunity::Tick(target));
            core.presented(now + Duration::from_millis(1));
            assert_eq!(core.coast(), Effects::one(LinkEffect::ArmCoast { ticks_left: expected_ticks }));
            draws += 1;
        }
        assert_eq!(draws, count);
        // Scrolling stops: precise-scroll state clears immediately and coasting drains to Stopped.
        core.note_precise_scroll(last_t + Duration::from_millis(2), false);
        assert!(!core.is_precise_scrolling(last_t + Duration::from_millis(2)));
        let ticks = keep_alive_ticks(period);
        for k in 0..ticks {
            let eff = core.coast_tick();
            assert_eq!(eff.is_empty(), k + 1 < ticks);
        }
        assert_eq!(core.stop_if_expired(true), Effects::one(LinkEffect::StopLink));
        assert_eq!(core.state(), LinkState::Stopped);
    }
}

#[test]
fn delayed_callbacks_at_60hz_and_120hz_avoid_half_rate_cliff_while_rejecting_overrun_bursts() {
    let t0 = crate::time::now();
    let p60 = Duration::from_nanos(1_000_000_000 / 60);
    let p120 = Duration::from_nanos(1_000_000_000 / 120);

    // Delayed callbacks (+3 ms / +6 ms offset + 15 ms work at 60 Hz; +2 ms / +4 ms offset + 7 ms
    // work at 120 Hz) cross their 1-refresh hardware target (e.g. 21 ms > 16.67 ms at 60 Hz where
    // 21 + 12.5 = 33.5 ms > 33.33 ms) while finishing within their refresh budget and must hold
    // full 60/60 and 120/120 fps against the prior hardware target.
    for (label, period, offset, work, count) in [
        ("60 Hz (+3 ms offset, 15 ms work)", p60, Duration::from_millis(3), Duration::from_millis(15), 60u32),
        ("60 Hz (+6 ms offset, 15 ms work)", p60, Duration::from_millis(6), Duration::from_millis(15), 60u32),
        ("120 Hz (+2 ms offset, 7 ms work)", p120, Duration::from_millis(2), Duration::from_millis(7), 120u32),
        ("120 Hz (+4 ms offset, 7 ms work)", p120, Duration::from_millis(4), Duration::from_millis(7), 120u32),
    ] {
        let mut core = DisplayLinkCore::new(period);
        assert_eq!(core.start(), Effects::one(LinkEffect::StartLink));
        let mut draws = 0u32;
        for i in 0..count {
            let vsync = t0 + period * i;
            let now = vsync + offset;
            let target = vsync + period;
            match core.claim_with_skip(Some(target), false, now) {
                (Opportunity::Tick(admitted), None) if admitted == target => {
                    core.presented(now + work);
                    draws += 1;
                }
                other => {
                    panic!("{label}: tick {i} must admit advancing refresh target, got {other:?}");
                }
            }
        }
        assert_eq!(draws, count, "{label} must hold full refresh rate");
    }

    // Same-target burst after delayed-callback submit still rejects as TargetGap, and a true
    // >= period overrun clears `last_tick` so an immediate <= 2 ms burst still rejects as SubmitGap.
    let mut core = DisplayLinkCore::new(p60);
    assert_eq!(core.start(), Effects::one(LinkEffect::StartLink));
    let t1 = t0 + p60;
    assert_eq!(
        core.claim_with_skip(Some(t1), false, t0 + Duration::from_millis(3)),
        (Opportunity::Tick(t1), None)
    );
    core.presented(t0 + Duration::from_millis(18));
    assert_eq!(
        core.claim_with_skip(Some(t0 + Duration::from_millis(25)), false, t0 + Duration::from_millis(19)),
        (Opportunity::Wait, Some(PacingSkip::TargetGap)),
        "insufficiently advancing target after late submit must skip as TargetGap"
    );

    let mut overrun = DisplayLinkCore::new(p60);
    assert_eq!(overrun.start(), Effects::one(LinkEffect::StartLink));
    assert_eq!(
        overrun.claim_with_skip(Some(t1), false, t0 + Duration::from_millis(3)),
        (Opportunity::Tick(t1), None)
    );
    // 17 ms of work (>= 16.67 ms period) submits at 20 ms -> clears `last_tick`.
    overrun.presented(t0 + Duration::from_millis(20));
    assert_eq!(
        overrun.claim_with_skip(Some(t0 + p60 * 2), false, t0 + Duration::from_millis(21)),
        (Opportunity::Wait, Some(PacingSkip::SubmitGap)),
        "burst 1 ms after a >= period overrun must still skip as SubmitGap"
    );
}

#[test]
fn lead_drift_across_min_tick_lead_never_drops_or_fakes_drain_lag() {
    use rune_present::pacing::drain::DrainPhase;

    for hz in [60u64, 120, 144] {
        let period = Duration::from_nanos(1_000_000_000 / hz);
        let min_lead = min_tick_lead(period);
        let t0 = crate::time::now();
        let mut core = DisplayLinkCore::new(period);
        let _ = core.start();
        let mut draws = 0u32;
        let mut target_gaps = 0u32;
        let mut seq = 0u64;

        // Oscillate lead across `min_tick_lead` (+/- 150 us) with a periodic sawtooth snap-back,
        // while Metal presents consistently one refresh after each raw hardware target.
        for i in 0..300u32 {
            let v_next = t0 + period * (i + 1);
            let saw_us = (i % 60) as i64 * 4 - 120; // -120..+116 us
            let jitter_us = if i % 2 == 0 { -30i64 } else { 30 };
            let offset_ns = (saw_us + jitter_us) * 1_000;
            let raw_target = if offset_ns >= 0 {
                v_next + Duration::from_nanos(offset_ns as u64)
            } else {
                v_next - Duration::from_nanos((-offset_ns) as u64)
            };
            let now = v_next - min_lead;
            let lead = raw_target.saturating_duration_since(now);
            let age = Duration::from_micros(30);
            let fresh = tick_is_fresh(age, lead, period, false);
            let aim_offset = core.aim_tick(age, lead, fresh, now).expect("fresh-age tick");
            let tick = TickTarget { raw: raw_target, aim: raw_target + aim_offset };
            match core.claim_tick_with_skip(Some(tick), false, now) {
                (Opportunity::Tick(target), None) => {
                    draws += 1;
                    seq += 1;
                    core.presented(now + Duration::from_micros(400));
                    core.note_submitted(seq, target, Duration::from_micros(400));
                    // Always present consistently at raw_target + period (constant 1-refresh offset).
                    core.note_presented(seq, Some(v_next + period));
                }
                (_, Some(PacingSkip::TargetGap)) => target_gaps += 1,
                _ => {}
            }
        }
        assert_eq!(target_gaps, 0, "{hz} Hz: aim drift must never cause TargetGap skips");
        // At most 1 initial probe skip to learn the constant 1-refresh display offset.
        assert!(draws >= 299, "{hz} Hz: expected >= 299/300 draws, got {draws}");
        assert!(matches!(core.drain().phase(), DrainPhase::Monitoring { consecutive_late: 0, .. }));
    }
}

#[test]
fn tick_aim_hysteresis_returns_after_high_lead_without_target_gap_or_drain_jump() {
    use rune_present::pacing::drain::DrainPhase;

    let period = Duration::from_nanos(1_000_000_000 / 60);
    let t0 = crate::time::now();
    let mut core = DisplayLinkCore::new(period);
    let _ = core.start();

    // Enter NextRefresh at 4 ms lead (< 4.17 ms).
    let raw0 = t0 + period;
    let now0 = raw0 - Duration::from_millis(4);
    let off0 = core.aim_tick(Duration::ZERO, Duration::from_millis(4), false, now0).unwrap();
    assert_eq!(off0, period);
    assert_eq!(
        core.claim_tick_with_skip(Some(TickTarget { raw: raw0, aim: raw0 + off0 }), false, now0),
        (Opportunity::Tick(raw0 + period), None)
    );
    core.presented(now0 + Duration::from_millis(1));
    core.note_submitted(1, raw0 + period, Duration::from_millis(1));
    core.note_presented(1, Some(raw0));

    // Mid-band 6 ms lead stays in NextRefresh (deadband ends at hw_period / 2 = 8.33 ms).
    let raw1 = t0 + period * 2;
    let now1 = raw1 - Duration::from_millis(6);
    assert_eq!(
        core.aim_tick(Duration::ZERO, Duration::from_millis(6), true, now1),
        Some(period)
    );
    assert_eq!(
        core.claim_tick_with_skip(Some(TickTarget { raw: raw1, aim: raw1 + period }), false, now1),
        (Opportunity::Tick(raw1 + period), None)
    );
    core.presented(now1 + Duration::from_millis(1));
    core.note_submitted(2, raw1 + period, Duration::from_millis(1));
    core.note_presented(2, Some(raw1));

    // AIM_RETURN_CONFIRM_TICKS consecutive 12 ms leads return to Current with zero TargetGap drops
    // and zero false PresentDrain lag.
    for k in 0..u32::from(AIM_RETURN_CONFIRM_TICKS) {
        let raw = t0 + period * (3 + k);
        let now = raw - Duration::from_millis(12);
        let off = core.aim_tick(Duration::ZERO, Duration::from_millis(12), true, now).unwrap();
        let expected_off = if k + 1 == u32::from(AIM_RETURN_CONFIRM_TICKS) { Duration::ZERO } else { period };
        assert_eq!(off, expected_off, "step {k}");
        assert_eq!(
            core.claim_tick_with_skip(Some(TickTarget { raw, aim: raw + off }), false, now),
            (Opportunity::Tick(raw + expected_off), None),
            "step {k} must not skip as TargetGap when aim returns to Current"
        );
        core.presented(now + Duration::from_millis(1));
        core.note_submitted(3 + u64::from(k), raw + expected_off, Duration::from_millis(1));
        core.note_presented(3 + u64::from(k), Some(raw));
    }
    assert_eq!(core.drain().phase(), DrainPhase::default());
}

#[test]
fn tight_lead_drain_skip_blocks_mid_refresh_rested_now() {
    let period = Duration::from_nanos(1_000_000_000 / 60);
    let t0 = crate::time::now();
    let mut core = DisplayLinkCore::new(period);
    let _ = core.start();

    // Two ticks with 4.5 ms lead (> min_tick_lead so aim == raw), both presenting 1 refresh late.
    for k in 1..=2u32 {
        let raw = t0 + period * k;
        let now = raw - Duration::from_micros(4_500);
        assert_eq!(
            core.claim_tick_with_skip(Some(TickTarget::exact(raw)), false, now),
            (Opportunity::Tick(raw), None)
        );
        core.presented(now + Duration::from_micros(500));
        core.note_submitted(u64::from(k), raw, Duration::from_micros(500));
        core.note_presented(u64::from(k), Some(raw + period));
    }

    // Tick 3 is skipped by PresentDrain; its raw target passes 4.5 ms after now, yet a wake
    // 10 ms after now (> 1.5 * period since tick 2) must not slip Opportunity::Now in early.
    let raw3 = t0 + period * 3;
    let now3 = raw3 - Duration::from_micros(4_500);
    assert_eq!(
        core.claim_tick_with_skip(Some(TickTarget::exact(raw3)), false, now3),
        (Opportunity::Wait, Some(PacingSkip::Drain))
    );
    assert_eq!(core.claim_tick_with_skip(None, false, now3 + Duration::from_millis(10)).0, Opportunity::Wait);

    // Tick 4 still draws normally against the reserved unshifted raw3 target.
    let raw4 = t0 + period * 4;
    let now4 = raw4 - Duration::from_micros(4_500);
    assert_eq!(
        core.claim_tick_with_skip(Some(TickTarget::exact(raw4)), false, now4),
        (Opportunity::Tick(raw4), None)
    );
}
