use std::time::Duration;

use crate::time::UNIX_EPOCH;

use super::*;

#[test]
fn unix_ns_and_system_time_round_trip_positive_and_negative() {
    let post = UNIX_EPOCH + Duration::new(1_768_435_200, 123_456_789);
    let post_ns = system_time_to_unix_ns(post);
    // Windows `SystemTime` uses 100 ns `FILETIME` ticks and truncates sub-100 ns nanoseconds.
    let expected_post_ns = if cfg!(target_os = "windows") {
        1_768_435_200_123_456_700
    } else {
        1_768_435_200_123_456_789
    };
    assert_eq!(post_ns, expected_post_ns);
    assert_eq!(unix_ns_to_system_time(post_ns), post);
    assert_eq!(unix_ns_to_unix_ms(post_ns), 1_768_435_200_123);

    let pre = UNIX_EPOCH - Duration::new(60, 500_000_000);
    let pre_ns = system_time_to_unix_ns(pre);
    assert_eq!(pre_ns, -60_500_000_000);
    assert_eq!(unix_ns_to_system_time(pre_ns), pre);
    assert_eq!(unix_ns_to_unix_ms(pre_ns), -60_500);

    assert_eq!(unix_ms_to_unix_ns(1_000), 1_000_000_000);
    assert_eq!(unix_ns_to_unix_ms(unix_ms_to_unix_ns(-42)), -42);
}

#[test]
fn apple_clock_notification_mapping_covers_macos_and_ios() {
    assert_eq!(
        map_apple_clock_notification(APPLE_TIME_ZONE_DID_CHANGE),
        Some(ClockChangeKind::TimeZoneChanged),
    );
    assert_eq!(
        map_apple_clock_notification(APPLE_SYSTEM_CLOCK_DID_CHANGE),
        Some(ClockChangeKind::SystemClockAdjusted),
    );
    assert_eq!(
        map_apple_clock_notification(MAC_WORKSPACE_DID_WAKE),
        Some(ClockChangeKind::SignificantTimeChange),
    );
    assert_eq!(
        map_apple_clock_notification(IOS_SIGNIFICANT_TIME_CHANGE),
        Some(ClockChangeKind::SignificantTimeChange),
    );
    assert_eq!(map_apple_clock_notification("NSWindowDidResizeNotification"), None);
}

#[test]
fn win32_clock_message_mapping_distinguishes_time_tz_and_resume() {
    assert_eq!(
        map_win_clock_message(WIN_WM_TIMECHANGE, 0, None, false),
        Some(ClockChangeKind::SystemClockAdjusted),
    );
    assert_eq!(
        map_win_clock_message(WIN_WM_TIMECHANGE, 0, None, true),
        Some(ClockChangeKind::TimeZoneChanged),
    );
    assert_eq!(
        map_win_clock_message(WIN_WM_SETTINGCHANGE, 0, Some("TimeZone"), false),
        Some(ClockChangeKind::TimeZoneChanged),
    );
    assert_eq!(
        map_win_clock_message(WIN_WM_SETTINGCHANGE, 0, Some("ImmersiveColorSet"), false),
        None,
    );
    assert_eq!(
        map_win_clock_message(WIN_WM_SETTINGCHANGE, 0, None, true),
        Some(ClockChangeKind::TimeZoneChanged),
    );
    assert_eq!(
        map_win_clock_message(WIN_WM_POWERBROADCAST, WIN_PBT_APMRESUMEAUTOMATIC, None, false),
        Some(ClockChangeKind::SignificantTimeChange),
    );
    assert_eq!(map_win_clock_message(WIN_WM_POWERBROADCAST, 0x0004, None, false), None);
}

