use crate::window::Win32ClockKind;

use super::*;

#[test]
fn win10_vs_win11_backend_selection_and_copy_ring_capability() {
    // Windows 10 builds (< 22_000) and unknown builds always select DxgiVblankFallback.
    for build in [None, Some(10_240), Some(18_362), Some(19_045), Some(21_999)] {
        assert_eq!(
            select_backend_for_build(build, false),
            Win32ClockKind::DxgiVblankFallback
        );
        assert_eq!(
            select_backend_for_build(build, true),
            Win32ClockKind::DxgiVblankFallback,
            "build {build:?} < 22_000 must stay on DxgiVblankFallback"
        );
    }
    // Windows 11 (>= 22_000) selects DcompCompositorClock when export is present, else fallback.
    for build in [Some(22_000), Some(22_621), Some(26_100)] {
        assert_eq!(
            select_backend_for_build(build, true),
            Win32ClockKind::DcompCompositorClock
        );
        assert_eq!(
            select_backend_for_build(build, false),
            Win32ClockKind::DxgiVblankFallback
        );
    }
    assert!(Win32ClockKind::DcompCompositorClock.is_available());
    assert!(Win32ClockKind::DcompCompositorClock.allows_preserving_copy_ring());
    assert!(Win32ClockKind::DxgiVblankFallback.is_available());
    assert!(
        !Win32ClockKind::DxgiVblankFallback.allows_preserving_copy_ring(),
        "Win10 scanout WaitForVBlank must never allow CopyRingTarget::Preserving"
    );
    assert!(!Win32ClockKind::None.is_available());
    assert!(!Win32ClockKind::None.allows_preserving_copy_ring());
}

#[test]
fn qpc_period_floor_prevents_zero_us_spin_on_immediate_wait_for_vblank_return() {
    let freq = 10_000_000i64; // 10 MHz standard Windows QPC frequency
    let period_60 = 16_667u64;
    let period_144 = 6_944u64;

    // First call after idle wake returning in 0 us or 100 us (DPMS sleep / locked / RDP).
    assert_eq!(
        evaluate_period_floor(None, 1_000_000, 1_000_000, freq, period_60),
        PeriodFloorAction::SleepFloor { remaining_ms: 17 }
    );
    assert_eq!(
        evaluate_period_floor(None, 1_000_000, 1_001_000, freq, period_60),
        PeriodFloorAction::SleepFloor { remaining_ms: 17 }
    );
    assert_eq!(
        evaluate_period_floor(None, 1_000_000, 1_000_000, freq, period_144),
        PeriodFloorAction::SleepFloor { remaining_ms: 7 }
    );

    // Steady-state call returning in 0 us, 50 us, or 2 ms (< 75% of 16.67 ms): sleeps remainder.
    assert_eq!(
        evaluate_period_floor(Some(1_000_000), 1_000_000, 1_000_000, freq, period_60),
        PeriodFloorAction::SleepFloor { remaining_ms: 17 }
    );
    assert_eq!(
        evaluate_period_floor(Some(1_000_000), 1_000_000, 1_000_500, freq, period_60),
        PeriodFloorAction::SleepFloor { remaining_ms: 17 }
    );
    assert_eq!(
        evaluate_period_floor(Some(1_000_000), 1_000_000, 1_020_000, freq, period_60),
        PeriodFloorAction::SleepFloor { remaining_ms: 15 }
    );

    // Invalid QPC frequency or backwards QPC timestamp fails closed to SleepFloor (never spins).
    assert_eq!(
        evaluate_period_floor(Some(1_000_000), 1_000_000, 1_200_000, 0, period_60),
        PeriodFloorAction::SleepFloor { remaining_ms: 17 }
    );
    assert_eq!(
        evaluate_period_floor(Some(2_000_000), 1_000_000, 1_500_000, freq, period_60),
        PeriodFloorAction::SleepFloor { remaining_ms: 17 }
    );
    // Out-of-range bogus period falls back to FALLBACK_PERIOD_US (~60 Hz, 17 ms).
    assert_eq!(
        evaluate_period_floor(Some(1_000_000), 1_000_000, 1_000_000, freq, 0),
        PeriodFloorAction::SleepFloor { remaining_ms: 17 }
    );
    assert_eq!(
        evaluate_period_floor(Some(1_000_000), 1_000_000, 1_000_000, freq, 5_000_000),
        PeriodFloorAction::SleepFloor { remaining_ms: 17 }
    );
}

