#![allow(deprecated)] // CVTime/CVTimeFlags tests for the macOS 12–13 CVDisplayLink fallback.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rune_objc::core_video::{CVTime, CVTimeFlags};

use super::backend::{create_cv_link, detach_cv_link, host_clock_frequency, on_ca_tick};
use super::callback::Callback;
use super::timing::{millihertz_period_ns, nominal_period_ns, target_time};
use super::{LAST_FAILURE, failure, pacing};

#[test]
fn target_time_converts_future_and_past_host_timestamps() {
    let t = crate::time::now();
    let ms = |n| t + Duration::from_millis(n);
    assert_eq!(target_time(t, 100, 116, 1000.0), ms(16));
    assert_eq!(target_time(ms(32), 132, 116, 1000.0), ms(16));
}

#[test]
fn nominal_and_monitor_refresh_periods_seed_the_display_rate() {
    let ns_120 = nominal_period_ns(CVTime {
        timeValue: 1,
        timeScale: 120,
        flags: 0,
    })
    .unwrap();
    assert!((1.0 / Duration::from_nanos(ns_120).as_secs_f64() - 120.0).abs() < 0.01);
    let ns_ntsc = nominal_period_ns(CVTime {
        timeValue: 1001,
        timeScale: 60000,
        flags: 0,
    })
    .unwrap();
    assert!((1.0 / Duration::from_nanos(ns_ntsc).as_secs_f64() - 59.94).abs() < 0.01);
    assert_eq!(
        nominal_period_ns(CVTime {
            timeValue: 1,
            timeScale: 120,
            flags: CVTimeFlags::IsIndefinite.0
        }),
        None
    );
    assert_eq!(
        nominal_period_ns(CVTime {
            timeValue: 0,
            timeScale: 120,
            flags: 0
        }),
        None
    );
    assert_eq!(
        nominal_period_ns(CVTime {
            timeValue: 1,
            timeScale: 0,
            flags: 0
        }),
        None
    );
    assert_eq!(millihertz_period_ns(120_000), Some(ns_120));
    assert_eq!(millihertz_period_ns(0), None);
}

#[test]
fn callback_coasting_refreshes_target_silently_and_wakes_once_on_expiry() {
    let cb = Callback::new(Arc::new(|| {}), 1_000_000_000.0);
    assert!(
        cb.is_stopped(),
        "fresh Callback starts stopped until arm_active()"
    );
    cb.arm_active();
    // Active mode coalesces wakes until take_target consumes them.
    assert!(cb.on_tick(100, 10));
    assert!(!cb.on_tick(200, 20));
    assert_eq!(cb.take_target(), (200, 20));
    assert!(cb.on_tick(300, 30));

    // Coasting for 3 ticks keeps refreshing target without waking until tick 3.
    cb.arm_coast(3);
    assert!(!cb.coast_expired());
    assert!(!cb.on_tick(400, 40));
    assert!(!cb.coast_expired());
    assert!(!cb.on_tick(500, 50));
    assert!(!cb.coast_expired());
    assert!(
        cb.on_tick(600, 60),
        "final coasting tick sends one wake to stop"
    );
    assert!(cb.coast_expired());
    assert!(
        !cb.on_tick(700, 70),
        "further ticks after expiry send no extra wakes"
    );

    // Resuming Active before stop_expired preserves the fresh target and re-arms wakes.
    cb.arm_active();
    assert!(!cb.coast_expired());
    assert_eq!(cb.take_target(), (700, 70));
    assert_eq!(
        cb.take_target(),
        (0, 0),
        "consuming twice without a new tick returns (0, 0)"
    );
    assert!(
        cb.on_tick(800, 80),
        "next active tick wakes cleanly with no lost wake"
    );
}

#[test]
fn callback_concurrent_on_tick_and_take_target_never_tears_snapshot() {
    let cb = Arc::new(Callback::new(Arc::new(|| {}), 1_000_000_000.0));
    cb.arm_active();
    let writer_cb = Arc::clone(&cb);
    let writer = std::thread::spawn(move || {
        for i in 1..=20_000u64 {
            writer_cb.on_tick(i * 1000 + 24, i * 1000);
        }
    });
    let mut last_fired = 0u64;
    while !writer.is_finished() {
        let (target, fired) = cb.take_target();
        if target != 0 {
            assert_eq!(
                target,
                fired + 24,
                "target and fired_at must come from the same tick"
            );
            assert!(
                fired >= last_fired,
                "tick timestamps must not move backwards"
            );
            last_fired = fired;
        }
    }
    writer.join().unwrap();
    let (target, fired) = cb.take_target();
    if target != 0 {
        assert_eq!(target, fired + 24, "final snapshot must stay coherent");
    }
}

