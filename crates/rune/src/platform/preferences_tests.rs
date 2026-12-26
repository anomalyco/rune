use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::Duration;

struct Gate {
    state: Mutex<(bool, bool)>,
    cv: Condvar,
}

impl Gate {
    fn new() -> Arc<Self> {
        Arc::new(Self { state: Mutex::new((false, false)), cv: Condvar::new() })
    }

    fn enter_and_wait(&self) {
        let mut s = self.state.lock().unwrap();
        s.0 = true;
        self.cv.notify_all();
        while !s.1 {
            s = self.cv.wait(s).unwrap();
        }
    }

    fn wait_entered(&self) {
        let mut s = self.state.lock().unwrap();
        while !s.0 {
            s = self.cv.wait(s).unwrap();
        }
    }

    fn release(&self) {
        let mut s = self.state.lock().unwrap();
        s.1 = true;
        self.cv.notify_all();
    }
}

#[test]
fn parses_kdeglobals_animation_duration_factor() {
    assert_eq!(parse_kdeglobals_reduced_motion("[KDE]\nAnimationDurationFactor=0\n"), Some(true));
    assert_eq!(parse_kdeglobals_reduced_motion("[KDE]\nAnimationDurationFactor = 0.0\n"), Some(true));
    assert_eq!(parse_kdeglobals_reduced_motion("[KDE]\nAnimationDurationFactor=1\n"), Some(false));
    assert_eq!(parse_kdeglobals_reduced_motion("[KDE]\nAnimationDurationFactor=0.5\n"), Some(false));
    assert_eq!(parse_kdeglobals_reduced_motion("[KDE]\nSingleClick=false\n"), None);
    assert_eq!(parse_kdeglobals_reduced_motion("[KDE]\nAnimationDurationFactor=bogus\n"), None);
}

#[test]
fn cached_fallback_reads_once_off_the_calling_thread() {
    static CACHE: CachedReducedMotion = CachedReducedMotion::new();
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    static CALLER_THREAD: std::sync::OnceLock<std::thread::ThreadId> = std::sync::OnceLock::new();
    static WORKER_THREAD: std::sync::OnceLock<std::thread::ThreadId> = std::sync::OnceLock::new();

    CALLER_THREAD.set(std::thread::current().id()).ok();
    fn read_once() -> bool {
        CALLS.fetch_add(1, Ordering::Relaxed);
        WORKER_THREAD.set(std::thread::current().id()).ok();
        true
    }

    // Trigger the one-shot worker and wait for it to finish via the cache's condvar so a
    // load-delayed thread start cannot race the 100 ms launch wait.
    let _ = CACHE.get_or_init(read_once);
    CACHE.wait_ready();

    // Repeated calls (simulating focus changes) reuse the cached value without re-reading.
    for _ in 0..8 {
        assert!(CACHE.get_or_init(read_once));
    }
    assert_eq!(CALLS.load(Ordering::Relaxed), 1);
    assert_ne!(WORKER_THREAD.get(), CALLER_THREAD.get(), "fallback must run off the calling UI thread");
}

#[test]
fn clamps_double_click_milliseconds() {
    assert_eq!(clamp_double_click_ms(0), None);
    assert_eq!(clamp_double_click_ms(1), Some(MIN_DOUBLE_CLICK_MS));
    assert_eq!(clamp_double_click_ms(49), Some(MIN_DOUBLE_CLICK_MS));
    assert_eq!(clamp_double_click_ms(50), Some(50));
    assert_eq!(clamp_double_click_ms(400), Some(400));
    assert_eq!(clamp_double_click_ms(1200), Some(1200));
    assert_eq!(clamp_double_click_ms(5000), Some(5000));
    assert_eq!(clamp_double_click_ms(5001), Some(MAX_DOUBLE_CLICK_MS));
    assert_eq!(clamp_double_click_ms(u32::MAX), Some(MAX_DOUBLE_CLICK_MS));
}