#[test]
fn qpc_period_floor_allows_normal_vsync_spacing_without_extra_sleep() {
    let freq = 10_000_000i64; // 10 ticks per microsecond

    // First call after idle wake that genuinely blocked on hardware vsync (3 ms at 60 Hz, 1 ms at 144 Hz).
    assert_eq!(
        evaluate_period_floor(None, 1_000_000, 1_030_000, freq, 16_667),
        PeriodFloorAction::TickNow
    );
    assert_eq!(
        evaluate_period_floor(None, 1_000_000, 1_010_000, freq, 6_944),
        PeriodFloorAction::TickNow
    );

    // Normal steady-state hardware vsync intervals across 60 Hz, 144 Hz, and 240 Hz.
    assert_eq!(
        evaluate_period_floor(Some(1_000_000), 1_000_500, 1_165_000, freq, 16_667),
        PeriodFloorAction::TickNow
    );
    assert_eq!(
        evaluate_period_floor(Some(1_000_000), 1_000_200, 1_068_000, freq, 6_944),
        PeriodFloorAction::TickNow
    );
    assert_eq!(
        evaluate_period_floor(Some(1_000_000), 1_000_100, 1_040_000, freq, 4_167),
        PeriodFloorAction::TickNow
    );
}

#[test]
fn dwm_period_validation_and_mixed_refresh_secondary_monitor_floor() {
    let freq = 10_000_000i64;

    // Valid qpcRefreshPeriod (59.94 Hz = 166,833 ticks @ 10 MHz -> 16,683 us).
    assert_eq!(
        dwm_period_us_from_raw(freq, 166_833, 60_000, 1_001),
        Some(16_683)
    );
    // Rejects bogus 29 us qpcRefreshPeriod and falls back to rateRefresh.
    assert_eq!(dwm_period_us_from_raw(freq, 290, 60, 1), Some(16_666));
    // Rejects zero/invalid DWM timing (DPMS/RDP).
    assert_eq!(dwm_period_us_from_raw(freq, 0, 0, 0), None);
    assert_eq!(dwm_period_us_from_raw(0, 166_667, 0, 1), None);

    // Same refresh rate (60 Hz output vs 59.94 Hz DWM): keeps fractional DWM precision.
    assert_eq!(resolve_period_floor_us(Some(60), Some(16_683)), 16_683);

    // Mixed-refresh Win10 setup: 144 Hz / 240 Hz secondary monitor with 60 Hz primary DWM
    // MUST use the secondary output's period so it is never throttled to 60 Hz!
    assert_eq!(resolve_period_floor_us(Some(144), Some(16_667)), 6_944);
    assert_eq!(resolve_period_floor_us(Some(240), Some(16_667)), 4_166);

    // RDP/DPMS sentinel output_hz (0 or 1) falls back to valid DWM period, then FALLBACK_PERIOD_US.
    assert_eq!(resolve_period_floor_us(Some(0), Some(16_667)), 16_667);
    assert_eq!(resolve_period_floor_us(Some(1), None), FALLBACK_PERIOD_US);
    assert_eq!(resolve_period_floor_us(None, None), FALLBACK_PERIOD_US);
}