#[test]
fn failure_and_pacing_tolerate_poisoned_last_failure_mutex() {
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = LAST_FAILURE.lock().unwrap();
            panic!("poison last_failure");
        }))
        .is_err()
    );
    assert!(LAST_FAILURE.is_poisoned());
    let _ = failure();
    let _ = pacing(None, true);
    LAST_FAILURE.clear_poison();
}

#[test]
fn detach_cv_link_is_safe_and_idempotent_while_stopped() {
    let cb = Box::new(Callback::new(Arc::new(|| {}), host_clock_frequency()));
    let Ok(link) = create_cv_link(&cb) else {
        // Headless Mac / all displays asleep: CoreVideo has no active CGDisplay to attach.
        return;
    };
    detach_cv_link(&link);
    detach_cv_link(&link);
    drop(link);
    drop(cb);
}

#[test]
fn on_ca_tick_updates_period_coalesces_wakes_and_coasts_cleanly() {
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let cb = Callback::new(
        Arc::new(move || {
            wakes_cb.fetch_add(1, Ordering::SeqCst);
        }),
        host_clock_frequency(),
    );
    cb.arm_active();
    let period_120 = 1.0 / 120.0;
    on_ca_tick(&cb, 100.0, 100.0 + period_120, period_120);
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    let ns_120 = cb.period_ns.load(Ordering::Relaxed);
    assert!((1.0 / Duration::from_nanos(ns_120).as_secs_f64() - 120.0).abs() < 0.01);

    // Coalesced second active tick updates target without an extra wake.
    on_ca_tick(
        &cb,
        100.0 + period_120,
        100.0 + 2.0 * period_120,
        period_120,
    );
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    let (target_bits, fired_bits) = cb.take_target();
    assert_eq!(f64::from_bits(target_bits), 100.0 + 2.0 * period_120);
    assert!(f64::from_bits(fired_bits) > 0.0);

    // Coasting suppresses wakes until the final tick expires.
    cb.arm_coast(2);
    on_ca_tick(&cb, 101.0, 101.0 + period_120, period_120);
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    assert!(!cb.coast_expired());
    on_ca_tick(
        &cb,
        101.0 + period_120,
        101.0 + 2.0 * period_120,
        period_120,
    );
    assert_eq!(wakes.load(Ordering::SeqCst), 2);
    assert!(cb.coast_expired());
}

#[test]
fn on_ca_tick_coalesces_pending_wakes_and_ignores_stray_ticks_after_reset() {
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let cb = Callback::new(
        Arc::new(move || {
            wakes_cb.fetch_add(1, Ordering::SeqCst);
        }),
        host_clock_frequency(),
    );
    let p120 = 1.0 / 120.0;

    // Fresh Callback starts stopped so pre-start ticks emit zero wakes.
    assert!(cb.is_stopped());
    on_ca_tick(&cb, 49.0, 49.0 + p120, p120);
    assert_eq!(wakes.load(Ordering::SeqCst), 0);
    assert_eq!(cb.take_target(), (0, 0));

    // Arm active: first tick wakes once and marks wake_pending.
    cb.arm_active();
    on_ca_tick(&cb, 50.0, 50.0 + p120, p120);
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    assert!(cb.is_wake_pending());

    // Repeated ticks while a wakeup is already pending update the target without extra wakes.
    for i in 2..=5 {
        let ts = 50.0 + f64::from(i - 1) * p120;
        on_ca_tick(&cb, ts, ts + p120, p120);
    }
    assert_eq!(
        wakes.load(Ordering::SeqCst),
        1,
        "coalesced active ticks must not emit redundant wakes"
    );
    assert!(cb.is_wake_pending());

    // Draining the tick clears wake_pending and yields the freshest target; next tick wakes.
    let (target_bits, _) = cb.take_target();
    assert_eq!(f64::from_bits(target_bits), 50.0 + 5.0 * p120);
    assert!(!cb.is_wake_pending());
    on_ca_tick(&cb, 50.0 + 5.0 * p120, 50.0 + 6.0 * p120, p120);
    assert_eq!(
        wakes.load(Ordering::SeqCst),
        2,
        "active tick after drain must never miss waking the event loop"
    );

    // Pausing/stopping disarms the callback so stray in-flight CADisplayLink ticks emit 0 wakes.
    cb.reset();
    assert!(cb.is_stopped());
    assert!(!cb.is_wake_pending());
    on_ca_tick(&cb, 60.0, 60.0 + p120, p120);
    on_ca_tick(&cb, 60.0 + p120, 60.0 + 2.0 * p120, p120);
    assert_eq!(
        wakes.load(Ordering::SeqCst),
        2,
        "stray ticks while paused/stopped must emit zero wakes"
    );
    assert_eq!(cb.take_target(), (0, 0));

    // Re-arming active on resume wakes immediately on frame 0's first vsync.
    cb.arm_active();
    assert!(!cb.is_stopped());
    on_ca_tick(&cb, 61.0, 61.0 + p120, p120);
    assert_eq!(wakes.load(Ordering::SeqCst), 3);
    let (resumed_target, _) = cb.take_target();
    assert_eq!(f64::from_bits(resumed_target), 61.0 + p120);
}