#[test]
fn linux_android_and_web_clock_classifiers() {
    assert_eq!(classify_linux_clock_wake(true, true), Some(ClockChangeKind::TimeZoneChanged));
    assert_eq!(classify_linux_clock_wake(true, false), Some(ClockChangeKind::TimeZoneChanged));
    assert_eq!(classify_linux_clock_wake(false, true), Some(ClockChangeKind::SystemClockAdjusted));
    assert_eq!(classify_linux_clock_wake(false, false), None);

    assert_eq!(decode_android_clock_change(ANDROID_CLOCK_TIME_ZONE), Some(ClockChangeKind::TimeZoneChanged));
    assert_eq!(decode_android_clock_change(ANDROID_CLOCK_SYSTEM_CLOCK), Some(ClockChangeKind::SystemClockAdjusted));
    assert_eq!(decode_android_clock_change(ANDROID_CLOCK_SIGNIFICANT_TIME), Some(ClockChangeKind::SignificantTimeChange));
    assert_eq!(decode_android_clock_change(99), None);

    assert_eq!(classify_web_clock_drift(500.0, 490.0, false), None);
    assert_eq!(classify_web_clock_drift(500.0, 490.0, true), Some(ClockChangeKind::TimeZoneChanged));
    assert_eq!(
        classify_web_clock_drift(65_000.0, 1_000.0, false),
        Some(ClockChangeKind::SignificantTimeChange),
    );
    assert_eq!(
        classify_web_clock_drift(-5_000.0, 1_000.0, false),
        Some(ClockChangeKind::SystemClockAdjusted),
    );
    assert_eq!(classify_web_clock_drift(f64::NAN, 0.0, false), None);
}

#[cfg(target_os = "macos")]
#[test]
#[allow(unsafe_code)]
fn mac_clock_watch_observes_and_removes_on_drop() {
    use std::sync::{Arc, Mutex};

    use rune_objc::foundation::NSNotificationCenter;
    use rune_objc::{NSString, autoreleasepool};

    autoreleasepool(|| {
        let default_center = NSNotificationCenter::new();
        let workspace_center = NSNotificationCenter::new();

        let events: Arc<Mutex<Vec<ClockChangeKind>>> = Arc::new(Mutex::new(Vec::new()));
        let emit_events = events.clone();
        let watch = macos::MacClockWatch::from_centers(
            Some(default_center.clone()),
            Some(workspace_center.clone()),
            Arc::new(move |kind| emit_events.lock().unwrap().push(kind)),
        )
        .expect("MacClockWatch registers observers");

        let post = |center: &NSNotificationCenter, name: &str| {
            let ns_name = NSString::from_str(name);
            // SAFETY: Posting on a private `NSNotificationCenter` with no `object` or `userInfo`.
            unsafe { center.post_notification_name(&ns_name, None, None) };
        };

        post(&default_center, APPLE_TIME_ZONE_DID_CHANGE);
        post(&default_center, APPLE_SYSTEM_CLOCK_DID_CHANGE);
        post(&workspace_center, MAC_WORKSPACE_DID_WAKE);
        assert_eq!(
            *events.lock().unwrap(),
            vec![
                ClockChangeKind::TimeZoneChanged,
                ClockChangeKind::SystemClockAdjusted,
                ClockChangeKind::SignificantTimeChange,
            ],
        );

        drop(watch);
        post(&default_center, APPLE_TIME_ZONE_DID_CHANGE);
        post(&workspace_center, MAC_WORKSPACE_DID_WAKE);
        assert_eq!(
            events.lock().unwrap().len(),
            3,
            "observers must be removed on drop"
        );
    });
}

