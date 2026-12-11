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
    #[cfg(any(
        target_os = "macos",
        target_os = "windows",
        all(target_os = "linux", feature = "dbus"),
    ))]
    {
        // Both entry points delegate to the same platform query; on live sessions both return
        // `Some`, while headless/CI environments may return `None`.
        assert_eq!(from_root.is_some(), from_mod.is_some());
    }
}
