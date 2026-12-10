use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::Duration;

use super::*;
use crate::{Cx, El, Env, Runtime, el, memo, text};

#[test]
fn sanitizes_and_clamps_text_scale() {
    assert_eq!(sanitize(1.0), Some(1.0));
    assert_eq!(sanitize(1.5), Some(1.5));
    assert_eq!(sanitize(2.25), Some(2.25));
    assert_eq!(sanitize(3.12), Some(3.12));
    assert_eq!(sanitize(0.1), Some(MIN));
    assert_eq!(sanitize(10.0), Some(MAX));
    assert_eq!(sanitize(0.0), None);
    assert_eq!(sanitize(-1.5), None);
    assert_eq!(sanitize(f32::NAN), None);
    assert_eq!(sanitize(f32::INFINITY), None);
    assert_eq!(sanitize(f32::NEG_INFINITY), None);

    assert_eq!(from_f64(1.25), Some(1.25));
    assert_eq!(from_f64(0.05), Some(MIN));
    assert_eq!(from_f64(8.0), Some(MAX));
    assert_eq!(from_f64(0.0), None);
    assert_eq!(from_f64(-0.5), None);
    assert_eq!(from_f64(f64::NAN), None);
    assert_eq!(from_f64(f64::INFINITY), None);
}

#[test]
fn parses_rune_text_scale_env_preset() {
    assert_eq!(parse_env("1.0"), Some(1.0));
    assert_eq!(parse_env("1.5"), Some(1.5));
    assert_eq!(parse_env("  2.25  "), Some(2.25));
    assert_eq!(parse_env("0.1"), Some(MIN));
    assert_eq!(parse_env("9.5"), Some(MAX));
    assert_eq!(parse_env("0"), None);
    assert_eq!(parse_env("-1.5"), None);
    assert_eq!(parse_env("NaN"), None);
    assert_eq!(parse_env("inf"), None);
    assert_eq!(parse_env("bogus"), None);
    assert_eq!(parse_env(""), None);
}

#[test]
fn converts_windows_text_scale_percent() {
    assert_eq!(from_windows_percent(0), None);
    assert_eq!(from_windows_percent(10), Some(MIN));
    assert_eq!(from_windows_percent(100), Some(1.0));
    assert_eq!(from_windows_percent(125), Some(1.25));
    assert_eq!(from_windows_percent(150), Some(1.5));
    assert_eq!(from_windows_percent(225), Some(2.25));
    assert_eq!(from_windows_percent(1000), Some(MAX));
}

#[cfg(target_os = "windows")]
#[test]
fn windows_ui_settings_reads_valid_scale_on_calling_and_worker_thread() {
    let direct = win::read_ui_settings();
    if let Some(scale) = direct {
        assert!((MIN..=MAX).contains(&scale), "unexpected UISettings text scale: {scale}");
    }
    let worker = std::thread::spawn(win::read_ui_settings).join().expect("worker thread panicked");
    if let Some(scale) = worker {
        assert!((MIN..=MAX).contains(&scale), "unexpected worker UISettings text scale: {scale}");
    }
    assert_eq!(direct, worker);
}

#[test]
fn maps_ios_dynamic_type_categories_and_body_points() {
    let cases = [
        ("UICTContentSizeCategoryXS", 14.0 / 17.0),
        ("UIContentSizeCategoryExtraSmall", 14.0 / 17.0),
        ("UICTContentSizeCategoryS", 15.0 / 17.0),
        ("UICTContentSizeCategoryM", 16.0 / 17.0),
        ("UICTContentSizeCategoryL", 1.0),
        ("UIContentSizeCategoryLarge", 1.0),
        ("UICTContentSizeCategoryXL", 19.0 / 17.0),
        ("UICTContentSizeCategoryXXL", 21.0 / 17.0),
        ("UICTContentSizeCategoryXXXL", 23.0 / 17.0),
        ("UICTContentSizeCategoryAccessibilityM", 28.0 / 17.0),
        ("UICTContentSizeCategoryAccessibilityL", 33.0 / 17.0),
        ("UICTContentSizeCategoryAccessibilityXL", 40.0 / 17.0),
        ("UICTContentSizeCategoryAccessibilityXXL", 47.0 / 17.0),
        ("UICTContentSizeCategoryAccessibilityXXXL", 53.0 / 17.0),
        ("UIContentSizeCategoryAccessibilityExtraExtraExtraLarge", 53.0 / 17.0),
    ];
    for (name, expected) in cases {
        let got = from_ios_category(name).unwrap_or_else(|| panic!("missing mapping for {name}"));
        assert!((got - expected as f32).abs() < 1e-6, "{name}: got {got}, expected {expected}");
    }
    assert_eq!(from_ios_category("UICTContentSizeCategoryUnspecified"), None);
    assert_eq!(from_ios_category(""), None);
    assert_eq!(from_ios_body_points(17.0), Some(1.0));
    assert_eq!(from_ios_body_points(34.0), Some(2.0));
    assert_eq!(from_ios_body_points(0.0), None);
    assert_eq!(from_ios_body_points(-17.0), None);
}