#[cfg(target_os = "windows")]
#[test]
#[allow(unsafe_code)]
fn win32_clock_watch_receives_time_tz_and_resume_messages() {
    use std::sync::{Arc, Mutex};
    use std::sync::atomic::{AtomicI32, Ordering};
    use rune_win32::Win32::UI::WindowsAndMessaging::SendMessageW;

    static TEST_TZ_OFFSET: AtomicI32 = AtomicI32::new(0);
    fn test_tz_probe() -> (i32, i32) {
        let off = TEST_TZ_OFFSET.load(Ordering::Relaxed);
        (off, off)
    }

    TEST_TZ_OFFSET.store(0, Ordering::Relaxed);
    let events: Arc<Mutex<Vec<ClockChangeKind>>> = Arc::new(Mutex::new(Vec::new()));
    let emit_events = events.clone();
    let watch = win32::Win32ClockWatch::new_with_probe(
        Arc::new(move |kind| emit_events.lock().unwrap().push(kind)),
        test_tz_probe,
    )
    .expect("Win32ClockWatch window created");

    let hwnd = watch.hwnd();
    unsafe {
        SendMessageW(hwnd, WIN_WM_TIMECHANGE, 0, 0);
        TEST_TZ_OFFSET.store(3600, Ordering::Relaxed);
        SendMessageW(hwnd, WIN_WM_TIMECHANGE, 0, 0);
        SendMessageW(hwnd, WIN_WM_POWERBROADCAST, WIN_PBT_APMRESUMEAUTOMATIC, 0);
    }
    assert_eq!(
        *events.lock().unwrap(),
        vec![
            ClockChangeKind::SystemClockAdjusted,
            ClockChangeKind::TimeZoneChanged,
            ClockChangeKind::SignificantTimeChange,
        ],
    );
    drop(watch);
}

#[cfg(target_os = "linux")]
#[test]
fn linux_clock_watch_starts_and_drops_cleanly() {
    use std::sync::Arc;

    let watch = linux::LinuxClockWatch::new(Arc::new(|_| {}));
    assert!(watch.is_some(), "LinuxClockWatch initializes timerfd + eventfd cleanly");
    drop(watch);
}