#[test]
fn per_hmonitor_output_selection_and_rebind_state_machine() {
    let mon_primary_60 = MonitorKey::from_raw(0x1001);
    let mon_secondary_144 = MonitorKey::from_raw(0x2002);
    let mon_missing = MonitorKey::from_raw(0x9999);

    let outputs = [
        (mon_primary_60, true),
        (mon_secondary_144, true),
        (MonitorKey::from_raw(0x3003), false),
    ];
    assert_eq!(select_output_index(&outputs, mon_primary_60), Some(0));
    assert_eq!(select_output_index(&outputs, mon_secondary_144), Some(1));
    assert_eq!(select_output_index(&outputs, MonitorKey::PRIMARY), Some(0));
    assert_eq!(select_output_index(&outputs, mon_missing), Some(0));
    assert_eq!(select_output_index(&[], mon_primary_60), None);

    let mut state = OutputBindingState::new();
    assert!(!state.is_bound());
    assert_eq!(
        state.prepare_wait(mon_primary_60, 0, false),
        BindAction::Rebind(RebindReason::Initial)
    );

    // Bind to primary 60 Hz output at display epoch 0.
    state.mark_bound(mon_primary_60, 0);
    assert!(state.is_bound());
    assert_eq!(state.bound_monitor(), mon_primary_60);
    assert_eq!(state.bound_epoch(), 0);
    assert_eq!(
        state.prepare_wait(mon_primary_60, 0, true),
        BindAction::UseExisting
    );

    // Moving window to secondary 144 Hz HMONITOR forces MonitorChanged rebind.
    assert_eq!(
        state.prepare_wait(mon_secondary_144, 0, true),
        BindAction::Rebind(RebindReason::MonitorChanged)
    );
    state.mark_bound(mon_secondary_144, 0);
    assert_eq!(
        state.prepare_wait(mon_secondary_144, 0, true),
        BindAction::UseExisting
    );

    // WM_DISPLAYCHANGE bumps display epoch -> DisplayChangeEpoch rebind.
    assert_eq!(
        state.prepare_wait(mon_secondary_144, 1, true),
        BindAction::Rebind(RebindReason::DisplayChangeEpoch)
    );
    state.mark_bound(mon_secondary_144, 1);

    // Stale IDXGIFactory1 (`IsCurrent() == FALSE`) -> FactoryStale rebind.
    assert_eq!(
        state.prepare_wait(mon_secondary_144, 1, false),
        BindAction::Rebind(RebindReason::FactoryStale)
    );

    // DXGI timeout preserves binding while device-removed / mode-change errors force DxgiError rebind.
    assert_eq!(
        state.on_wait_hresult(HR_DXGI_ERROR_WAIT_TIMEOUT),
        DxgiWaitOutcome::Timeout
    );
    assert!(state.is_bound());

    for err_hr in [
        HR_DXGI_ERROR_DEVICE_REMOVED,
        HR_DXGI_ERROR_DEVICE_RESET,
        HR_DXGI_ERROR_MODE_CHANGE_IN_PROGRESS,
        HR_DXGI_ERROR_ACCESS_LOST,
        HR_DXGI_ERROR_SESSION_DISCONNECTED,
        HR_DXGI_ERROR_INVALID_CALL,
        HR_DXGI_ERROR_NOT_FOUND,
        HR_DXGI_ERROR_UNSUPPORTED,
    ] {
        state.mark_bound(mon_secondary_144, 1);
        assert_eq!(state.on_wait_hresult(err_hr), DxgiWaitOutcome::ErrorRebind);
        assert!(!state.is_bound());
        assert_eq!(
            state.prepare_wait(mon_secondary_144, 1, true),
            BindAction::Rebind(RebindReason::DxgiError)
        );
    }

    // Parking at 0 subscribers releases cached binding so next wake re-binds fresh.
    state.mark_bound(mon_secondary_144, 1);
    state.on_park();
    assert!(!state.is_bound());
    assert_eq!(
        state.prepare_wait(mon_secondary_144, 1, true),
        BindAction::Rebind(RebindReason::Initial)
    );
}