#[test]
fn ca_immediate_pause_resumes_cleanly_while_cv_retains_coasting() {
    use crate::platform::display_link_machine::{
        DisplayLinkCore, LinkEffect, LinkState, Opportunity,
    };

    let t0 = crate::time::now();
    let p120 = Duration::from_nanos(1_000_000_000 / 120);

    // CaDisplayLink coast sequence: `coast_immediate()` steps Active -> Stopped directly while
    // preserving pacing history (last_present / last_target) so resume works cleanly both when
    // rested and when resuming within one refresh interval.
    let mut ca = DisplayLinkCore::new(p120);
    assert_eq!(
        ca.start().into_iter().collect::<Vec<_>>(),
        vec![LinkEffect::StartLink]
    );
    assert_eq!(ca.claim(Some(t0 + p120), t0), Opportunity::Tick(t0 + p120));
    ca.presented(t0 + Duration::from_millis(1));

    assert_eq!(
        ca.coast_immediate().into_iter().collect::<Vec<_>>(),
        vec![LinkEffect::StopLink]
    );
    assert_eq!(ca.state(), LinkState::Stopped);
    assert!(!ca.paced());
    assert!(!ca.hardware_running());
    assert!(ca.coast_immediate().into_iter().next().is_none());

    // Quick resume before frame 0's scanout waits cleanly for the next vsync.
    assert_eq!(
        ca.start().into_iter().collect::<Vec<_>>(),
        vec![LinkEffect::StartLink]
    );
    assert_eq!(
        ca.claim(None, t0 + Duration::from_millis(4)),
        Opportunity::Wait
    );
    assert_eq!(
        ca.claim(Some(t0 + p120 * 2), t0 + p120),
        Opportunity::Tick(t0 + p120 * 2)
    );
    ca.presented(t0 + p120 + Duration::from_millis(1));

    // Pause again and resume after rest (> 1.5 refreshes): frame 0 draws immediately (Opportunity::Now).
    assert_eq!(
        ca.coast_immediate().into_iter().collect::<Vec<_>>(),
        vec![LinkEffect::StopLink]
    );
    assert_eq!(ca.state(), LinkState::Stopped);
    assert_eq!(
        ca.start().into_iter().collect::<Vec<_>>(),
        vec![LinkEffect::StartLink]
    );
    assert_eq!(
        ca.claim(None, t0 + Duration::from_millis(50)),
        Opportunity::Now
    );

    // CVDisplayLink coast sequence retains KEEP_ALIVE coasting while dropping paced() immediately.
    let mut cv = DisplayLinkCore::new(p120);
    let _ = cv.start();
    assert_eq!(
        cv.coast().into_iter().collect::<Vec<_>>(),
        vec![LinkEffect::ArmCoast { ticks_left: 18 }]
    );
    assert_eq!(cv.state(), LinkState::Coasting { ticks_left: 18 });
    assert!(!cv.paced());
    assert!(cv.hardware_running());
}