#[cfg(target_os = "linux")]
#[test]
fn linux_clock_watch_detects_localtime_delete_and_move_away() {
    use std::sync::{Arc, Mutex, mpsc};

    assert_ne!(linux::ETC_INOTIFY_MASK & libc::IN_DELETE, 0);
    assert_ne!(linux::ETC_INOTIFY_MASK & libc::IN_MOVED_FROM, 0);

    let root = std::env::temp_dir().join(format!("rune-clock-linux-{}", std::process::id()));
    let etc_dir = root.join("etc");
    let outside_dir = root.join("outside");
    drop(std::fs::remove_dir_all(&root));
    std::fs::create_dir_all(&etc_dir).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();

    let localtime = etc_dir.join("localtime");
    std::fs::write(&localtime, b"TZif2-a").unwrap();

    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let watch = linux::LinuxClockWatch::new_in_dir(
        Arc::new(move |kind| {
            let _ = tx.lock().unwrap().send(kind).ok();
        }),
        etc_dir.clone(),
        false,
    )
    .expect("LinuxClockWatch initializes on temp dir");

    // Deleting `/etc/localtime` fires `IN_DELETE` and reverts the system time zone to UTC.
    std::fs::remove_file(&localtime).unwrap();
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(2)),
        Ok(ClockChangeKind::TimeZoneChanged),
        "deleting localtime must emit TimeZoneChanged via IN_DELETE",
    );

    // Moving `localtime` back in fires `IN_MOVED_TO`.
    let staged = outside_dir.join("localtime.staged");
    std::fs::write(&staged, b"TZif2-b").unwrap();
    std::fs::rename(&staged, &localtime).unwrap();
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(2)),
        Ok(ClockChangeKind::TimeZoneChanged),
        "moving localtime into watched dir must emit TimeZoneChanged",
    );

    // Moving `localtime` out of the watched dir fires only `IN_MOVED_FROM` on `etc_dir`.
    let moved_out = outside_dir.join("localtime.moved");
    std::fs::rename(&localtime, &moved_out).unwrap();
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(2)),
        Ok(ClockChangeKind::TimeZoneChanged),
        "moving localtime out of watched dir must emit TimeZoneChanged via IN_MOVED_FROM",
    );

    // Unrelated file deletions in `/etc` must not emit false `TimeZoneChanged` events.
    let unrelated = etc_dir.join("hosts");
    std::fs::write(&unrelated, b"127.0.0.1 localhost\n").unwrap();
    std::fs::remove_file(&unrelated).unwrap();
    assert_eq!(rx.recv_timeout(Duration::from_millis(100)), Err(mpsc::RecvTimeoutError::Timeout));

    drop(watch);
    drop(std::fs::remove_dir_all(&root));
}
#[cfg(not(target_arch = "wasm32"))]
struct MockClockHost {
    finished: std::rc::Rc<std::cell::Cell<bool>>,
    wants: std::rc::Rc<std::cell::Cell<bool>>,
    invalidations: std::rc::Rc<std::cell::Cell<usize>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl crate::window::AnyHost for MockClockHost {
    fn resumed(&mut self, _: &winit::event_loop::ActiveEventLoop) {}
    fn user_event(&mut self, _: &winit::event_loop::ActiveEventLoop, _: crate::window::WakeEvent) {}
    fn owns(&self, _: winit::window::WindowId) -> bool {
        false
    }
    fn window_event(
        &mut self,
        _: &winit::event_loop::ActiveEventLoop,
        _: winit::window::WindowId,
        _: winit::event::WindowEvent,
    ) {
    }
    fn finished(&self) -> bool {
        self.finished.get()
    }
    fn wants_clock_watch(&self) -> bool {
        self.wants.get()
    }
    fn invalidate_dormant_clock_memos(&mut self) {
        self.invalidations.set(self.invalidations.get() + 1);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn clock_watch_sync_is_lazy_retries_failed_start_and_invalidates_dormant_on_stop() {
    use std::cell::Cell;
    use std::rc::Rc;

    let mut watch = ClockWatch::default();
    let mut starts = 0usize;

    // Empty host list never starts the watcher.
    let mut empty: Vec<Option<Box<dyn crate::window::AnyHost>>> = Vec::new();
    watch.sync_with(&mut empty, |_| {
        starts += 1;
        true
    });
    assert!(!watch.started);
    assert_eq!(starts, 0);

    let finished_a = Rc::new(Cell::new(false));
    let wants_a = Rc::new(Cell::new(false));
    let invalidations_a = Rc::new(Cell::new(0));
    let finished_b = Rc::new(Cell::new(true));
    let wants_b = Rc::new(Cell::new(true));
    let invalidations_b = Rc::new(Cell::new(0));
    let mut hosts: Vec<Option<Box<dyn crate::window::AnyHost>>> = vec![
        None,
        Some(Box::new(MockClockHost {
            finished: Rc::clone(&finished_a),
            wants: Rc::clone(&wants_a),
            invalidations: Rc::clone(&invalidations_a),
        })),
        Some(Box::new(MockClockHost {
            finished: Rc::clone(&finished_b),
            wants: Rc::clone(&wants_b),
            invalidations: Rc::clone(&invalidations_b),
        })),
    ];

    // Live host without clock interest + finished host with interest -> stays stopped and notifies
    // only live hosts to invalidate any dormant clock-generation memos.
    watch.sync_with(&mut hosts, |_| {
        starts += 1;
        true
    });
    assert!(!watch.started);
    assert_eq!(starts, 0);
    assert_eq!(invalidations_a.get(), 1);
    assert_eq!(invalidations_b.get(), 0, "finished host must not be invalidated");

    // Failed platform startup must NOT latch `started = true`, so demand retries next sync.
    wants_a.set(true);
    watch.sync_with(&mut hosts, |_| {
        starts += 1;
        false
    });
    assert!(!watch.started, "failed platform startup must leave started = false");
    assert_eq!(starts, 1);

    // Retry succeeds and starts once; subsequent syncs are idempotent.
    watch.sync_with(&mut hosts, |_| {
        starts += 1;
        true
    });
    assert!(watch.started);
    assert_eq!(starts, 2);

    watch.sync_with(&mut hosts, |_| {
        starts += 1;
        true
    });
    assert!(watch.started);
    assert_eq!(starts, 2);

    // Clearing interest shuts down cleanly and invalidates dormant clock memos on live hosts.
    wants_a.set(false);
    watch.sync_with(&mut hosts, |_| {
        starts += 1;
        true
    });
    assert!(!watch.started);
    assert!(matches!(watch.platform, PlatformClockWatch::None));
    assert_eq!(invalidations_a.get(), 2);

    // Re-enabling interest starts cleanly again.
    wants_a.set(true);
    watch.sync_with(&mut hosts, |_| {
        starts += 1;
        true
    });
    assert!(watch.started);
    assert_eq!(starts, 3);

    // Host finishing shuts down cleanly even while its wants flag still reads true.
    finished_a.set(true);
    watch.sync_with(&mut hosts, |_| {
        starts += 1;
        true
    });
    assert!(!watch.started);
    assert!(matches!(watch.platform, PlatformClockWatch::None));
    assert_eq!(invalidations_a.get(), 2, "finished host must not be invalidated");

    // Shutdown is idempotent.
    watch.shutdown();
    assert!(!watch.started);
}

#[cfg(target_os = "linux")]
#[test]
fn linux_clock_watch_drop_and_sync_join_worker_thread_synchronously() {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::Arc;

    // Direct Drop must signal eventfd and join `rune-clock-watch` before returning.
    let direct = linux::LinuxClockWatch::new(Arc::new(|_| {}))
        .expect("LinuxClockWatch initializes timerfd + eventfd cleanly");
    assert!(direct.has_thread());
    let direct_stop = direct.stop_fd_weak();
    assert_eq!(direct_stop.strong_count(), 2, "watcher and worker thread both hold stop_fd");
    drop(direct);
    assert!(
        direct_stop.upgrade().is_none(),
        "dropping LinuxClockWatch must join the worker thread before returning",
    );

    // ClockWatch::sync_with starts LinuxClockWatch lazily and joins it on shutdown.
    let finished = Rc::new(Cell::new(false));
    let wants = Rc::new(Cell::new(false));
    let invalidations = Rc::new(Cell::new(0));
    let mut hosts: Vec<Option<Box<dyn crate::window::AnyHost>>> = vec![Some(Box::new(
        MockClockHost {
            finished: Rc::clone(&finished),
            wants: Rc::clone(&wants),
            invalidations: Rc::clone(&invalidations),
        },
    ))];

    let mut watch = ClockWatch::default();
    let mut synced_stop = None;
    watch.sync_with(&mut hosts, |this| {
        let lw = linux::LinuxClockWatch::new(Arc::new(|_| {}))
            .expect("LinuxClockWatch initializes cleanly");
        synced_stop = Some(lw.stop_fd_weak());
        this.platform = PlatformClockWatch::Linux(lw);
        true
    });
    assert!(!watch.started);
    assert!(synced_stop.is_none());

    wants.set(true);
    watch.sync_with(&mut hosts, |this| {
        let lw = linux::LinuxClockWatch::new(Arc::new(|_| {}))
            .expect("LinuxClockWatch initializes cleanly");
        synced_stop = Some(lw.stop_fd_weak());
        this.platform = PlatformClockWatch::Linux(lw);
        true
    });
    assert!(watch.started);
    let stop_weak = synced_stop.expect("watcher started");
    assert_eq!(stop_weak.strong_count(), 2);

    wants.set(false);
    watch.sync_with(&mut hosts, |_| panic!("must shut down rather than restart"));
    assert!(!watch.started);
    assert!(matches!(watch.platform, PlatformClockWatch::None));
    assert!(
        stop_weak.upgrade().is_none(),
        "ClockWatch::sync shutdown must join rune-clock-watch synchronously",
    );
}
