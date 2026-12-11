use super::*;

#[test]
fn mac_normal_sleep_and_wake_emits_twice_in_either_notification_order() {
    // Order A: WillSleep -> DidWake (display awake) -> ScreensDidWake
    let mut state = MacWakeState::default();
    assert_eq!(step_mac(&mut state, MacSignal::WillSleep), Some(PowerEvent::WillSleep));
    assert_eq!(
        step_mac(&mut state, MacSignal::DidWake { display_asleep: false }),
        Some(PowerEvent::DidWake { user: true }),
    );
    assert_eq!(step_mac(&mut state, MacSignal::ScreensDidWake), None);
    assert_eq!(state, MacWakeState::Awake);

    // Order B: WillSleep -> ScreensDidWake -> DidWake (even if display query lagged)
    let mut state = MacWakeState::default();
    assert_eq!(step_mac(&mut state, MacSignal::WillSleep), Some(PowerEvent::WillSleep));
    assert_eq!(step_mac(&mut state, MacSignal::ScreensDidWake), None);
    assert_eq!(
        step_mac(&mut state, MacSignal::DidWake { display_asleep: true }),
        Some(PowerEvent::DidWake { user: true }),
    );
    assert_eq!(state, MacWakeState::Awake);
}

#[test]
fn mac_dark_wake_distinguishes_background_wake_and_upgrades_when_screens_wake() {
    let mut state = MacWakeState::default();
    assert_eq!(step_mac(&mut state, MacSignal::WillSleep), Some(PowerEvent::WillSleep));
    // Dark wake (Power Nap): displays stay asleep.
    assert_eq!(
        step_mac(&mut state, MacSignal::DidWake { display_asleep: true }),
        Some(PowerEvent::DidWake { user: false }),
    );
    assert_eq!(state, MacWakeState::DarkAwake);
    // Going back to sleep without user ever returning.
    assert_eq!(step_mac(&mut state, MacSignal::WillSleep), Some(PowerEvent::WillSleep));
    // Second dark wake, then user opens the lid and wakes the screens.
    assert_eq!(
        step_mac(&mut state, MacSignal::DidWake { display_asleep: true }),
        Some(PowerEvent::DidWake { user: false }),
    );
    assert_eq!(
        step_mac(&mut state, MacSignal::ScreensDidWake),
        Some(PowerEvent::DidWake { user: true }),
    );
    assert_eq!(state, MacWakeState::Awake);
    // Display idle sleep/wake while machine never slept must not emit a bogus DidWake.
    assert_eq!(step_mac(&mut state, MacSignal::ScreensDidWake), None);
}

#[test]
fn mac_screen_lock_and_unlock_map_independently_of_wake_state() {
    let mut state = MacWakeState::Awake;
    assert_eq!(step_mac(&mut state, MacSignal::ScreenLocked), Some(PowerEvent::ScreenLocked));
    assert_eq!(step_mac(&mut state, MacSignal::ScreenUnlocked), Some(PowerEvent::ScreenUnlocked));
    assert_eq!(state, MacWakeState::Awake);
}

#[test]
fn mac_session_active_and_inactive_map_independently_of_wake_state() {
    for initial in [
        MacWakeState::Awake,
        MacWakeState::Sleeping,
        MacWakeState::WakingUser,
        MacWakeState::DarkAwake,
    ] {
        let mut state = initial;
        assert_eq!(
            step_mac(&mut state, MacSignal::SessionInactive),
            Some(PowerEvent::SessionInactive),
        );
        assert_eq!(state, initial);
        assert_eq!(
            step_mac(&mut state, MacSignal::SessionActive),
            Some(PowerEvent::SessionActive),
        );
        assert_eq!(state, initial);
    }
}