#[test]
fn pause_stopped_preserves_unclaimed_fresh_target_across_ca_coast() {
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let cb = Callback::new(
        Arc::new(move || {
            wakes_cb.fetch_add(1, Ordering::SeqCst);
        }),
        host_clock_frequency(),
    );
    let p120 = 1.0 / 120.0;

    // Quiet DisplayTick arrives, is tentatively claimed, then unclaimed and coast-paused on Ca.
    cb.arm_active();
    on_ca_tick(&cb, 70.0, 70.0 + p120, p120);
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    let (target_bits, fired_bits, consumed) = cb.take_target_seq();
    assert_eq!(f64::from_bits(target_bits), 70.0 + p120);
    assert!(f64::from_bits(fired_bits) > 0.0);
    let (seq, prev) = consumed.expect("tick was consumed");

    // `unclaim_pacing` restores `consumed_seq`, then `DisplayLink::coast` calls `pause_stopped()`.
    cb.unconsume(seq, prev);
    cb.pause_stopped();
    assert!(cb.is_stopped());
    assert!(!cb.is_wake_pending());

    // Stray in-flight CADisplayLink callback while paused emits 0 wakes and preserves the snapshot.
    on_ca_tick(&cb, 70.0 + p120, 70.0 + 2.0 * p120, p120);
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    // Input arriving before scanout resumes active and still recovers the unclaimed fresh target.
    cb.arm_active();
    let (resumed_target, resumed_fired, resumed_consumed) = cb.take_target_seq();
    assert_eq!(f64::from_bits(resumed_target), 70.0 + p120);
    assert_eq!(resumed_fired, fired_bits);
    assert!(resumed_consumed.is_some());

    // Contrast: hard `reset()` (stop/detach) clears any unclaimed snapshot.
    cb.unconsume(seq, prev);
    cb.reset();
    cb.arm_active();
    assert_eq!(cb.take_target_seq(), (0, 0, None));
}

#[test]
fn display_link_stats_tracks_admissions_unclaims_skips_and_snapshot() {
    use super::DisplayLinkStats;
    use crate::frame::stage::FramePacingCode;
    use crate::platform::display_link_machine::{Opportunity, PacingSkip};

    let t0 = crate::time::now();
    let mut stats = DisplayLinkStats::default();
    // Skips while observation is disabled increment monotonic totals without queuing GateSkip.
    stats.record_claim(Opportunity::Wait, Some(PacingSkip::Stale), false, false);
    let mut disabled_skips = Vec::new();
    stats.drain_gate_skips(|code| disabled_skips.push(code));
    assert!(disabled_skips.is_empty());

    stats.record_claim(Opportunity::Tick(t0), None, false, true);
    assert_eq!(stats.last_pacing_code, FramePacingCode::Tick);
    stats.record_claim(Opportunity::Now, None, false, true);
    assert_eq!(stats.last_pacing_code, FramePacingCode::RestedNow);
    stats.record_claim(Opportunity::UrgentNow, None, false, true);
    assert_eq!(stats.last_pacing_code, FramePacingCode::UrgentNow);
    stats.record_claim(Opportunity::Tick(t0), None, true, true);
    assert_eq!(stats.last_pacing_code, FramePacingCode::SlotRetry);
    stats.record_unclaim();
    assert_eq!(stats.last_pacing_code, FramePacingCode::QuietUnclaimed);
    stats.record_transactional();

    stats.record_claim(Opportunity::Wait, Some(PacingSkip::Stale), false, true);
    stats.record_claim(Opportunity::Wait, Some(PacingSkip::SubmitGap), false, true);
    stats.record_claim(Opportunity::Wait, Some(PacingSkip::TargetGap), false, true);
    stats.record_claim(Opportunity::Wait, Some(PacingSkip::Drain), false, true);
    assert_eq!(stats.last_pacing_code, FramePacingCode::SkipDrain);

    let snap = stats.to_snapshot(42, Duration::from_micros(8_333), Duration::from_micros(16_667));
    assert_eq!(snap.producer_id(), 42);
    assert_eq!(snap.hw_period_us, 8_333);
    assert_eq!(snap.effective_period_us, 16_667);
    assert_eq!(snap.admitted_tick, 1);
    assert_eq!(snap.admitted_rested, 1);
    assert_eq!(snap.admitted_urgent, 1);
    assert_eq!(snap.admitted_slot_retry, 1);
    assert_eq!(snap.quiet_unclaimed, 1);
    assert_eq!(snap.display_link_skips_stale, 2);
    assert_eq!(snap.display_link_skips_submit_gap, 1);
    assert_eq!(snap.display_link_skips_target_gap, 1);
    assert_eq!(snap.display_link_skips_drain, 1);
    assert_eq!(snap.transactional_presents, 1);

    let mut skips = Vec::new();
    stats.drain_gate_skips(|code| skips.push(code));
    assert_eq!(
        skips,
        vec![
            FramePacingCode::SkipStale,
            FramePacingCode::SkipSubmitGap,
            FramePacingCode::SkipTargetGap,
            FramePacingCode::SkipDrain,
        ]
    );
    skips.clear();
    stats.drain_gate_skips(|code| skips.push(code));
    assert!(skips.is_empty());
}

