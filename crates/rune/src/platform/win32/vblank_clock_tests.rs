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