#[cfg(target_os = "macos")]
#[test]
#[allow(unsafe_code)]
fn mac_power_watch_observes_session_notifications_and_removes_on_drop() {
    use std::sync::{Arc, Mutex};

    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::NSString;

    let center_cls = AnyClass::get(c"NSNotificationCenter").expect("NSNotificationCenter class");
    // SAFETY: `NSNotificationCenter` is a Foundation class whose `+new` returns a fresh retained instance.
    let center: Retained<AnyObject> = unsafe { msg_send![center_cls, new] };
    let events: Arc<Mutex<Vec<PowerEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let events_cb = events.clone();

    let watch = macos::MacPowerWatch::from_centers(
        Some(center.clone()),
        None,
        Arc::new(move |ev| events_cb.lock().unwrap().push(ev)),
    )
    .expect("create macOS power watch on test notification center");

    let post = |name: &str| {
        let ns_name = NSString::from_str(name);
        // SAFETY: `center` is a live `NSNotificationCenter` owned by this test; posting with a
        // null sender delivers synchronously to observers registered with `queue: nil`.
        unsafe {
            let _: () = msg_send![
                &*center,
                postNotificationName: &*ns_name,
                object: std::ptr::null::<AnyObject>()
            ];
        }
    };

    post("NSWorkspaceSessionDidResignActiveNotification");
    post("NSWorkspaceSessionDidBecomeActiveNotification");
    assert_eq!(
        *events.lock().unwrap(),
        vec![PowerEvent::SessionInactive, PowerEvent::SessionActive],
    );

    drop(watch);
    post("NSWorkspaceSessionDidBecomeActiveNotification");
    post("NSWorkspaceSessionDidResignActiveNotification");
    assert_eq!(
        *events.lock().unwrap(),
        vec![PowerEvent::SessionInactive, PowerEvent::SessionActive],
        "observers must be removed when MacPowerWatch is dropped",
    );
}

#[test]
fn windows_power_broadcast_distinguishes_dark_and_user_wake_without_duplicates() {
    // 1. User wake: Suspend -> ResumeAutomatic(automatic=false) -> ResumeSuspend (deduped).
    let mut state = WinWakeState::default();
    assert_eq!(
        step_win_power(&mut state, WIN_PBT_APMSUSPEND, || unreachable!()),
        Some(PowerEvent::WillSleep),
    );
    assert_eq!(
        step_win_power(&mut state, WIN_PBT_APMRESUMEAUTOMATIC, || false),
        Some(PowerEvent::DidWake { user: true }),
    );
    assert_eq!(
        step_win_power(&mut state, WIN_PBT_APMRESUMESUSPEND, || unreachable!()),
        None,
        "paired PBT_APMRESUMESUSPEND after user PBT_APMRESUMEAUTOMATIC must not duplicate DidWake",
    );
    assert_eq!(state, WinWakeState::Awake);

    // 2. Dark wake followed by user returning later via PBT_APMRESUMESUSPEND.
    assert_eq!(
        step_win_power(&mut state, WIN_PBT_APMSUSPEND, || unreachable!()),
        Some(PowerEvent::WillSleep),
    );
    assert_eq!(
        step_win_power(&mut state, WIN_PBT_APMRESUMEAUTOMATIC, || true),
        Some(PowerEvent::DidWake { user: false }),
    );
    assert_eq!(state, WinWakeState::DarkAwake);
    assert_eq!(
        step_win_power(&mut state, WIN_PBT_APMRESUMESUSPEND, || unreachable!()),
        Some(PowerEvent::DidWake { user: true }),
    );
    assert_eq!(state, WinWakeState::Awake);

    // 3. Standalone PBT_APMRESUMESUSPEND without preceding automatic message still wakes user.
    assert_eq!(
        step_win_power(&mut state, WIN_PBT_APMRESUMESUSPEND, || unreachable!()),
        Some(PowerEvent::DidWake { user: true }),
    );
    // Unknown power broadcast codes are ignored.
    assert_eq!(step_win_power(&mut state, 0x000A, || unreachable!()), None);
}

#[test]
fn windows_session_change_maps_lock_and_unlock_only() {
    assert_eq!(map_win_session_change(WIN_WTS_SESSION_LOCK), Some(PowerEvent::ScreenLocked));
    assert_eq!(map_win_session_change(WIN_WTS_SESSION_UNLOCK), Some(PowerEvent::ScreenUnlocked));
    assert_eq!(map_win_session_change(0x1), None);
}

#[test]
fn linux_logind_prepare_for_sleep_and_locked_hint_map_cleanly() {
    assert_eq!(map_logind_prepare_for_sleep(true), PowerEvent::WillSleep);
    assert_eq!(map_logind_prepare_for_sleep(false), PowerEvent::DidWake { user: true });

    let mut last_locked = None;
    assert_eq!(step_logind_locked_hint(&mut last_locked, true), Some(PowerEvent::ScreenLocked));
    assert_eq!(step_logind_locked_hint(&mut last_locked, true), None);
    assert_eq!(step_logind_locked_hint(&mut last_locked, false), Some(PowerEvent::ScreenUnlocked));
    assert_eq!(step_logind_locked_hint(&mut last_locked, false), None);
}