#[test]
fn parses_kdeglobals_double_click_interval() {
    assert_eq!(parse_kdeglobals_double_click_ms("[KDE]\nDoubleClickInterval=400\n"), Some(400));
    assert_eq!(parse_kdeglobals_double_click_ms("\u{feff}[KDE]\nDoubleClickInterval = 1200\r\n"), Some(1200));
    assert_eq!(parse_kdeglobals_double_click_ms("[KDE]\nDoubleClickInterval=10\n"), Some(50));
    assert_eq!(parse_kdeglobals_double_click_ms("[KDE]\nDoubleClickInterval=10000\n"), Some(5000));
    assert_eq!(parse_kdeglobals_double_click_ms("[KDE]\nDoubleClickInterval=999999999999\n"), Some(5000));
    assert_eq!(parse_kdeglobals_double_click_ms("[KDE]\nDoubleClickInterval=0\n"), None);
    assert_eq!(parse_kdeglobals_double_click_ms("[KDE]\nDoubleClickInterval=-200\n"), None);
    assert_eq!(parse_kdeglobals_double_click_ms("[KDE]\nDoubleClickInterval=bogus\n"), None);
    assert_eq!(parse_kdeglobals_double_click_ms("[KDE]\nSingleClick=false\n"), None);
    assert_eq!(parse_kdeglobals_double_click_ms("[General]\nDoubleClickInterval=900\n[KDE]\nSingleClick=false\n"), None);
    assert_eq!(
        parse_kdeglobals_double_click_ms("[General]\nDoubleClickInterval=900\n[KDE]\n# DoubleClickInterval=800\n; DoubleClickInterval=700\nDoubleClickInterval=650\n"),
        Some(650),
    );
    assert_eq!(parse_kdeglobals_double_click_ms(""), None);
}

#[test]
fn double_click_fallback_prefers_kdeglobals_on_kde_and_gsettings_elsewhere() {
    let mut gsettings_called = false;
    assert_eq!(
        resolve_double_click_fallback(true, || Some(600), || { gsettings_called = true; Some(1200) }),
        Some(600),
    );
    assert!(!gsettings_called, "KDE fallback must not read GNOME GSettings");

    // On KDE with no kdeglobals key, stay unknown (0.5 s default) instead of reading GNOME GSettings.
    let mut gsettings_called = false;
    assert_eq!(
        resolve_double_click_fallback(true, || None, || { gsettings_called = true; Some(1200) }),
        None,
    );
    assert!(!gsettings_called);

    // Outside KDE, GSettings wins and skips kdeglobals when present.
    let mut kde_called = false;
    assert_eq!(
        resolve_double_click_fallback(false, || { kde_called = true; Some(600) }, || Some(1200)),
        Some(1200),
    );
    assert!(!kde_called);

    // Outside KDE, fall back to kdeglobals when GSettings is unavailable.
    assert_eq!(resolve_double_click_fallback(false, || Some(650), || None), Some(650));
    assert_eq!(resolve_double_click_fallback(false, || None, || None), None);
}

#[test]
fn cached_double_click_fallback_reads_once_off_the_calling_thread() {
    static CACHE: CachedDoubleClick = CachedDoubleClick::new();
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    static CALLER_THREAD: std::sync::OnceLock<std::thread::ThreadId> = std::sync::OnceLock::new();
    static WORKER_THREAD: std::sync::OnceLock<std::thread::ThreadId> = std::sync::OnceLock::new();

    CALLER_THREAD.set(std::thread::current().id()).ok();
    fn read_once() -> Option<u32> {
        CALLS.fetch_add(1, Ordering::Relaxed);
        WORKER_THREAD.set(std::thread::current().id()).ok();
        Some(1200)
    }

    let _ = CACHE.get_or_init(read_once);
    CACHE.wait_ready();

    for _ in 0..8 {
        assert_eq!(CACHE.get_or_init(read_once), 1.2);
    }
    assert_eq!(CALLS.load(Ordering::Relaxed), 1);
    assert_ne!(WORKER_THREAD.get(), CALLER_THREAD.get(), "fallback must run off the calling UI thread");
}

#[test]
fn cached_double_click_fallback_defaults_to_half_second_when_unknown() {
    static NONE_CACHE: CachedDoubleClick = CachedDoubleClick::new();
    static ZERO_CACHE: CachedDoubleClick = CachedDoubleClick::new();

    let _ = NONE_CACHE.get_or_init(|| None);
    NONE_CACHE.wait_ready();
    let _ = ZERO_CACHE.get_or_init(|| Some(0));
    ZERO_CACHE.wait_ready();

    assert_eq!(NONE_CACHE.get_or_init(|| None), DEFAULT_DOUBLE_CLICK_SECS);
    assert_eq!(ZERO_CACHE.get_or_init(|| Some(0)), DEFAULT_DOUBLE_CLICK_SECS);
}