#[test]
fn maps_clamps_and_falls_back_for_macos_preferred_body_points() {
    assert_eq!(from_macos_body_points(MACOS_DEFAULT_BODY_PT), Some(1.0));
    assert_eq!(from_macos_body_points(16.25), Some(1.25));
    assert_eq!(from_macos_body_points(19.5), Some(1.5));
    assert_eq!(from_macos_body_points(26.0), Some(2.0));
    assert_eq!(from_macos_body_points(1.0), Some(MIN));
    assert_eq!(from_macos_body_points(100.0), Some(MAX));
    assert_eq!(from_macos_body_points(0.0), None);
    assert_eq!(from_macos_body_points(-13.0), None);
    assert_eq!(from_macos_body_points(f64::NAN), None);
    assert_eq!(from_macos_body_points(f64::INFINITY), None);
    assert_eq!(from_macos_body_points(f64::NEG_INFINITY), None);

    // Preferred body font takes precedence over NSFont.systemFontSize when valid.
    assert_eq!(resolve_macos_scale(Some(19.5), Some(13.0)), 1.5);
    assert_eq!(resolve_macos_scale(Some(13.0), Some(19.5)), 1.0);
    // Missing or invalid preferred body falls back to NSFont.systemFontSize.
    assert_eq!(resolve_macos_scale(None, Some(16.25)), 1.25);
    assert_eq!(resolve_macos_scale(Some(0.0), Some(16.25)), 1.25);
    assert_eq!(resolve_macos_scale(Some(-5.0), Some(16.25)), 1.25);
    assert_eq!(resolve_macos_scale(Some(f64::NAN), Some(13.0)), 1.0);
    // When both are unavailable or invalid, falls back safely to 1.0.
    assert_eq!(resolve_macos_scale(None, None), DEFAULT);
    assert_eq!(resolve_macos_scale(Some(0.0), Some(-13.0)), DEFAULT);
    assert_eq!(resolve_macos_scale(Some(f64::NAN), Some(f64::INFINITY)), DEFAULT);
    // Extreme positive values clamp into MIN..=MAX.
    assert_eq!(resolve_macos_scale(Some(1.0), Some(13.0)), MIN);
    assert_eq!(resolve_macos_scale(Some(100.0), Some(13.0)), MAX);
    assert_eq!(resolve_macos_scale(None, Some(100.0)), MAX);
}