#[test]
fn immediate_dxgi_timeout_applies_interruptible_period_floor_backoff() {
    let freq = 10_000_000i64; // 10 ticks per us

    // 0 us and 100 us immediate DXGI_ERROR_WAIT_TIMEOUT returns must apply a period-floor backoff.
    assert_eq!(
        evaluate_timeout_backoff_ms(1_000_000, 1_000_000, freq, 16_667),
        Some(17)
    );
    assert_eq!(
        evaluate_timeout_backoff_ms(1_000_000, 1_001_000, freq, 6_944),
        Some(7)
    );
    // Invalid QPC freq or bogus period fails closed to a bounded fallback floor (never 0 us spin).
    assert_eq!(
        evaluate_timeout_backoff_ms(1_000_000, 1_000_000, 0, 16_667),
        Some(17)
    );
    assert_eq!(
        evaluate_timeout_backoff_ms(1_000_000, 1_000_000, freq, 0),
        Some(17)
    );
    // Genuine long timeout (>= 75% of refresh period) needs no redundant extra sleep.
    assert_eq!(
        evaluate_timeout_backoff_ms(1_000_000, 1_165_000, freq, 16_667),
        None
    );
}

#[test]
fn stalled_vblank_helper_times_out_within_budget_and_recovers_after_unblock() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct NoopDone;
    impl DoneSignal for NoopDone {
        fn signal_done(&self) {}
    }

    let core = ProbeCore::new(NoopDone);
    let stall_gate = Arc::new((Mutex::new(true), Condvar::new()));
    let probe_calls = Arc::new(AtomicUsize::new(0));
    let releases = Arc::new(AtomicUsize::new(0));
    let helper_entered = Arc::new(AtomicBool::new(false));

    let helper_core = Arc::clone(&core);
    let helper_gate = Arc::clone(&stall_gate);
    let helper_calls = Arc::clone(&probe_calls);
    let helper_releases = Arc::clone(&releases);
    let helper_entered_flag = Arc::clone(&helper_entered);

    let handle = std::thread::Builder::new()
        .name("test-vblank-probe".into())
        .spawn(move || {
            run_probe_helper(
                helper_core,
                (),
                move |(), epoch| {
                    helper_calls.fetch_add(1, Ordering::AcqRel);
                    helper_entered_flag.store(true, Ordering::Release);
                    let mut stalled = helper_gate.0.lock().unwrap();
                    while *stalled {
                        stalled = helper_gate.1.wait(stalled).unwrap();
                    }
                    if epoch == 2 {
                        return ProbeResult::BindFailed;
                    }
                    ProbeResult::Completed {
                        hr: 0,
                        call_start_qpc: 1_000_000,
                        call_end_qpc: 1_166_670,
                        output_hz: Some(60),
                    }
                },
                move |()| {
                    helper_releases.fetch_add(1, Ordering::AcqRel);
                },
            );
        })
        .expect("spawn test probe helper");

    // 1. Stalled WaitForVBlank returns TimedOut within budget instead of hanging uninterruptibly.
    core.start_or_reuse_request(0, || {});
    assert_eq!(core.wait_bounded_condvar(25), BoundedProbeWait::TimedOut);

    // 2. Subsequent wait while still stalled reuses the in-flight probe (no duplicate WaitForVBlank).
    core.start_or_reuse_request(0, || {});
    assert_eq!(core.wait_bounded_condvar(25), BoundedProbeWait::TimedOut);
    assert!(helper_entered.load(Ordering::Acquire));
    assert_eq!(probe_calls.load(Ordering::Acquire), 1);

    // 3. Control event interrupts immediately even while helper is still stalled.
    core.signal_control_flag();
    assert_eq!(
        core.wait_bounded_condvar(5_000),
        BoundedProbeWait::ControlSignaled
    );

    // 4. Parking requests release; when the stalled driver finally unblocks, stale result is
    //    discarded and cached DXGI interfaces are released cleanly.
    core.request_release();
    {
        let mut stalled = stall_gate.0.lock().unwrap();
        *stalled = false;
        stall_gate.1.notify_all();
    }
    let deadline = crate::time::now() + std::time::Duration::from_secs(3);
    while releases.load(Ordering::Acquire) == 0 && crate::time::now() < deadline {
        std::thread::yield_now();
    }
    assert!(
        releases.load(Ordering::Acquire) >= 1,
        "unblocked helper must release cached DXGI output when parked while stalled"
    );

    // 5. After recovery, fresh requests complete normally.
    core.reset_control_flag();
    core.start_or_reuse_request(1, || {});
    assert_eq!(
        core.wait_bounded_condvar(3_000),
        BoundedProbeWait::Ready(ProbeResult::Completed {
            hr: 0,
            call_start_qpc: 1_000_000,
            call_end_qpc: 1_166_670,
            output_hz: Some(60),
        })
    );
    assert_eq!(probe_calls.load(Ordering::Acquire), 2);

    // 6. Bind failures propagate cleanly as Ready(ProbeResult::BindFailed).
    core.start_or_reuse_request(2, || {});
    assert_eq!(
        core.wait_bounded_condvar(3_000),
        BoundedProbeWait::Ready(ProbeResult::BindFailed)
    );

    core.shutdown();
    handle.join().expect("join test probe helper");
}