#[test]
fn slow_reduced_motion_fallback_returns_default_then_publishes_and_notifies_on_late_answer() {
    static CHANGED: CachedReducedMotion = CachedReducedMotion::new();
    let gate = Gate::new();
    let gate_worker = Arc::clone(&gate);
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_worker = Arc::clone(&calls);
    let notified = Arc::new(AtomicUsize::new(0));
    let notified_worker = Arc::clone(&notified);
    let (late_tx, late_rx) = mpsc::channel();

    // Zero wait forces the timeout path deterministically without sleeping.
    let initial = CHANGED.get_or_init_with(
        Duration::ZERO,
        move || {
            calls_worker.fetch_add(1, Ordering::SeqCst);
            gate_worker.enter_and_wait();
            true
        },
        move || {
            notified_worker.fetch_add(1, Ordering::SeqCst);
            late_tx.send(()).ok();
        },
    );
    assert!(!initial, "timed-out launch falls back to default false");
    gate.wait_entered();
    assert!(!CHANGED.get_or_init(|| panic!("must not respawn while pending")));
    assert_eq!(notified.load(Ordering::SeqCst), 0);

    gate.release();
    late_rx.recv().expect("late non-default reduced-motion answer must notify windows");
    CHANGED.wait_ready();
    assert!(CHANGED.late_changed());
    assert!(CHANGED.get_or_init(|| false), "subsequent reads must see the worker's real value");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(notified.load(Ordering::SeqCst), 1);

    // A slow read that matches the default (false) must not request a needless redraw.
    static SAME: CachedReducedMotion = CachedReducedMotion::new();
    let gate2 = Gate::new();
    let gate2_worker = Arc::clone(&gate2);
    let notified2 = Arc::new(AtomicUsize::new(0));
    let notified2_worker = Arc::clone(&notified2);
    assert!(!SAME.get_or_init_with(
        Duration::ZERO,
        move || {
            gate2_worker.enter_and_wait();
            false
        },
        move || {
            notified2_worker.fetch_add(1, Ordering::SeqCst);
        },
    ));
    gate2.wait_entered();
    gate2.release();
    SAME.wait_ready();
    assert!(!SAME.late_changed());
    assert!(!SAME.get_or_init(|| true));
    assert_eq!(notified2.load(Ordering::SeqCst), 0);
}

#[test]
fn slow_double_click_fallback_returns_default_then_publishes_and_notifies_on_late_answer() {
    static CHANGED: CachedDoubleClick = CachedDoubleClick::new();
    let gate = Gate::new();
    let gate_worker = Arc::clone(&gate);
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_worker = Arc::clone(&calls);
    let notified = Arc::new(AtomicUsize::new(0));
    let notified_worker = Arc::clone(&notified);
    let (late_tx, late_rx) = mpsc::channel();

    let initial = CHANGED.get_or_init_with(
        Duration::ZERO,
        move || {
            calls_worker.fetch_add(1, Ordering::SeqCst);
            gate_worker.enter_and_wait();
            Some(1200)
        },
        move || {
            notified_worker.fetch_add(1, Ordering::SeqCst);
            late_tx.send(()).ok();
        },
    );
    assert_eq!(initial, DEFAULT_DOUBLE_CLICK_SECS, "timed-out launch falls back to 0.5 s");
    gate.wait_entered();
    assert_eq!(CHANGED.get_or_init(|| panic!("must not respawn while pending")), DEFAULT_DOUBLE_CLICK_SECS);
    assert_eq!(notified.load(Ordering::SeqCst), 0);

    gate.release();
    late_rx.recv().expect("late non-default double-click answer must notify windows");
    CHANGED.wait_ready();
    assert!(CHANGED.late_changed());
    assert_eq!(CHANGED.get_or_init(|| Some(300)), 1.2, "subsequent reads must see the worker's real value");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(notified.load(Ordering::SeqCst), 1);

    // A slow read that resolves to the default 500 ms (or None) must not request a redraw.
    static SAME: CachedDoubleClick = CachedDoubleClick::new();
    let gate2 = Gate::new();
    let gate2_worker = Arc::clone(&gate2);
    let notified2 = Arc::new(AtomicUsize::new(0));
    let notified2_worker = Arc::clone(&notified2);
    assert_eq!(
        SAME.get_or_init_with(
            Duration::ZERO,
            move || {
                gate2_worker.enter_and_wait();
                Some(DEFAULT_DOUBLE_CLICK_MS)
            },
            move || {
                notified2_worker.fetch_add(1, Ordering::SeqCst);
            },
        ),
        DEFAULT_DOUBLE_CLICK_SECS,
    );
    gate2.wait_entered();
    gate2.release();
    SAME.wait_ready();
    assert!(!SAME.late_changed());
    assert_eq!(SAME.get_or_init(|| Some(900)), DEFAULT_DOUBLE_CLICK_SECS);
    assert_eq!(notified2.load(Ordering::SeqCst), 0);
}