#[test]
fn on_ca_tick_records_actual_period_separately_and_drives_promotion_watchdog() {
    use crate::platform::promotion::{FrameRateRange, ProMotionWatchdog, WATCHDOG_WEDGED_TICKS};

    let cb = Callback::new(Arc::new(|| {}), host_clock_frequency());
    let p120 = 1.0 / 120.0;
    let p60 = 1.0 / 60.0;
    let r120 = FrameRateRange { minimum: 80.0, maximum: 120.0, preferred: 120.0 };
    let t0 = crate::time::now();
    let cpu_fast = Duration::from_millis(2);
    let mut wd = ProMotionWatchdog::new();

    cb.arm_active();
    for i in 0..u32::from(WATCHDOG_WEDGED_TICKS) {
        let ts = 100.0 + f64::from(i) * p60;
        on_ca_tick(&cb, ts, ts + p60, p120);

        // `period_ns` stays anchored to `duration` (120 Hz / 8.33 ms) while `actual_period_ns`
        // captures the wedged 60 Hz (16.67 ms) `targetTimestamp - timestamp` spacing.
        let hw = Duration::from_nanos(cb.period_ns.load(Ordering::Relaxed));
        assert!((1.0 / hw.as_secs_f64() - 120.0).abs() < 0.01);

        let actual = Duration::from_nanos(cb.take_actual_period_ns().expect("actual period recorded"));
        assert!((1.0 / actual.as_secs_f64() - 60.0).abs() < 0.01);
        assert_eq!(cb.take_actual_period_ns(), None, "second drain must not double-count tick");

        let should_rebuild = wd.observe(
            t0 + Duration::from_millis(u64::from(i) * 16),
            true,
            Some(r120),
            hw,
            Some(actual),
            Some(cpu_fast),
            false,
        );
        assert_eq!(should_rebuild, i + 1 == u32::from(WATCHDOG_WEDGED_TICKS));
    }

    // Hard reset clears any pending actual_period_ns; first 120 Hz tick after rebuild resets backoff.
    on_ca_tick(&cb, 200.0, 200.0 + p60, p120);
    cb.reset();
    assert_eq!(cb.take_actual_period_ns(), None);

    cb.arm_active();
    on_ca_tick(&cb, 201.0, 201.0 + p120, p120);
    let hw = Duration::from_nanos(cb.period_ns.load(Ordering::Relaxed));
    let actual = Duration::from_nanos(cb.take_actual_period_ns().expect("healed 120 Hz tick"));
    assert!(!wd.observe(
        t0 + Duration::from_millis(120),
        true,
        Some(r120),
        hw,
        Some(actual),
        Some(cpu_fast),
        false,
    ));
    assert_eq!(wd.backoff_step(), 0);
    assert_eq!(wd.cooldown_until(), None);

    // Invalid tick cadence yields None and resets an in-progress slow streak.
    on_ca_tick(&cb, 202.0, 202.0 + p60, p120);
    let actual = Duration::from_nanos(cb.take_actual_period_ns().expect("slow tick"));
    assert!(!wd.observe(
        t0 + Duration::from_millis(140),
        true,
        Some(r120),
        hw,
        Some(actual),
        Some(cpu_fast),
        false,
    ));
    assert_eq!(wd.slow_streak(), 1);
    on_ca_tick(&cb, 203.0, 203.0, p120);
    assert_eq!(cb.take_actual_period_ns(), None);
    assert!(!wd.observe(
        t0 + Duration::from_millis(156),
        true,
        Some(r120),
        hw,
        None,
        Some(cpu_fast),
        false,
    ));
    assert_eq!(wd.slow_streak(), 0);
}

#[test]
fn failed_watchdog_rebuild_promotes_wait_to_now_fallback() {
    use super::Opportunity;
    use super::slots::resolve_watchdog_rebuild_opportunity;

    let tick = Opportunity::Tick(crate::time::now());
    assert_eq!(resolve_watchdog_rebuild_opportunity(Opportunity::Wait, false), Opportunity::Now);
    assert_eq!(resolve_watchdog_rebuild_opportunity(Opportunity::Wait, true), Opportunity::Wait);
    assert_eq!(resolve_watchdog_rebuild_opportunity(tick, false), tick);
    assert_eq!(resolve_watchdog_rebuild_opportunity(Opportunity::Now, false), Opportunity::Now);
    assert_eq!(
        resolve_watchdog_rebuild_opportunity(Opportunity::UrgentNow, false),
        Opportunity::UrgentNow,
    );
}