#[cfg(target_os = "windows")]
#[test]
#[allow(unsafe_code)]
fn win32_power_watch_receives_power_broadcast_and_session_lock_messages() {
    use std::sync::{Arc, Mutex};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SendMessageW, WM_POWERBROADCAST, WM_WTSSESSION_CHANGE,
    };

    let events: Arc<Mutex<Vec<PowerEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let events_cb = events.clone();
    // Simulate automatic wake probe returning true on PBT_APMRESUMEAUTOMATIC.
    let watch = win32::Win32PowerWatch::new_with_probe(
        Arc::new(move |ev| events_cb.lock().unwrap().push(ev)),
        || true,
    )
    .expect("create hidden Win32 power watch window");

    // SAFETY: `watch.hwnd()` is a live window owned by this thread.
    unsafe {
        SendMessageW(watch.hwnd(), WM_POWERBROADCAST, WIN_PBT_APMSUSPEND, 0);
        SendMessageW(watch.hwnd(), WM_POWERBROADCAST, WIN_PBT_APMRESUMEAUTOMATIC, 0);
        SendMessageW(watch.hwnd(), WM_POWERBROADCAST, WIN_PBT_APMRESUMESUSPEND, 0);
        SendMessageW(watch.hwnd(), WM_WTSSESSION_CHANGE, WIN_WTS_SESSION_LOCK, 0);
        SendMessageW(watch.hwnd(), WM_WTSSESSION_CHANGE, WIN_WTS_SESSION_UNLOCK, 0);
    }
    assert_eq!(
        *events.lock().unwrap(),
        vec![
            PowerEvent::WillSleep,
            PowerEvent::DidWake { user: false },
            PowerEvent::DidWake { user: true },
            PowerEvent::ScreenLocked,
            PowerEvent::ScreenUnlocked,
        ],
    );

    // Interactive wake (IsSystemResumeAutomatic == false) emits DidWake { user: true } once.
    events.lock().unwrap().clear();
    let events_cb = events.clone();
    let user_watch = win32::Win32PowerWatch::new_with_probe(
        Arc::new(move |ev| events_cb.lock().unwrap().push(ev)),
        || false,
    )
    .expect("create hidden Win32 user-wake watch window");
    // SAFETY: `user_watch.hwnd()` is a live window owned by this thread.
    unsafe {
        SendMessageW(user_watch.hwnd(), WM_POWERBROADCAST, WIN_PBT_APMSUSPEND, 0);
        SendMessageW(user_watch.hwnd(), WM_POWERBROADCAST, WIN_PBT_APMRESUMEAUTOMATIC, 0);
        SendMessageW(user_watch.hwnd(), WM_POWERBROADCAST, WIN_PBT_APMRESUMESUSPEND, 0);
    }
    assert_eq!(
        *events.lock().unwrap(),
        vec![PowerEvent::WillSleep, PowerEvent::DidWake { user: true }],
    );
}

#[test]
fn win_idle_from_ticks_handles_normal_elapsed_and_32bit_wraparound() {
    assert_eq!(win_idle_from_ticks(2_500, 1_000), Duration::from_millis(1_500));
    assert_eq!(win_idle_from_ticks(42, 42), Duration::ZERO);
    assert_eq!(win_idle_from_ticks(0, 0), Duration::ZERO);
    // 32-bit GetTickCount() rollover (~49.7 days): u32::MAX -> 10 spans 11 ms.
    assert_eq!(win_idle_from_ticks(10, u32::MAX), Duration::from_millis(11));
    assert_eq!(win_idle_from_ticks(0, u32::MAX), Duration::from_millis(1));
    assert_eq!(win_idle_from_ticks(500, u32::MAX - 999), Duration::from_millis(1_500));
    assert_eq!(
        win_idle_from_ticks(u32::MAX, 0),
        Duration::from_millis(u64::from(u32::MAX)),
    );
}

#[test]
fn mac_idle_from_secs_handles_valid_negative_and_non_finite_values() {
    assert_eq!(mac_idle_from_secs(f64::NAN), None);
    assert_eq!(mac_idle_from_secs(f64::INFINITY), None);
    assert_eq!(mac_idle_from_secs(f64::NEG_INFINITY), None);
    assert_eq!(mac_idle_from_secs(-1.0), None);
    assert_eq!(mac_idle_from_secs(-0.000_1), None);
    assert_eq!(mac_idle_from_secs(f64::MAX), None);
    assert_eq!(mac_idle_from_secs(0.0), Some(Duration::ZERO));
    assert_eq!(mac_idle_from_secs(-0.0), Some(Duration::ZERO));
    assert_eq!(mac_idle_from_secs(42.5), Some(Duration::from_millis(42_500)));
    assert_eq!(mac_idle_from_secs(0.25), Some(Duration::from_millis(250)));
}