#[test]
fn windows_enable_transparency_zero_means_reduced() {
    assert!(windows_enable_transparency_is_reduced(Some(0)));
    assert!(!windows_enable_transparency_is_reduced(Some(1)));
    assert!(!windows_enable_transparency_is_reduced(Some(2)));
    assert!(!windows_enable_transparency_is_reduced(None));
}

#[test]
fn reduced_transparency_test_override_scoped_and_restored() {
    let _off = test_overrides::set_reduced_transparency(false);
    assert!(!reduced_transparency());
    {
        let _on = test_overrides::set_reduced_transparency(true);
        assert!(reduced_transparency());
    }
    assert!(!reduced_transparency());
}

#[test]
fn linux_dark_resolution_honors_cli_override_then_desktop_then_dark_default() {
    assert!(!resolve_linux_dark(Some("light"), Some(true)));
    assert!(!resolve_linux_dark(Some("light"), None));
    assert!(resolve_linux_dark(Some("dark"), Some(false)));
    assert!(resolve_linux_dark(Some("dark"), None));
    assert!(resolve_linux_dark(None, Some(true)));
    assert!(!resolve_linux_dark(None, Some(false)));
    assert!(resolve_linux_dark(None, None));
}

#[test]
fn leave_preferences_to_app_skips_cached_pref_readers_and_stays_unstarted() {
    let _: fn() = crate::leave_preferences_to_app;

    static MOTION: CachedReducedMotion = CachedReducedMotion::new();
    static DOUBLE_CLICK: CachedDoubleClick = CachedDoubleClick::new();
    static CONTRAST: CachedPref<bool> = CachedPref::new(false);
    static DARK: CachedPref<Option<bool>> = CachedPref::new(None);
    static TEXT_SCALE: CachedPref<u32> = CachedPref::new(crate::platform::text_scale::DEFAULT.to_bits());
    static BLINK: CachedPref<(Option<bool>, Option<u32>)> = CachedPref::new((None, None));
    static CALLS: AtomicUsize = AtomicUsize::new(0);

    {
        let _leave = test_overrides::set_left_to_app(true);
        assert!(left_to_app());
        assert!(!MOTION.get_or_init(|| { CALLS.fetch_add(1, Ordering::SeqCst); true }));
        assert_eq!(DOUBLE_CLICK.get_or_init(|| { CALLS.fetch_add(1, Ordering::SeqCst); Some(1200) }), DEFAULT_DOUBLE_CLICK_SECS);
        assert!(!CONTRAST.get_or_init_with("rune-increased-contrast", CachedPref::<bool>::FIRST_ANSWER, || { CALLS.fetch_add(1, Ordering::SeqCst); true }, || {}));
        assert_eq!(DARK.get_or_init_with("rune-color-scheme", CachedPref::<Option<bool>>::FIRST_ANSWER, || { CALLS.fetch_add(1, Ordering::SeqCst); Some(false) }, || {}), None);
        assert_eq!(
            f32::from_bits(TEXT_SCALE.get_or_init_with("rune-text-scale", CachedPref::<u32>::FIRST_ANSWER, || { CALLS.fetch_add(1, Ordering::SeqCst); 1.5_f32.to_bits() }, || {})),
            1.0,
        );
        assert_eq!(
            BLINK.get_or_init_with("rune-caret-blink", CachedPref::<(Option<bool>, Option<u32>)>::FIRST_ANSWER, || { CALLS.fetch_add(1, Ordering::SeqCst); (Some(false), Some(800)) }, || {}),
            (None, None),
        );
        assert_eq!(CALLS.load(Ordering::SeqCst), 0, "no reader thread may spawn while left to app");
        assert!(MOTION.is_unstarted());
        assert!(DOUBLE_CLICK.is_unstarted());
        assert!(CONTRAST.is_unstarted());
        assert!(DARK.is_unstarted());
        assert!(TEXT_SCALE.is_unstarted());
        assert!(BLINK.is_unstarted());
    }

    // Dropping the scoped override restores normal off-thread reading.
    assert!(!left_to_app());
    let _ = MOTION.get_or_init(|| { CALLS.fetch_add(1, Ordering::SeqCst); true });
    MOTION.wait_ready();
    assert!(!MOTION.is_unstarted());
    assert!(MOTION.get_or_init(|| false));
    assert_eq!(CALLS.load(Ordering::SeqCst), 1);
}