#[test]
fn sleep_budget_cap_never_overshoots_timeout_ms() {
    assert_eq!(cap_sleep_to_timeout_budget(17, 0, 50), 17);
    assert_eq!(cap_sleep_to_timeout_budget(100, 0, 50), 50);
    assert_eq!(cap_sleep_to_timeout_budget(17, 45, 50), 5);
    assert_eq!(cap_sleep_to_timeout_budget(17, 50, 50), 0);
    assert_eq!(cap_sleep_to_timeout_budget(17, 80, 50), 0);
}

#[test]
fn park_after_unread_completed_probe_releases_dxgi_state_immediately() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingDone(Arc<AtomicUsize>);
    impl DoneSignal for CountingDone {
        fn signal_done(&self) {
            self.0.fetch_add(1, Ordering::AcqRel);
        }
    }

    let done_count = Arc::new(AtomicUsize::new(0));
    let releases = Arc::new(AtomicUsize::new(0));
    let core = ProbeCore::new(CountingDone(Arc::clone(&done_count)));
    let helper_core = Arc::clone(&core);
    let helper_releases = Arc::clone(&releases);

    let handle = std::thread::Builder::new()
        .name("test-vblank-unread-release".into())
        .spawn(move || {
            run_probe_helper(
                helper_core,
                (),
                |(), _epoch| ProbeResult::Completed {
                    hr: 0,
                    call_start_qpc: 1_000_000,
                    call_end_qpc: 1_166_670,
                    output_hz: Some(60),
                },
                move |()| {
                    helper_releases.fetch_add(1, Ordering::AcqRel);
                },
            );
        })
        .expect("spawn test probe helper");

    // Start a probe and let the helper finish it, leaving `result = Some(...)` unread
    // (simulating `ControlSignaled` winning the race before `take_ready()`).
    core.start_or_reuse_request(0, || {});
    let deadline = crate::time::now() + std::time::Duration::from_secs(3);
    while done_count.load(Ordering::Acquire) == 0 && crate::time::now() < deadline {
        std::thread::yield_now();
    }
    assert_eq!(done_count.load(Ordering::Acquire), 1);

    // Parking requests release without consuming the unread result: helper must clear it and
    // release cached DXGI state immediately without waiting for another subscriber.
    core.request_release();
    let deadline = crate::time::now() + std::time::Duration::from_secs(3);
    while releases.load(Ordering::Acquire) == 0 && crate::time::now() < deadline {
        std::thread::yield_now();
    }
    assert!(
        releases.load(Ordering::Acquire) >= 1,
        "helper must release cached DXGI state immediately even with an unread completed probe"
    );

    core.shutdown();
    handle.join().expect("join test probe helper");
}