#[test]
fn cx_system_text_scale_defaults_to_one_rebuilds_view_and_memos_and_short_circuits_repeats() {
    struct State {
        views: Rc<Cell<usize>>,
        memos: Rc<Cell<usize>>,
        seen: Rc<Cell<f32>>,
        memo_seen: Rc<Cell<f32>>,
    }

    let views = Rc::new(Cell::new(0));
    let memos = Rc::new(Cell::new(0));
    let seen = Rc::new(Cell::new(0.0));
    let memo_seen = Rc::new(Cell::new(0.0));

    let state = State {
        views: views.clone(),
        memos: memos.clone(),
        seen: seen.clone(),
        memo_seen: memo_seen.clone(),
    };

    let mut rt = Runtime::new(
        state,
        |s: &State, cx: &mut Cx<State>| -> El {
            s.views.set(s.views.get() + 1);
            let scale = cx.system_text_scale();
            s.seen.set(scale);
            let m = s.memos.clone();
            let ms = s.memo_seen.clone();
            el().size(200.0, 80.0).child(memo("scaled-label", 0u8, move || {
                m.set(m.get() + 1);
                ms.set(scale);
                text(format!("{scale:.2}"))
            }))
        },
        (200.0, 80.0),
        Env::new(true, 1.0),
    );

    assert_eq!(rt.system_text_scale(), 1.0);
    rt.frame(0.0);
    assert_eq!(seen.get(), 1.0);
    assert_eq!(memo_seen.get(), 1.0);
    assert_eq!(views.get(), 1);
    assert_eq!(memos.get(), 1);

    // Repeating the same value does not mark dirty or rebuild view/memo.
    assert!(!rt.core_mut().set_system_text_scale(1.0));
    rt.frame(0.0);
    assert_eq!(views.get(), 1);
    assert_eq!(memos.get(), 1);

    // Changing to 1.5 marks dirty, re-runs view, and invalidates memos.
    assert!(rt.core_mut().set_system_text_scale(1.5));
    assert_eq!(rt.system_text_scale(), 1.5);
    rt.frame(0.0);
    assert_eq!(seen.get(), 1.5);
    assert_eq!(memo_seen.get(), 1.5);
    assert_eq!(views.get(), 2);
    assert_eq!(memos.get(), 2);

    // Repeating 1.5 is a no-op.
    assert!(!rt.core_mut().set_system_text_scale(1.5));
    rt.frame(0.0);
    assert_eq!(views.get(), 2);
    assert_eq!(memos.get(), 2);

    // Invalid (NaN / 0 / negative) values fall back to 1.0 and trigger a rebuild from 1.5.
    assert!(rt.core_mut().set_system_text_scale(f32::NAN));
    assert_eq!(rt.system_text_scale(), 1.0);
    rt.frame(0.0);
    assert_eq!(seen.get(), 1.0);
    assert_eq!(memo_seen.get(), 1.0);
    assert_eq!(views.get(), 3);
    assert_eq!(memos.get(), 3);

    assert!(!rt.core_mut().set_system_text_scale(-2.0));
    assert_eq!(rt.system_text_scale(), 1.0);
}

#[test]
fn refresh_accessibility_preferences_updates_system_text_scale() {
    let mut rt = Runtime::new(
        (),
        |_: &(), cx: &mut Cx<()>| text(format!("{}", cx.system_text_scale())),
        (160.0, 40.0),
        Env::new(true, 1.0),
    );
    let _g = test_overrides::set(1.75);
    crate::input::host_events::refresh_accessibility_preferences(rt.core_mut());
    assert_eq!(rt.system_text_scale(), 1.75);
}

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
fn cached_linux_text_scale_fallback_reads_once_off_calling_thread_and_notifies_on_late_change() {
    static CACHE: CachedTextScale = CachedTextScale::new();
    let gate = Gate::new();
    let gate_worker = Arc::clone(&gate);
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_worker = Arc::clone(&calls);
    let notified = Arc::new(AtomicUsize::new(0));
    let notified_worker = Arc::clone(&notified);
    let caller_thread = std::thread::current().id();
    let worker_thread = Arc::new(Mutex::new(None));
    let worker_thread_out = Arc::clone(&worker_thread);
    let (late_tx, late_rx) = mpsc::channel();

    let initial = CACHE.get_or_init_with(
        Duration::ZERO,
        move || {
            calls_worker.fetch_add(1, Ordering::SeqCst);
            *worker_thread_out.lock().unwrap() = Some(std::thread::current().id());
            gate_worker.enter_and_wait();
            Some(1.25)
        },
        move || {
            notified_worker.fetch_add(1, Ordering::SeqCst);
            late_tx.send(()).ok();
        },
    );
    assert_eq!(initial, DEFAULT, "timed-out launch falls back to 1.0");
    gate.wait_entered();
    assert_eq!(CACHE.get_or_init(|| panic!("must not respawn while pending")), DEFAULT);
    assert_eq!(notified.load(Ordering::SeqCst), 0);

    gate.release();
    late_rx.recv().expect("late non-default text scale must notify windows");
    CACHE.wait_ready();
    assert!(CACHE.late_changed());
    assert_eq!(CACHE.get_or_init(|| Some(2.0)), 1.25);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(notified.load(Ordering::SeqCst), 1);
    assert_ne!(*worker_thread.lock().unwrap(), Some(caller_thread));
}