#[test]
fn cx_reduced_motion_still_overrides_per_view_when_preferences_left_to_app() {
    use std::cell::Cell;
    use std::rc::Rc;

    struct State {
        override_rm: bool,
        seen: Rc<Cell<bool>>,
    }

    let _leave = test_overrides::set_left_to_app(true);
    let seen = Rc::new(Cell::new(false));
    let mut rt = crate::Runtime::new(
        State { override_rm: false, seen: seen.clone() },
        |s: &State, cx: &mut crate::Cx<State>| -> crate::El {
            cx.reduced_motion(s.override_rm);
            s.seen.set(cx.is_reduced_motion());
            crate::el().size(120.0, 40.0)
        },
        (120.0, 40.0),
        crate::Env::new(true, 1.0),
    );

    rt.frame(0.0);
    assert!(!seen.get());
    assert!(!rt.core().reduced_motion);

    rt.update(|s, _| s.override_rm = true);
    rt.frame(0.016);
    assert!(seen.get(), "Cx::reduced_motion(true) must override per view");
    assert!(rt.core().reduced_motion);

    rt.update(|s, _| s.override_rm = false);
    rt.frame(0.016);
    assert!(!seen.get(), "Cx::reduced_motion(false) must restore motion");
    assert!(!rt.core().reduced_motion);
}

#[cfg(target_os = "linux")]
#[test]
fn linux_preference_readers_return_defaults_without_io_when_left_to_app() {
    let _leave = test_overrides::set_left_to_app(true);
    assert_eq!(dark(), None);
    assert!(!reduced_motion());
    assert!(!increased_contrast_with(false));
    assert_eq!(double_click_interval(), DEFAULT_DOUBLE_CLICK_SECS);
    assert_eq!(crate::platform::text_scale::current(), crate::platform::text_scale::DEFAULT);
    assert_eq!(
        crate::platform::caret_blink::current(),
        Some(crate::platform::caret_blink::CaretBlinkTiming::DEFAULT),
    );
    assert!(!read_reduced_motion_fallback());
    assert_eq!(read_double_click_fallback(), None);
    assert!(!read_increased_contrast_fallback());
    assert!(!reduced_transparency());
    assert_eq!(crate::platform::linux_color_scheme::read_color_scheme_fallback(), None);
    assert_eq!(crate::titlebar::linux::read_button_layout_fallback(), None);
    assert_eq!(crate::platform::text_scale::read_linux_fallback(), None);
    assert_eq!(
        crate::platform::caret_blink::read_linux_fallback(),
        crate::platform::caret_blink::LinuxBlinkRaw::default(),
    );
}

#[test]
fn android_cross_window_blur_maps_to_reduced_transparency() {
    assert!(android_cross_window_blur_is_reduced(Some(false)));
    assert!(!android_cross_window_blur_is_reduced(Some(true)));
    assert!(!android_cross_window_blur_is_reduced(None));
}