#[test]
fn on_ca_tick_sets_and_drains_target_lagged_and_clears_on_reset() {
    use crate::platform::promotion::current_media_time;

    let cb = Callback::new(Arc::new(|| {}), host_clock_frequency());
    let p120 = 1.0 / 120.0;
    cb.arm_active();

    let now = current_media_time();
    // Lagged `targetTimestamp <= media_now` arms `target_lagged` once and drains cleanly.
    on_ca_tick(&cb, now - p120 - 0.001, now - 0.001, p120);
    assert!(cb.take_target_lagged());
    assert!(!cb.take_target_lagged(), "second drain must not double-count tick");

    // Future `targetTimestamp > media_now` clears `target_lagged`.
    on_ca_tick(&cb, now - 0.001, now + 0.050, p120);
    assert!(!cb.take_target_lagged());

    // Hard reset clears any pending `target_lagged` flag.
    on_ca_tick(&cb, now - p120 - 0.001, now - 0.001, p120);
    cb.reset();
    assert!(!cb.take_target_lagged());
}

#[test]
fn watchdog_cpu_work_preserved_across_wait_and_restored_with_phase_shift_on_unclaim() {
    use super::Opportunity;
    use super::slots::{restore_unclaimed_pacing_state, take_watchdog_cpu_work};
    use crate::platform::promotion::{FrameRateRange, ProMotionWatchdog, WATCHDOG_WEDGED_TICKS};

    let t0 = crate::time::now();
    let hw = Duration::from_nanos(1_000_000_000 / 120);
    let p60 = Duration::from_nanos(1_000_000_000 / 60);
    let r120 = FrameRateRange { minimum: 80.0, maximum: 120.0, preferred: 120.0 };
    let mut wd = ProMotionWatchdog::new();

    // Seed CPU work (as `Win::note_frame_submitted` does even after `Opportunity::Now`).
    let mut last_cpu_work = Some(Duration::from_millis(2));

    // Repeated `Opportunity::Wait` skipped ticks pass CPU work by copy without wiping it,
    // allowing the watchdog to accumulate all 6 consecutive wedged ticks and fire.
    for i in 0..u32::from(WATCHDOG_WEDGED_TICKS) {
        let (observed, taken) = take_watchdog_cpu_work(&mut last_cpu_work, Opportunity::Wait);
        assert_eq!(observed, Some(Duration::from_millis(2)));
        assert_eq!(taken, None);
        assert_eq!(last_cpu_work, Some(Duration::from_millis(2)));
        let should_rebuild = wd.observe(
            t0 + p60 * i,
            true,
            Some(r120),
            hw,
            Some(p60),
            observed,
            false,
        );
        assert_eq!(should_rebuild, i + 1 == u32::from(WATCHDOG_WEDGED_TICKS));
    }

    // Admitted opportunities (`Tick`, `Now`, `UrgentNow`) consume `last_cpu_work` and capture
    // `taken` for `unclaim()` restoration alongside `ca_phase_shift`.
    let mut ca_phase_shift = false;
    let prev_phase_shift = ca_phase_shift;
    ca_phase_shift = true;
    let (observed, taken) = take_watchdog_cpu_work(&mut last_cpu_work, Opportunity::Tick(t0));
    assert_eq!(observed, Some(Duration::from_millis(2)));
    assert_eq!(taken, Some(Duration::from_millis(2)));
    assert_eq!(last_cpu_work, None);

    restore_unclaimed_pacing_state(&mut ca_phase_shift, &mut last_cpu_work, prev_phase_shift, taken);
    assert!(!ca_phase_shift, "unclaim must restore pre-claim ca_phase_shift");
    assert_eq!(last_cpu_work, Some(Duration::from_millis(2)), "unclaim must restore last_cpu_work");

    // If a newer frame already recorded `last_cpu_work`, `unclaim()` does not overwrite it.
    let mut newer_cpu = Some(Duration::from_millis(4));
    restore_unclaimed_pacing_state(&mut ca_phase_shift, &mut newer_cpu, true, taken);
    assert!(ca_phase_shift);
    assert_eq!(newer_cpu, Some(Duration::from_millis(4)));
}