#[test]
fn linux_x11_with_xft_dpi_suppresses_gnome_text_scaling_factor_to_avoid_double_scaling() {
    // GNOME X11 / XWayland multiplies text-scaling-factor into Xft/DPI (96 * scale * factor),
    // which winit already folds into window.scale_factor(). Reporting 1.25 / 1.5 again would
    // square text scaling to 1.5625x / 2.25x.
    assert_eq!(resolve_linux_scale(LinuxDisplay::X11, Some(120.0), false, 1.25), 1.0);
    assert_eq!(resolve_linux_scale(LinuxDisplay::X11, Some(144.0), false, 1.5), 1.0);
    assert_eq!(resolve_linux_scale(LinuxDisplay::X11, Some(240.0), false, 1.25), 1.0);
    assert_eq!(resolve_linux_scale(LinuxDisplay::X11, Some(288.0), false, 1.5), 1.0);
    assert_eq!(resolve_linux_scale(LinuxDisplay::X11, Some(96.0), false, 1.0), 1.0);
}

#[test]
fn linux_x11_without_xft_dpi_preserves_non_gnome_and_explicit_text_scale() {
    // Minimal non-GNOME X11 WMs without Xft/DPI or Xft.dpi keep 1.0 by default, and preserve an
    // explicit text-scaling-factor because winit fell back to RandR physical DPI (not Xft.dpi).
    assert_eq!(resolve_linux_scale(LinuxDisplay::X11, None, false, 1.0), 1.0);
    assert_eq!(resolve_linux_scale(LinuxDisplay::X11, None, false, 1.25), 1.25);
    assert_eq!(resolve_linux_scale(LinuxDisplay::X11, None, false, 1.5), 1.5);

    // Non-positive or non-finite Xft.dpi values are ignored just like absent Xft.dpi.
    assert_eq!(resolve_linux_scale(LinuxDisplay::X11, Some(0.0), false, 1.25), 1.25);
    assert_eq!(resolve_linux_scale(LinuxDisplay::X11, Some(-96.0), false, 1.25), 1.25);
    assert_eq!(resolve_linux_scale(LinuxDisplay::X11, Some(f64::NAN), false, 1.25), 1.25);
    assert_eq!(resolve_linux_scale(LinuxDisplay::X11, Some(f64::INFINITY), false, 1.25), 1.25);

    // When WINIT_X11_SCALE_FACTOR overrides Xft.dpi, winit ignores Xft/DPI, so OS text scale stays.
    assert!(!winit_x11_scale_override(None));
    assert!(!winit_x11_scale_override(Some("")));
    assert!(winit_x11_scale_override(Some("randr")));
    assert!(winit_x11_scale_override(Some("1.0")));
    assert_eq!(resolve_linux_scale(LinuxDisplay::X11, Some(120.0), true, 1.25), 1.25);
    assert_eq!(resolve_linux_scale(LinuxDisplay::X11, Some(144.0), true, 1.5), 1.5);
}

#[test]
fn linux_wayland_preserves_text_scaling_factor_even_when_xwayland_has_xft_dpi() {
    assert_eq!(resolve_linux_scale(LinuxDisplay::Wayland, None, false, 1.0), 1.0);
    assert_eq!(resolve_linux_scale(LinuxDisplay::Wayland, None, false, 1.25), 1.25);
    assert_eq!(resolve_linux_scale(LinuxDisplay::Wayland, None, false, 1.5), 1.5);
    // On GNOME Wayland, XWayland still exports Xft.dpi, but native Wayland windows ignore it.
    assert_eq!(resolve_linux_scale(LinuxDisplay::Wayland, Some(120.0), false, 1.25), 1.25);
    assert_eq!(resolve_linux_scale(LinuxDisplay::Wayland, Some(144.0), false, 1.5), 1.5);
    // Headless / pre-event-loop preserves sanitized OS scale.
    assert_eq!(resolve_linux_scale(LinuxDisplay::Unknown, None, false, 1.25), 1.25);
}