#[test]
fn android_animator_duration_scale_edge_cases_and_api33_are_animators_enabled() {
    // 0.0 and -0.0 enable reduced motion; NaN, infinities, 0.5, 1.0, and missing do not.
    assert!(android_animator_scale_is_reduced(Some(0.0), None));
    assert!(android_animator_scale_is_reduced(Some(-0.0), None));
    assert!(!android_animator_scale_is_reduced(Some(f32::NAN), None));
    assert!(!android_animator_scale_is_reduced(Some(f32::INFINITY), None));
    assert!(!android_animator_scale_is_reduced(Some(f32::NEG_INFINITY), None));
    assert!(!android_animator_scale_is_reduced(Some(-1.0), None));
    assert!(!android_animator_scale_is_reduced(Some(0.5), None));
    assert!(!android_animator_scale_is_reduced(Some(1.0), None));
    assert!(!android_animator_scale_is_reduced(Some(2.0), None));
    assert!(!android_animator_scale_is_reduced(None, None));

    // API 33+ ValueAnimator.areAnimatorsEnabled() == false forces reduced motion on.
    assert!(android_animator_scale_is_reduced(Some(1.0), Some(false)));
    assert!(android_animator_scale_is_reduced(Some(0.5), Some(false)));
    assert!(android_animator_scale_is_reduced(Some(f32::NAN), Some(false)));
    assert!(android_animator_scale_is_reduced(None, Some(false)));

    // areAnimatorsEnabled() == true defers to the animator duration scale.
    assert!(android_animator_scale_is_reduced(Some(0.0), Some(true)));
    assert!(android_animator_scale_is_reduced(Some(-0.0), Some(true)));
    assert!(!android_animator_scale_is_reduced(Some(f32::NAN), Some(true)));
    assert!(!android_animator_scale_is_reduced(Some(0.5), Some(true)));
    assert!(!android_animator_scale_is_reduced(Some(1.0), Some(true)));
    assert!(!android_animator_scale_is_reduced(None, Some(true)));
}

#[test]
fn android_contrast_threshold_and_high_text_contrast_enabled() {
    assert_eq!(ANDROID_CONTRAST_THRESHOLD, 0.5);

    // API 34+ UiModeManager.getContrast() threshold (>= 0.5, finite only).
    assert!(!android_contrast_is_increased(false, None));
    assert!(!android_contrast_is_increased(false, Some(-1.0)));
    assert!(!android_contrast_is_increased(false, Some(0.0)));
    assert!(!android_contrast_is_increased(false, Some(0.49)));
    assert!(!android_contrast_is_increased(false, Some(0.4999)));
    assert!(android_contrast_is_increased(false, Some(0.5)));
    assert!(android_contrast_is_increased(false, Some(0.75)));
    assert!(android_contrast_is_increased(false, Some(1.0)));
    assert!(!android_contrast_is_increased(false, Some(f32::NAN)));
    assert!(!android_contrast_is_increased(false, Some(f32::INFINITY)));
    assert!(!android_contrast_is_increased(false, Some(f32::NEG_INFINITY)));

    // Settings.Secure high_text_contrast_enabled enables increased contrast on all API levels.
    assert!(android_contrast_is_increased(true, None));
    assert!(android_contrast_is_increased(true, Some(0.0)));
    assert!(android_contrast_is_increased(true, Some(-1.0)));
    assert!(android_contrast_is_increased(true, Some(f32::NAN)));
}

#[test]
fn android_reduced_motion_and_increased_contrast_cache_toggle_and_reset() {
    struct ResetGuard;
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            set_android_reduced_motion(false);
            set_android_increased_contrast(false);
            set_android_screen_reader(false);
        }
    }
    let _reset = ResetGuard;

    set_android_reduced_motion(false);
    set_android_increased_contrast(false);
    set_android_screen_reader(false);
    assert!(!read_android_reduced_motion());
    assert!(!read_android_increased_contrast());
    assert!(!read_android_screen_reader());

    set_android_reduced_motion(true);
    assert!(read_android_reduced_motion());
    assert!(!read_android_increased_contrast());
    assert!(!read_android_screen_reader());

    set_android_increased_contrast(true);
    assert!(read_android_reduced_motion());
    assert!(read_android_increased_contrast());
    assert!(!read_android_screen_reader());

    set_android_screen_reader(true);
    assert!(read_android_reduced_motion());
    assert!(read_android_increased_contrast());
    assert!(read_android_screen_reader());

    set_android_reduced_motion(false);
    assert!(!read_android_reduced_motion());
    assert!(read_android_increased_contrast());
    assert!(read_android_screen_reader());

    set_android_increased_contrast(false);
    assert!(!read_android_reduced_motion());
    assert!(!read_android_increased_contrast());
    assert!(read_android_screen_reader());

    set_android_screen_reader(false);
    assert!(!read_android_reduced_motion());
    assert!(!read_android_increased_contrast());
    assert!(!read_android_screen_reader());
}

#[test]
fn windows_apps_use_light_theme_decodes_dword_and_missing() {
    assert_eq!(apps_use_light_theme_is_dark(Some(0)), Some(true));
    assert_eq!(apps_use_light_theme_is_dark(Some(1)), Some(false));
    assert_eq!(apps_use_light_theme_is_dark(Some(2)), Some(false));
    assert_eq!(apps_use_light_theme_is_dark(Some(u32::MAX)), Some(false));
    assert_eq!(apps_use_light_theme_is_dark(None), None);
}