#[test]
fn linux_dbus_idle_conversions_preserve_milliseconds_and_seconds() {
    assert_eq!(linux_mutter_idle_from_ms(0), Duration::ZERO);
    assert_eq!(linux_mutter_idle_from_ms(1_250), Duration::from_millis(1_250));
    assert_eq!(linux_mutter_idle_from_ms(60_000), Duration::from_secs(60));
    assert_eq!(linux_mutter_idle_from_ms(u64::MAX), Duration::from_millis(u64::MAX));

    assert_eq!(linux_screensaver_idle_from_secs(0), Duration::ZERO);
    assert_eq!(linux_screensaver_idle_from_secs(42), Duration::from_secs(42));
    assert_eq!(
        linux_screensaver_idle_from_secs(u32::MAX),
        Duration::from_secs(u64::from(u32::MAX)),
    );
}

#[test]
fn system_idle_time_public_api_is_callable_without_panicking() {
    let started = crate::time::now();
    let from_root: Option<Duration> = crate::system_idle_time();
    let from_mod: Option<Duration> = crate::power::system_idle_time();
    #[cfg(not(any(
        target_os = "macos",
        target_os = "windows",
        all(target_os = "linux", feature = "dbus"),
    )))]
    {
        assert_eq!(from_root, None);
        assert_eq!(from_mod, None);
    }
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        // Both entry points delegate to the same synchronous platform query; on live sessions both
        // return `Some`, while headless/CI environments may return `None`.
        assert_eq!(from_root.is_some(), from_mod.is_some());
    }
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    {
        // Linux probes D-Bus off the caller thread, so the first call may return `None` while the
        // background worker warms and the second call may already observe `Some`. Verify neither
        // entry point blocks the caller on D-Bus IPC.
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "Linux system_idle_time() must never block the caller on D-Bus (from_root={from_root:?}, from_mod={from_mod:?})",
        );
    }
    #[cfg(not(all(target_os = "linux", feature = "dbus")))]
    {
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn async_idle_cache_stalled_probe_never_blocks_caller_or_piles_up_threads() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, mpsc};

    let probe_calls = Arc::new(AtomicUsize::new(0));
    let probe_calls_worker = Arc::clone(&probe_calls);
    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<Option<Duration>>();

    let cache = AsyncIdleCache::new(
        Duration::from_secs(5),
        Duration::from_secs(5),
        move || {
            probe_calls_worker.fetch_add(1, Ordering::SeqCst);
            if entered_tx.send(()).is_err() {
                return None;
            }
            release_rx.recv().ok().flatten()
        },
    );

    // Cold cache: returns immediately with `None` while spawning the single background probe.
    let cold_started = crate::time::now();
    assert_eq!(cache.query(), None);
    assert!(
        cold_started.elapsed() < Duration::from_millis(500),
        "cold query must not block waiting for the background probe",
    );

    // Wait until the worker is actively blocked inside the stalled probe.
    entered_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("background worker should enter the first stalled probe");

    // Hammer the cache (including stale timestamps) while the probe is stalled: callers must
    // return immediately without blocking or piling up extra probes/threads.
    let stall_started = crate::time::now();
    for _ in 0..32 {
        assert_eq!(cache.query(), None);
        assert_eq!(cache.query_at(crate::time::now() + Duration::from_secs(30)), None);
    }
    assert!(
        stall_started.elapsed() < Duration::from_millis(500),
        "queries during a stalled probe must return immediately",
    );
    assert_eq!(
        probe_calls.load(Ordering::SeqCst),
        1,
        "stalled probe must not spawn additional probes or worker threads",
    );

    // Unblock the first probe and confirm the cache publishes the result.
    release_tx
        .send(Some(Duration::from_secs(12)))
        .expect("release first stalled probe");

    let deadline = crate::time::now() + Duration::from_secs(2);
    let populated = loop {
        if let Some(idle) = cache.query() {
            break idle;
        }
        assert!(
            crate::time::now() < deadline,
            "cache did not publish completed probe result in time",
        );
        std::thread::sleep(Duration::from_millis(1));
    };
    assert!(
        populated >= Duration::from_secs(12),
        "populated idle time ({populated:?}) should be at least 12s",
    );
    assert_eq!(probe_calls.load(Ordering::SeqCst), 1);

    // Trigger a stale refresh whose probe stalls as well: callers must immediately get the
    // extrapolated cached duration without blocking or piling up a third probe.
    let stale_started = crate::time::now();
    let stale_reading = cache.query_at(crate::time::now() + Duration::from_secs(10));
    assert!(
        stale_started.elapsed() < Duration::from_millis(500),
        "stale refresh trigger must not block caller",
    );
    assert!(
        stale_reading.is_some_and(|idle| idle >= Duration::from_secs(20)),
        "stale query should immediately return extrapolated cached idle time (got {stale_reading:?})",
    );

    entered_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("background worker should enter the second stalled probe");

    let second_stall = crate::time::now();
    for _ in 0..16 {
        let reading = cache.query();
        assert!(
            reading.is_some_and(|idle| idle >= Duration::from_secs(12)),
            "queries while refresh probe is stalled must keep returning cached value (got {reading:?})",
        );
    }
    assert!(
        second_stall.elapsed() < Duration::from_millis(500),
        "queries while second probe is stalled must return immediately",
    );
    assert_eq!(
        probe_calls.load(Ordering::SeqCst),
        2,
        "stalled refresh must not queue extra probes",
    );

    // Unblock the second probe with a reset idle time (simulating recent user activity).
    release_tx
        .send(Some(Duration::from_millis(500)))
        .expect("release second stalled probe");

    let refresh_deadline = crate::time::now() + Duration::from_secs(2);
    loop {
        if let Some(idle) = cache.query()
            && idle < Duration::from_secs(5)
        {
            break;
        }
        assert!(
            crate::time::now() < refresh_deadline,
            "cache did not update after second probe completed",
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(probe_calls.load(Ordering::SeqCst), 2);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn async_idle_cache_extrapolates_fresh_snapshot_and_handles_unavailable_backoff() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let probe_calls = Arc::new(AtomicUsize::new(0));
    let probe_calls_worker = Arc::clone(&probe_calls);
    let results = [
        Some(Duration::from_secs(30)),
        None,
        Some(Duration::from_secs(1)),
    ];

    let cache = AsyncIdleCache::new(
        Duration::from_secs(10),
        Duration::from_secs(30),
        move || {
            let idx = probe_calls_worker.fetch_add(1, Ordering::SeqCst);
            results.get(idx).copied().flatten()
        },
    );

    // Initial cold query triggers probe 1.
    assert_eq!(cache.query(), None);
    let deadline = crate::time::now() + Duration::from_secs(2);
    while cache.query().is_none() {
        assert!(crate::time::now() < deadline, "first probe did not complete");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(probe_calls.load(Ordering::SeqCst), 1);

    // Fresh query extrapolates monotonically without triggering another probe.
    let base = crate::time::now();
    let extrapolated = cache.query_at(base + Duration::from_millis(400));
    assert!(
        extrapolated.is_some_and(|idle| idle >= Duration::from_millis(30_400)),
        "expected extrapolated idle >= 30.4s, got {extrapolated:?}",
    );
    assert_eq!(probe_calls.load(Ordering::SeqCst), 1);

    // Stale query (>= 10s) triggers probe 2 (which returns `None`) while returning extrapolated
    // cached duration immediately.
    let stale = cache.query_at(base + Duration::from_secs(15));
    assert!(
        stale.is_some_and(|idle| idle >= Duration::from_secs(45)),
        "expected extrapolated idle >= 45s while refreshing, got {stale:?}",
    );

    let unavailable_deadline = crate::time::now() + Duration::from_secs(2);
    while cache.query().is_some() {
        assert!(
            crate::time::now() < unavailable_deadline,
            "second probe did not publish None",
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(probe_calls.load(Ordering::SeqCst), 2);

    // Within unavailable backoff (< 30s), querying must not re-probe.
    assert_eq!(cache.query_at(crate::time::now() + Duration::from_secs(10)), None);
    assert_eq!(probe_calls.load(Ordering::SeqCst), 2);

    // Once past unavailable backoff (>= 30s), probe 3 runs and recovers `Some(1s)`.
    assert_eq!(cache.query_at(crate::time::now() + Duration::from_secs(40)), None);
    let recovery_deadline = crate::time::now() + Duration::from_secs(2);
    let recovered = loop {
        if let Some(idle) = cache.query() {
            break idle;
        }
        assert!(
            crate::time::now() < recovery_deadline,
            "third probe did not recover idle time",
        );
        std::thread::sleep(Duration::from_millis(1));
    };
    assert!(
        recovered >= Duration::from_secs(1),
        "recovered idle time ({recovered:?}) should be at least 1s",
    );
    assert_eq!(probe_calls.load(Ordering::SeqCst), 3);
}