#[test]
fn linux_display_state_tracks_wayland_x11_xft_dpi_and_live_refresh() {
    // Native Wayland: never probes X11, preserves 1.25 and 1.5 on both current() and cached().
    let wayland = LinuxDisplayState::new();
    wayland.set_display(true, false, false, || panic!("Wayland must not probe X11 Xft.dpi"));
    assert_eq!(wayland.display(), LinuxDisplay::Wayland);
    assert_eq!(wayland.resolve_current(false, false, || panic!("no X11 probe"), || 1.25), 1.25);
    assert_eq!(wayland.resolve_cached(false, || 1.5), 1.5);

    // X11 with Xft.dpi (GNOME X11 / XWayland): suppresses 1.25 and 1.5 to 1.0 with zero I/O on cached().
    let x11_xft = LinuxDisplayState::new();
    let probes = Cell::new(0usize);
    x11_xft.set_display(false, false, false, || {
        probes.set(probes.get() + 1);
        Some(120.0)
    });
    assert_eq!(x11_xft.display(), LinuxDisplay::X11);
    assert_eq!(probes.get(), 1);
    assert_eq!(x11_xft.resolve_current(false, false, || panic!("already cached"), || 1.25), 1.0);
    assert_eq!(x11_xft.resolve_cached(false, || panic!("suppressed on X11 with Xft.dpi")), 1.0);

    // X11 without Xft.dpi: preserves non-GNOME 1.0 and explicit 1.25 until Xft.dpi appears on refresh.
    let x11_plain = LinuxDisplayState::new();
    x11_plain.set_display(false, false, false, || None);
    assert_eq!(x11_plain.resolve_current(false, false, || panic!("cached absent"), || 1.0), 1.0);
    assert_eq!(x11_plain.resolve_cached(false, || 1.25), 1.25);
    x11_plain.refresh_x11_dpi(false, || Some(144.0));
    assert_eq!(x11_plain.resolve_cached(false, || 1.5), 1.0);

    // X11 with WINIT_X11_SCALE_FACTOR override: skips Xft.dpi probe and preserves OS text scale.
    let x11_override = LinuxDisplayState::new();
    x11_override.set_display(false, false, true, || panic!("override bypasses Xft.dpi"));
    assert_eq!(x11_override.resolve_current(false, true, || panic!("override"), || 1.25), 1.25);
    assert_eq!(x11_override.resolve_cached(false, || 1.5), 1.5);

    // left_to_app returns 1.0 without probing X11 or OS text scale.
    let left_to_app = LinuxDisplayState::new();
    left_to_app.set_display(false, true, false, || panic!("left_to_app must not probe X11"));
    assert_eq!(left_to_app.resolve_current(true, false, || panic!("no probe"), || panic!("no OS read")), 1.0);
    assert_eq!(left_to_app.resolve_cached(true, || panic!("no OS read")), 1.0);
}

#[test]
fn text_scale_presets_and_test_overrides_take_precedence_on_x11_and_wayland() {
    // RUNE_TEXT_SCALE still takes effect on X11 even when Xft.dpi suppresses OS text-scaling-factor.
    let x11_preset = resolve_with_overrides(
        None,
        parse_env("1.5"),
        || resolve_linux_scale(LinuxDisplay::X11, Some(120.0), false, 1.25),
    );
    assert_eq!(x11_preset, 1.5);

    // Test override beats both RUNE_TEXT_SCALE and OS / X11 resolution.
    let x11_test_override = resolve_with_overrides(
        Some(1.75),
        parse_env("1.5"),
        || resolve_linux_scale(LinuxDisplay::X11, Some(120.0), false, 1.25),
    );
    assert_eq!(x11_test_override, 1.75);

    // Without overrides, Wayland keeps OS scale and X11 with Xft.dpi returns 1.0.
    let wayland_os = resolve_with_overrides(
        None,
        None,
        || resolve_linux_scale(LinuxDisplay::Wayland, Some(120.0), false, 1.25),
    );
    assert_eq!(wayland_os, 1.25);

    let x11_os = resolve_with_overrides(
        None,
        None,
        || resolve_linux_scale(LinuxDisplay::X11, Some(120.0), false, 1.25),
    );
    assert_eq!(x11_os, 1.0);
}