#[test]
fn display_link_stats_records_watchdog_rebuilds_phase_shifts_and_signed_lead_gauges() {
    use super::DisplayLinkStats;

    let mut base = DisplayLinkStats::default();
    base.record_watchdog_rebuild();
    base.record_tick_sample(true, 350, 1_500, Some(8_333));

    let mut latest = DisplayLinkStats::default();
    latest.record_watchdog_rebuild();
    latest.record_watchdog_rebuild();
    latest.record_tick_sample(true, 220, -700, Some(8_334));
    latest.record_tick_sample(false, 180, 7_800, None);

    let combined = base.saturating_add(latest);
    let snap = combined.to_snapshot(9, Duration::from_micros(8_333), Duration::from_micros(8_333));
    assert_eq!(snap.watchdog_rebuilds, 3);
    assert_eq!(snap.ca_target_phase_shifts, 2);
    assert_eq!(snap.last_tick_age_us, 180);
    assert_eq!(snap.last_raw_lead_us, 7_800);
    assert_eq!(snap.last_tick_interval_us, 8_334);
}

#[test]
fn legacy_watchdog_blocks_cpu_overrun_and_shares_promotion_cooldown() {
    use super::slots::admit_legacy_watchdog_rebuild;
    use crate::platform::promotion::{FrameRateRange, ProMotionWatchdog, WATCHDOG_COOLDOWNS, WATCHDOG_WEDGED_TICKS};

    let t0 = crate::time::now();
    let hw = Duration::from_nanos(1_000_000_000 / 120); // 8.333 ms
    let p60 = Duration::from_nanos(1_000_000_000 / 60);
    let r120 = FrameRateRange { minimum: 80.0, maximum: 120.0, preferred: 120.0 };
    let mut wd = ProMotionWatchdog::new();

    // CPU overrun (`work >= hw_period`) and missing CPU work (`None`) suppress legacy 12-tick
    // watchdog rebuilds without advancing backoff, matching `ProMotionWatchdog::observe`.
    let cpu_fast = Some(Duration::from_millis(2));
    assert!(!admit_legacy_watchdog_rebuild(&mut wd, t0, hw, None, true));
    assert!(!admit_legacy_watchdog_rebuild(&mut wd, t0, hw, Some(hw), true));
    assert!(!admit_legacy_watchdog_rebuild(&mut wd, t0, hw, Some(Duration::from_millis(12)), true));
    assert_eq!(wd.backoff_step(), 0);
    assert!(!wd.in_cooldown(t0));

    // With a confirmed `< hw_period` CPU sample, an admitted legacy rebuild advances the shared
    // cooldown clock so neither watchdog can fire again before `WATCHDOG_COOLDOWNS[0]` (1 s).
    assert!(admit_legacy_watchdog_rebuild(&mut wd, t0, hw, cpu_fast, true));
    assert_eq!(wd.backoff_step(), 1);
    assert!(wd.in_cooldown(t0 + WATCHDOG_COOLDOWNS[0] - Duration::from_millis(1)));

    let mid_cooldown = t0 + Duration::from_millis(500);
    assert!(!admit_legacy_watchdog_rebuild(&mut wd, mid_cooldown, hw, cpu_fast, true));
    assert!(!admit_legacy_watchdog_rebuild(&mut wd, mid_cooldown, hw, None, true));
    for _ in 0..WATCHDOG_WEDGED_TICKS {
        assert!(!wd.observe(mid_cooldown, true, Some(r120), hw, Some(p60), cpu_fast, false));
    }

    // Once cooldown expires, a `ProMotionWatchdog` rebuild arms the 2 s tier, which also blocks
    // the legacy watchdog until 2 s elapses; missing CPU work still cannot trigger it afterward.
    let t1 = t0 + WATCHDOG_COOLDOWNS[0];
    assert!(wd.observe(t1, true, Some(r120), hw, Some(p60), cpu_fast, false));
    assert_eq!(wd.backoff_step(), 2);
    assert!(!admit_legacy_watchdog_rebuild(
        &mut wd,
        t1 + WATCHDOG_COOLDOWNS[1] - Duration::from_millis(1),
        hw,
        cpu_fast,
        true,
    ));
    assert!(!admit_legacy_watchdog_rebuild(&mut wd, t1 + WATCHDOG_COOLDOWNS[1], hw, None, true));
    assert!(admit_legacy_watchdog_rebuild(&mut wd, t1 + WATCHDOG_COOLDOWNS[1], hw, cpu_fast, true));
    assert_eq!(wd.backoff_step(), 3);
}