#[test]
fn windows_system_dark_cache_initializes_once_and_tracks_none_light_dark() {
    use std::cell::Cell;

    let cache = WindowsSystemDarkCache::new();
    let reads = Cell::new(0u32);
    assert_eq!(
        cache.get_or_init(|| {
            reads.set(reads.get() + 1);
            Some(true)
        }),
        Some(true),
    );
    assert_eq!(
        cache.get_or_init(|| {
            reads.set(reads.get() + 1);
            Some(false)
        }),
        Some(true),
    );
    assert_eq!(reads.get(), 1);

    assert_eq!(cache.refresh(Some(true)), (Some(true), false));
    assert_eq!(cache.refresh(Some(false)), (Some(false), true));
    assert_eq!(cache.refresh(Some(false)), (Some(false), false));
    assert_eq!(cache.refresh(None), (None, true));
    assert_eq!(cache.refresh(None), (None, false));
    assert_eq!(cache.refresh(Some(true)), (Some(true), true));

    // Missing-key (`None`) first reads are also cached without re-querying.
    let missing = WindowsSystemDarkCache::new();
    let missing_reads = Cell::new(0u32);
    assert_eq!(
        missing.get_or_init(|| {
            missing_reads.set(missing_reads.get() + 1);
            None
        }),
        None,
    );
    assert_eq!(missing.get_or_init(|| unreachable!()), None);
    assert_eq!(missing_reads.get(), 1);

    // Refreshing an uninitialized cache seeds it without flagging a spurious change.
    let fresh = WindowsSystemDarkCache::new();
    assert_eq!(fresh.refresh(Some(false)), (Some(false), false));
    assert_eq!(fresh.get_or_init(|| unreachable!()), Some(false));
    assert_eq!(fresh.refresh(Some(true)), (Some(true), true));
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "invoked by linux_kde_kwinrc_blur_disabled_does_not_enable_reduced_transparency"]
fn linux_kde_kwinrc_blur_disabled_child() {
    match rune_core::env::var("RUNE_TEST_KDE_BLUR_CASE").as_deref() {
        Some("kwinrc_off") => assert!(
            !reduced_transparency(),
            "KWin's blurEnabled=false in kwinrc must not enable reduced_transparency",
        ),
        Some("preset_on") => assert!(
            reduced_transparency(),
            "RUNE_REDUCE_TRANSPARENCY=1 must still enable reduced_transparency",
        ),
        other => panic!("unexpected RUNE_TEST_KDE_BLUR_CASE: {other:?}"),
    }
}

#[cfg(target_os = "linux")]
#[test]
fn linux_kde_kwinrc_blur_disabled_does_not_enable_reduced_transparency() {
    let dir = std::env::temp_dir().join(format!(
        "rune-kwinrc-blur-test-{}",
        std::process::id(),
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).expect("create temp XDG_CONFIG_HOME");
    std::fs::write(dir.join("kwinrc"), "[Plugins]\nblurEnabled=false\n")
        .expect("write kwinrc");

    let exe = std::env::current_exe().expect("test binary path");
    let module = module_path!().split_once("::").map_or("", |(_, rest)| rest);
    let child_test = format!("{module}::linux_kde_kwinrc_blur_disabled_child");
    let no_bus = format!("unix:path={}/no-bus", dir.display());

    for (case, preset) in [("kwinrc_off", None), ("preset_on", Some("1"))] {
        let mut cmd = std::process::Command::new(&exe);
        cmd.args(["--exact", &child_test, "--ignored", "--nocapture"])
            .env("RUNE_TEST_KDE_BLUR_CASE", case)
            .env("XDG_CURRENT_DESKTOP", "KDE")
            .env("XDG_CONFIG_HOME", &dir)
            .env("DBUS_SESSION_BUS_ADDRESS", &no_bus);
        match preset {
            Some(v) => { cmd.env("RUNE_REDUCE_TRANSPARENCY", v); }
            None => { cmd.env_remove("RUNE_REDUCE_TRANSPARENCY"); }
        }
        let output = cmd.output().expect("spawn kwinrc child test");
        if !output.status.success() {
            std::fs::remove_dir_all(&dir).ok();
            panic!(
                "case={case} failed:\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            );
        }
    }
    std::fs::remove_dir_all(&dir).ok();
}