#[test]
fn resolve_ca_tick_exact_16_period_boundary_and_ancient_phase_alignment() {
    use crate::platform::promotion::resolve_ca_tick;

    // Use exact binary-representable period `1/128 s` (`7_812_500 ns`, `min_lead = 1_953_125 ns`,
    // `16 * hw = 0.125 s`) so exact 16-period boundary has zero IEEE-754 rounding ambiguity.
    let hw = Duration::from_nanos(7_812_500);
    let hw_secs = hw.as_secs_f64();
    let min_lead = hw / 4;
    let min_lead_secs = min_lead.as_secs_f64();
    let t0 = crate::time::now();
    let media_now = 512.0_f64;
    let raw_fired = (media_now - 0.000_2).to_bits();

    // Exact `deficit == 16 * hw_secs` advances 16 periods (not 17), landing on `min_lead`.
    let raw_16 = media_now + min_lead_secs - 16.0 * hw_secs;
    let mut phase_shift = false;
    let res_16 = resolve_ca_tick(t0, media_now, raw_16.to_bits(), raw_fired, hw, false, false, &mut phase_shift);
    assert!(res_16.phase_shifted && !res_16.stale);
    assert_eq!(res_16.target.unwrap().saturating_duration_since(t0), min_lead);

    // Just past 16 periods (`deficit = 16 * hw + 1 ms`) stays VSync-phase-aligned (17 periods from
    // `raw_16_plus`, landing on `min_lead + hw - 1 ms`).
    let raw_16_plus = raw_16 - 0.001;
    let res_17 = resolve_ca_tick(t0, media_now, raw_16_plus.to_bits(), raw_fired, hw, false, false, &mut phase_shift);
    assert!(res_17.phase_shifted && !res_17.stale);
    let expected_17 = min_lead + hw - Duration::from_millis(1);
    assert!(res_17.target.unwrap().saturating_duration_since(t0).abs_diff(expected_17) <= Duration::from_micros(1));

    // Ancient finite timestamp (> 1,280 periods behind) preserves VSync phase alignment across ticks.
    let raw_anc_0 = media_now - 10.0 - 0.003;
    let raw_anc_1 = (media_now + hw_secs) - 10.0 - 0.003;
    let anc_0 = resolve_ca_tick(t0, media_now, raw_anc_0.to_bits(), raw_fired, hw, false, false, &mut phase_shift);
    let anc_1 = resolve_ca_tick(
        t0 + hw,
        media_now + hw_secs,
        raw_anc_1.to_bits(),
        (media_now + hw_secs - 0.000_2).to_bits(),
        hw,
        false,
        false,
        &mut phase_shift,
    );
    assert!(anc_0.phase_shifted && !anc_0.stale && anc_1.phase_shifted && !anc_1.stale);
    let lead_0 = anc_0.target.unwrap().saturating_duration_since(t0);
    assert!(lead_0 >= min_lead && lead_0 <= min_lead + hw);
    let step_dt = anc_1.target.unwrap().saturating_duration_since(anc_0.target.unwrap());
    assert!(step_dt.abs_diff(hw) <= Duration::from_micros(1));

    // Real 120 Hz period at both short (`1000.0 s`) and 28-day (`2_419_200.0 s`) macOS uptimes:
    // exact 16-period deficit advances 16 periods (not 17) while `deficit == 0.0` still advances 1.
    let hw120 = Duration::from_nanos(1_000_000_000 / 120);
    let hw120_secs = hw120.as_secs_f64();
    let min120 = hw120 / 4;
    let min120_secs = min120.as_secs_f64();
    for m_now in [1_000.0_f64, 2_419_200.0_f64] {
        let fired = (m_now - 0.000_2).to_bits();
        let raw120_16 = m_now + min120_secs - 16.0 * hw120_secs;
        let mut ps120 = false;
        let r120_16 = resolve_ca_tick(t0, m_now, raw120_16.to_bits(), fired, hw120, false, false, &mut ps120);
        assert!(r120_16.phase_shifted && !r120_16.stale);
        assert!(r120_16.target.unwrap().saturating_duration_since(t0).abs_diff(min120) <= Duration::from_micros(1));

        let raw120_zero = m_now + min120_secs;
        let r120_0 = resolve_ca_tick(t0, m_now, raw120_zero.to_bits(), fired, hw120, false, false, &mut ps120);
        assert!(r120_0.phase_shifted && !r120_0.stale);
        assert!(
            r120_0.target.unwrap().saturating_duration_since(t0).abs_diff(min120 + hw120)
                <= Duration::from_micros(1)
        );
    }
}
