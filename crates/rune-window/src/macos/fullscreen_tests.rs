//! Unit and main-thread AppKit tests for macOS fullscreen, zoom, and style-mask handling.

use rune_objc::app_kit::NSWindowStyleMask;
use rune_objc::{NSPoint, NSRect, NSSize};

use crate::dpi::PhysicalPosition;

fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

#[test]
fn fullscreen_target_window_level_maps_exclusive_borderless_and_windowed() {
    use rune_objc::app_kit::NSWindowLevel;
    use rune_objc::core_graphics::{kCGFloatingWindowLevel, kCGNormalWindowLevel};

    use super::fullscreen::{fullscreen_target_window_level, rects_approx_eq, window_level_to_ns};
    use crate::dpi::PhysicalSize;
    use crate::monitor::{
        MonitorHandle, MonitorInfo, MonitorNativeId, VideoModeHandle, VideoModeInfo,
    };
    use crate::window::{Fullscreen, WindowLevel};

    let monitor = MonitorHandle::new(MonitorInfo {
        name: Some("Test Display".into()),
        size: PhysicalSize::new(1920, 1080),
        position: PhysicalPosition::new(0, 0),
        scale_factor: 2.0,
        refresh_rate_millihertz: Some(60_000),
        native_id: MonitorNativeId::MacOS { display_id: 1 },
        video_modes: vec![],
    });
    let mode = VideoModeHandle::new(
        monitor.clone(),
        VideoModeInfo {
            size: PhysicalSize::new(1920, 1080),
            bit_depth: 32,
            refresh_rate_millihertz: 60_000,
        },
    );
    let exclusive = Fullscreen::Exclusive(mode);
    let borderless_some = Fullscreen::Borderless(Some(monitor));
    let borderless_none = Fullscreen::Borderless(None);

    let normal = kCGNormalWindowLevel as NSWindowLevel;
    let floating = kCGFloatingWindowLevel as NSWindowLevel;
    let below = (kCGNormalWindowLevel - 1) as NSWindowLevel;
    let shielding: NSWindowLevel = 1_000;

    assert_eq!(window_level_to_ns(WindowLevel::Normal), normal);
    assert_eq!(window_level_to_ns(WindowLevel::AlwaysOnTop), floating);
    assert_eq!(window_level_to_ns(WindowLevel::AlwaysOnBottom), below);

    for base in [WindowLevel::AlwaysOnBottom, WindowLevel::Normal, WindowLevel::AlwaysOnTop] {
        assert_eq!(fullscreen_target_window_level(Some(&exclusive), base, shielding), shielding + 1);
        assert_eq!(fullscreen_target_window_level(Some(&borderless_some), base, shielding), normal);
        assert_eq!(fullscreen_target_window_level(Some(&borderless_none), base, shielding), normal);
        assert_eq!(fullscreen_target_window_level(None, base, shielding), window_level_to_ns(base));
    }

    let base_rect = rect(10.0, 20.0, 800.0, 600.0);
    assert!(rects_approx_eq(base_rect, rect(10.4, 19.6, 800.4, 599.6)));
    assert!(!rects_approx_eq(base_rect, rect(10.5, 20.0, 800.0, 600.0)));
    assert!(!rects_approx_eq(base_rect, rect(10.0, 20.5, 800.0, 600.0)));
    assert!(!rects_approx_eq(base_rect, rect(10.0, 20.0, 800.5, 600.0)));
    assert!(!rects_approx_eq(base_rect, rect(10.0, 20.0, 800.0, 600.5)));
}

#[test]
fn exclusive_to_borderless_presentation_options_never_apply_windowed_opts() {
    use rune_objc::app_kit::NSApplicationPresentationOptions;

    use super::fullscreen::borderless_presentation_options_from_exclusive;

    let default_borderless = NSApplicationPresentationOptions::FullScreen
        | NSApplicationPresentationOptions::AutoHideDock
        | NSApplicationPresentationOptions::AutoHideMenuBar;
    let game_borderless = NSApplicationPresentationOptions::FullScreen
        | NSApplicationPresentationOptions::HideDock
        | NSApplicationPresentationOptions::HideMenuBar;

    // No saved options or windowed options saved during direct None -> Exclusive
    // must fall back to fullscreen-compatible borderless options.
    assert_eq!(borderless_presentation_options_from_exclusive(None, false), default_borderless);
    assert_eq!(borderless_presentation_options_from_exclusive(None, true), game_borderless);
    assert_eq!(
        borderless_presentation_options_from_exclusive(
            Some(NSApplicationPresentationOptions::Default),
            false,
        ),
        default_borderless,
    );
    assert_eq!(
        borderless_presentation_options_from_exclusive(
            Some(NSApplicationPresentationOptions::Default),
            true,
        ),
        game_borderless,
    );

    // Fullscreen options saved during Borderless -> Exclusive are preserved verbatim.
    let saved_fs = NSApplicationPresentationOptions::FullScreen
        | NSApplicationPresentationOptions::AutoHideMenuBar;
    assert_eq!(borderless_presentation_options_from_exclusive(Some(saved_fs), false), saved_fs);
    assert_eq!(borderless_presentation_options_from_exclusive(Some(saved_fs), true), saved_fs);
}

const APPKIT_CHILD_ENV: &str = "RUNE_WINDOW_APPKIT_CHILD";

type MainThreadTest = (&'static str, fn(super::MainThreadMarker));

const MAIN_THREAD_TESTS: &[MainThreadTest] = &[
    (
        concat!(module_path!(), "::simple_fullscreen_preserves_outer_frame_and_content_rect_across_cycles"),
        simple_fullscreen_preserves_outer_frame_and_content_rect_across_cycles_on_main,
    ),
    (
        concat!(module_path!(), "::non_resizable_fullsize_is_zoomed_and_set_style_mask_preserve_responder"),
        non_resizable_fullsize_is_zoomed_and_set_style_mask_preserve_responder_on_main,
    ),
    (
        concat!(module_path!(), "::exclusive_fullscreen_preserves_shield_level_and_restores_window_level"),
        exclusive_fullscreen_preserves_shield_level_and_restores_window_level_on_main,
    ),
    (
        concat!(module_path!(), "::initial_clamped_window_opens_at_clamped_size_with_frame_observer_armed"),
        initial_clamped_window_opens_at_clamped_size_with_frame_observer_armed_on_main,
    ),
    (
        concat!(module_path!(), "::initial_borderless_fullscreen_preserves_requested_frame"),
        initial_borderless_fullscreen_preserves_requested_frame_on_main,
    ),
];

fn test_key_matches(key: &str, name: &str) -> bool {
    key == name || key.strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::")) == Some(name)
}

#[allow(unsafe_code)]
extern "C" fn run_appkit_child() {
    let Some(name) = rune_core::env::var_os(APPKIT_CHILD_ENV) else {
        return;
    };
    let name = name.to_string_lossy();
    let Some(mtm) = super::MainThreadMarker::new() else {
        return;
    };
    let Some((_, body)) = MAIN_THREAD_TESTS.iter().find(|(k, _)| test_key_matches(k, &name)) else {
        return;
    };
    let passed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        rune_objc::autoreleasepool(|| body(mtm));
    }))
    .is_ok();
    std::process::exit(if passed { 0 } else { 1 });
}

#[allow(unsafe_code)]
#[used]
// SAFETY: Mach-O `__DATA,__mod_init_func` holds C-ABI function pointers invoked by dyld on the
// main thread before `main`.
#[unsafe(link_section = "__DATA,__mod_init_func")]
static RUN_APPKIT_CHILD: extern "C" fn() = run_appkit_child;

fn run_on_appkit_main() {
    let name = std::thread::current()
        .name()
        .map(str::to_owned)
        .expect("main-thread test must run on a named test thread");
    if let Some(mtm) = super::MainThreadMarker::new() {
        let (_, body) = MAIN_THREAD_TESTS
            .iter()
            .find(|(k, _)| test_key_matches(k, &name))
            .unwrap_or_else(|| panic!("{name}: missing main-thread test body"));
        rune_objc::autoreleasepool(|| body(mtm));
        return;
    }
    assert!(
        rune_core::env::var_os(APPKIT_CHILD_ENV).is_none(),
        "{name}: still off main thread in AppKit child re-run",
    );
    let exe = std::env::current_exe().expect("current test binary path");
    let status = std::process::Command::new(exe)
        .args(["--exact", &name, "--test-threads=1", "--nocapture"])
        .env(APPKIT_CHILD_ENV, &name)
        .status()
        .expect("spawn main-thread AppKit test child");
    assert!(status.success(), "{name}: main-thread AppKit run failed ({status})");
}

struct TestWindowGuard {
    delegate: rune_objc::Retained<super::window_delegate::RuneWindowDelegate>,
    _app_delegate: rune_objc::Retained<super::app::RuneApplicationDelegate>,
}

impl TestWindowGuard {
    fn new(mtm: super::MainThreadMarker, attrs: crate::window::WindowAttributes) -> Self {
        // SAFETY: `mtm` proves main-thread execution.
        let app = unsafe { rune_objc::app_kit::NSApplication::shared_application() };
        let _ =
            app.set_activation_policy(rune_objc::app_kit::NSApplicationActivationPolicy::Accessory);
        let app_delegate = super::app::RuneApplicationDelegate::new(
            mtm,
            None,
            false,
            false,
            false,
            std::rc::Rc::new(super::event_loop::PanicInfo::default()),
        );
        let delegate = super::window_delegate::RuneWindowDelegate::new(&app_delegate, attrs, mtm)
            .expect("create RuneWindowDelegate for test");
        Self { delegate, _app_delegate: app_delegate }
    }
}

impl Drop for TestWindowGuard {
    fn drop(&mut self) {
        self.delegate.window().close();
    }
}

#[allow(unsafe_code)]
mod test_views {
    use std::sync::OnceLock;

    use rune_objc::app_kit::NSView;
    use rune_objc::{
        AnyObject, BOOL, Class, NSRect, Retained, Sel, YES, class, msg_send, register_once, sel,
    };

    use super::super::MainThreadMarker;
    use super::super::objc::{ENC_BOOL_0, add_m, impl_objc_subclass};

    impl_objc_subclass!(TestFocusableChildView => NSView);

    static TEST_VIEW_CLASS: OnceLock<&'static Class> = OnceLock::new();

    unsafe extern "C-unwind" fn imp_accepts_first_responder(
        _this: *mut AnyObject,
        _cmd: Sel,
    ) -> BOOL {
        YES
    }

    impl TestFocusableChildView {
        fn class() -> &'static Class {
            register_once(
                &TEST_VIEW_CLASS,
                class!(NSView),
                c"RuneWindowTestFocusableChildView",
                |b| {
                    // SAFETY: IMP signature matches `-[NSResponder acceptsFirstResponder]`.
                    unsafe {
                        add_m!(
                            b,
                            sel!(acceptsFirstResponder),
                            imp_accepts_first_responder,
                            unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL,
                            ENC_BOOL_0
                        );
                    }
                },
            )
        }

        pub(super) fn new(_mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
            let cls = Self::class();
            // SAFETY: `alloc` + designated `NSView::initWithFrame:` on the AppKit main thread
            // (`_mtm` witness) returns a `+1` retained `TestFocusableChildView`.
            let raw: *mut Self = unsafe {
                let alloc: *mut AnyObject = msg_send![cls, alloc];
                msg_send![alloc, initWithFrame: frame]
            };
            // SAFETY: `raw` is `+1` retained per the `init` method family.
            unsafe { Retained::from_retained(raw) }
                .expect("TestFocusableChildView initWithFrame: failed")
        }
    }
}

#[test]
fn simple_fullscreen_preserves_outer_frame_and_content_rect_across_cycles() {
    run_on_appkit_main();
}

fn simple_fullscreen_preserves_outer_frame_and_content_rect_across_cycles_on_main(
    mtm: super::MainThreadMarker,
) {
    use rune_objc::app_kit::NSScreen;
    use rune_objc::{BOOL, from_objc_bool, msg_send};

    use super::fullscreen::rects_approx_eq;
    use crate::dpi::{LogicalSize, Size};
    use crate::window::WindowAttributes;

    let mut attrs = WindowAttributes::default();
    attrs.visible = false;
    attrs.decorations = true;
    attrs.resizable = true;
    attrs.inner_size = Some(Size::Logical(LogicalSize::new(500.0, 360.0)));

    let guard = TestWindowGuard::new(mtm, attrs);
    let delegate = &guard.delegate;
    let screen = delegate.window().screen().or_else(|| {
        // SAFETY: `mtm` proves main-thread execution.
        unsafe { NSScreen::main_screen() }
    });
    if screen.is_none() {
        return;
    }

    let orig_mask = delegate.window().style_mask();
    let orig_frame = delegate.window().frame();
    let orig_content = delegate.window().content_rect_for_frame_rect(orig_frame);
    assert!(
        orig_frame.size.height > orig_content.size.height,
        "titled window must include titlebar height: frame={orig_frame:?}, content={orig_content:?}",
    );

    for cycle in 0..3 {
        assert!(delegate.set_simple_fullscreen(true), "cycle {cycle}: enter simple fullscreen");
        assert!(delegate.simple_fullscreen(), "cycle {cycle}: simple_fullscreen active");
        assert!(delegate.set_simple_fullscreen(false), "cycle {cycle}: exit simple fullscreen");
        assert!(!delegate.simple_fullscreen(), "cycle {cycle}: simple_fullscreen inactive");

        let frame = delegate.window().frame();
        let content = delegate.window().content_rect_for_frame_rect(frame);
        assert_eq!(delegate.window().style_mask(), orig_mask, "cycle {cycle}: styleMask mismatch");
        // SAFETY: `delegate.window()` is a live `RuneWindow` on the main thread.
        let movable: BOOL = unsafe { msg_send![delegate.window(), isMovable] };
        assert!(from_objc_bool(movable), "cycle {cycle}: window must be movable after exit");
        assert!(
            rects_approx_eq(frame, orig_frame),
            "cycle {cycle}: outer frame drifted: got {frame:?}, expected {orig_frame:?}",
        );
        assert!(
            rects_approx_eq(content, orig_content),
            "cycle {cycle}: content rect drifted: got {content:?}, expected {orig_content:?}",
        );
    }
}

#[test]
fn non_resizable_fullsize_is_zoomed_and_set_style_mask_preserve_responder() {
    run_on_appkit_main();
}

fn non_resizable_fullsize_is_zoomed_and_set_style_mask_preserve_responder_on_main(
    mtm: super::MainThreadMarker,
) {
    use std::ptr;

    use rune_objc::Retained;
    use rune_objc::app_kit::NSResponder;

    use super::fullscreen::rects_approx_eq;
    use crate::dpi::{LogicalSize, Size};
    use crate::window::WindowAttributes;

    let mut attrs = WindowAttributes::default();
    attrs.visible = false;
    attrs.decorations = true;
    attrs.resizable = false;
    attrs.macos.fullsize_content_view = true;
    attrs.inner_size = Some(Size::Logical(LogicalSize::new(420.0, 300.0)));

    let guard = TestWindowGuard::new(mtm, attrs);
    let delegate = &guard.delegate;
    let window = delegate.window();

    let child = test_views::TestFocusableChildView::new(mtm, rect(0.0, 0.0, 120.0, 40.0));
    delegate.view().add_subview(&*child);
    let child_resp: &NSResponder = &*child;
    assert!(window.make_first_responder(Some(child_resp)));
    assert!(
        window.first_responder().is_some_and(|r| ptr::eq(Retained::as_ptr(&r), child_resp)),
        "child NSView must be active first responder before probing is_zoomed",
    );

    let before_mask = window.style_mask();
    assert!(before_mask.contains(NSWindowStyleMask::Titled | NSWindowStyleMask::FullSizeContentView));
    assert!(!before_mask.contains(NSWindowStyleMask::Resizable));
    let before_content = window.content_rect_for_frame_rect(window.frame());

    assert!(!delegate.is_zoomed());
    assert_eq!(window.style_mask(), before_mask, "is_zoomed must not mutate styleMask");
    assert!(
        rects_approx_eq(window.content_rect_for_frame_rect(window.frame()), before_content),
        "is_zoomed must not shift content rect",
    );
    assert!(
        window.first_responder().is_some_and(|r| ptr::eq(Retained::as_ptr(&r), child_resp)),
        "is_zoomed must preserve child NSView first responder",
    );

    // Style mask changes must preserve an attached child NSView first responder.
    let toggled = before_mask | NSWindowStyleMask::Resizable;
    delegate.set_style_mask(toggled);
    assert_eq!(window.style_mask(), toggled);
    assert!(
        window.first_responder().is_some_and(|r| ptr::eq(Retained::as_ptr(&r), child_resp)),
        "set_style_mask must preserve attached child NSView first responder",
    );
    delegate.set_style_mask(NSWindowStyleMask::Borderless);
    assert!(
        window.first_responder().is_some_and(|r| ptr::eq(Retained::as_ptr(&r), child_resp)),
        "set_style_mask to Borderless must restore attached child NSView first responder",
    );
    delegate.set_style_mask(toggled);
    assert!(
        window.first_responder().is_some_and(|r| ptr::eq(Retained::as_ptr(&r), child_resp)),
        "set_style_mask back from Borderless must preserve attached child NSView first responder",
    );

    // Detaching the child NSView causes set_style_mask to fall back safely to RuneView.
    child.remove_from_superview();
    delegate.set_style_mask(before_mask);
    assert_eq!(window.style_mask(), before_mask);
    let view = delegate.view();
    let view_resp: &NSResponder = &*view;
    assert!(
        window.first_responder().is_some_and(|r| ptr::eq(Retained::as_ptr(&r), view_resp)),
        "set_style_mask must fall back to RuneView when previous child NSView is detached",
    );
}

#[test]
fn exclusive_fullscreen_preserves_shield_level_and_restores_window_level() {
    run_on_appkit_main();
}

fn exclusive_fullscreen_preserves_shield_level_and_restores_window_level_on_main(
    mtm: super::MainThreadMarker,
) {
    use rune_objc::app_kit::NSWindowLevel;
    use rune_objc::core_graphics::CGShieldingWindowLevel;

    use super::fullscreen::window_level_to_ns;
    use crate::dpi::PhysicalSize;
    use crate::monitor::{
        MonitorHandle, MonitorInfo, MonitorNativeId, VideoModeHandle, VideoModeInfo,
    };
    use crate::window::{Fullscreen, WindowAttributes, WindowLevel};

    let mut attrs = WindowAttributes::default();
    attrs.visible = false;
    attrs.window_level = WindowLevel::AlwaysOnTop;

    let guard = TestWindowGuard::new(mtm, attrs);
    let delegate = &guard.delegate;
    assert_eq!(delegate.state().window_level.get(), WindowLevel::AlwaysOnTop);
    assert_eq!(delegate.window().level(), window_level_to_ns(WindowLevel::AlwaysOnTop));

    let synthetic_monitor = MonitorHandle::new(MonitorInfo {
        name: Some("Synthetic".into()),
        size: PhysicalSize::new(1920, 1080),
        position: PhysicalPosition::new(0, 0),
        scale_factor: 2.0,
        refresh_rate_millihertz: Some(60_000),
        native_id: MonitorNativeId::Unknown(0),
        video_modes: vec![],
    });
    let mode = VideoModeHandle::new(
        synthetic_monitor,
        VideoModeInfo {
            size: PhysicalSize::new(1920, 1080),
            bit_depth: 32,
            refresh_rate_millihertz: 60_000,
        },
    );
    delegate.state().fullscreen.replace(Some(Fullscreen::Exclusive(mode)));
    // SAFETY: Stateless CoreGraphics query for the shielding window level.
    let shield_level = unsafe { CGShieldingWindowLevel() } as NSWindowLevel + 1;
    delegate.reassert_exclusive_fullscreen_level();
    assert_eq!(delegate.window().level(), shield_level);

    // Updating window_level while Exclusive is active records it without demoting below shield.
    delegate.set_window_level(WindowLevel::AlwaysOnBottom);
    assert_eq!(delegate.state().window_level.get(), WindowLevel::AlwaysOnBottom);
    assert_eq!(delegate.window().level(), shield_level);

    // Restoring from fullscreen restores the recorded non-fullscreen window level.
    delegate.restore_state_from_fullscreen();
    assert_eq!(delegate.window().level(), window_level_to_ns(WindowLevel::AlwaysOnBottom));

    // Hiding a window before native fullscreen enters releases Exclusive state & shield level.
    let mode2 = VideoModeHandle::new(
        MonitorHandle::new(MonitorInfo {
            name: Some("Synthetic".into()),
            size: PhysicalSize::new(1920, 1080),
            position: PhysicalPosition::new(0, 0),
            scale_factor: 2.0,
            refresh_rate_millihertz: Some(60_000),
            native_id: MonitorNativeId::Unknown(0),
            video_modes: vec![],
        }),
        VideoModeInfo {
            size: PhysicalSize::new(1920, 1080),
            bit_depth: 32,
            refresh_rate_millihertz: 60_000,
        },
    );
    delegate.state().initial_fullscreen.set(true);
    delegate.state().fullscreen.replace(Some(Fullscreen::Exclusive(mode2)));
    delegate.reassert_exclusive_fullscreen_level();
    assert_eq!(delegate.window().level(), shield_level);
    delegate.set_visible(false);
    assert!(delegate.state().fullscreen.borrow().is_none());
    assert!(delegate.state().pending_fullscreen.borrow().is_none());
    assert_eq!(delegate.window().level(), window_level_to_ns(WindowLevel::AlwaysOnBottom));
}

#[test]
fn clamp_initial_content_size_matches_min_then_max_and_guards_bounds() {
    use super::window::{MAX_CONTENT_EXTENT, clamp_initial_content_size, sanitize_content_bound};
    use crate::dpi::{LogicalSize, PhysicalSize, Size};

    // Exact #9471 repro: 420x300 clamped up to default 420x400 min size.
    assert_eq!(
        clamp_initial_content_size(
            NSSize::new(420.0, 300.0),
            Some(Size::Logical(LogicalSize::new(420.0, 400.0))),
            None,
            false,
        ),
        NSSize::new(420.0, 400.0),
    );
    // Above max on both axes.
    assert_eq!(
        clamp_initial_content_size(
            NSSize::new(1200.0, 900.0),
            None,
            Some(Size::Logical(LogicalSize::new(800.0, 600.0))),
            false,
        ),
        NSSize::new(800.0, 600.0),
    );
    // Both min and max applied per axis.
    assert_eq!(
        clamp_initial_content_size(
            NSSize::new(300.0, 900.0),
            Some(Size::Logical(LogicalSize::new(420.0, 400.0))),
            Some(Size::Logical(LogicalSize::new(800.0, 600.0))),
            false,
        ),
        NSSize::new(420.0, 600.0),
    );
    // `min > max` follows `set_min_inner_size` then `set_max_inner_size` (max wins).
    assert_eq!(
        clamp_initial_content_size(
            NSSize::new(450.0, 450.0),
            Some(Size::Logical(LogicalSize::new(600.0, 600.0))),
            Some(Size::Logical(LogicalSize::new(500.0, 400.0))),
            false,
        ),
        NSSize::new(500.0, 400.0),
    );
    // PhysicalSize bounds (alone or mixed with Logical) are deferred to `RuneWindowDelegate::new`
    // so they are never converted with a mismatched main-screen scale.
    for (min, max) in [
        (
            Some(Size::Physical(PhysicalSize::new(840, 800))),
            Some(Size::Physical(PhysicalSize::new(1600, 1200))),
        ),
        (
            Some(Size::Physical(PhysicalSize::new(840, 800))),
            Some(Size::Logical(LogicalSize::new(300.0, 200.0))),
        ),
        (
            Some(Size::Logical(LogicalSize::new(600.0, 600.0))),
            Some(Size::Physical(PhysicalSize::new(1000, 900))),
        ),
    ] {
        assert_eq!(
            clamp_initial_content_size(NSSize::new(420.0, 300.0), min, max, false),
            NSSize::new(420.0, 300.0),
        );
    }
    // Maximized launch skips min/max clamping (matching `clamp_inner_size_if_restored`).
    assert_eq!(
        clamp_initial_content_size(
            NSSize::new(420.0, 300.0),
            Some(Size::Logical(LogicalSize::new(600.0, 500.0))),
            Some(Size::Logical(LogicalSize::new(300.0, 200.0))),
            true,
        ),
        NSSize::new(420.0, 300.0),
    );
    // Non-finite / negative size axes become 0.0; non-finite / negative bounds fall back per axis.
    assert_eq!(
        clamp_initial_content_size(
            NSSize::new(f64::NAN, -10.0),
            Some(Size::Logical(LogicalSize::new(-5.0, f64::INFINITY))),
            Some(Size::Logical(LogicalSize::new(f64::NAN, -1.0))),
            false,
        ),
        NSSize::new(0.0, 0.0),
    );
    assert_eq!(
        clamp_initial_content_size(
            NSSize::new(300.0, 300.0),
            Some(Size::Logical(LogicalSize::new(420.0, f64::NAN))),
            Some(Size::Logical(LogicalSize::new(-1.0, 250.0))),
            false,
        ),
        NSSize::new(420.0, 250.0),
    );

    // `sanitize_content_bound` replaces `None` and invalid axes with `fallback`, and converts
    // `PhysicalSize` using a valid positive scale (falling back to 1.0 otherwise).
    assert_eq!(sanitize_content_bound(None, 2.0, 0.0), NSSize::new(0.0, 0.0));
    assert_eq!(
        sanitize_content_bound(None, 2.0, MAX_CONTENT_EXTENT),
        NSSize::new(MAX_CONTENT_EXTENT, MAX_CONTENT_EXTENT),
    );
    assert_eq!(
        sanitize_content_bound(Some(Size::Physical(PhysicalSize::new(840, 800))), 2.0, 0.0),
        NSSize::new(420.0, 400.0),
    );
    assert_eq!(
        sanitize_content_bound(Some(Size::Physical(PhysicalSize::new(840, 800))), 0.0, 0.0),
        NSSize::new(840.0, 800.0),
    );
    assert_eq!(
        sanitize_content_bound(
            Some(Size::Logical(LogicalSize::new(f64::NAN, 400.0))),
            1.0,
            0.0,
        ),
        NSSize::new(0.0, 400.0),
    );
    assert_eq!(
        sanitize_content_bound(
            Some(Size::Logical(LogicalSize::new(500.0, f64::INFINITY))),
            1.0,
            MAX_CONTENT_EXTENT,
        ),
        NSSize::new(500.0, MAX_CONTENT_EXTENT),
    );
}

#[test]
fn initial_clamped_window_opens_at_clamped_size_with_frame_observer_armed() {
    run_on_appkit_main();
}

fn initial_clamped_window_opens_at_clamped_size_with_frame_observer_armed_on_main(
    mtm: super::MainThreadMarker,
) {
    use crate::dpi::{LogicalSize, Size};
    use crate::window::WindowAttributes;

    let mut min_attrs = WindowAttributes::default();
    min_attrs.visible = false;
    min_attrs.inner_size = Some(Size::Logical(LogicalSize::new(420.0, 300.0)));
    min_attrs.min_inner_size = Some(Size::Logical(LogicalSize::new(420.0, 400.0)));
    let min_guard = TestWindowGuard::new(mtm, min_attrs);
    let min_content = min_guard
        .delegate
        .window()
        .content_rect_for_frame_rect(min_guard.delegate.window().frame())
        .size;
    assert_eq!(min_content, NSSize::new(420.0, 400.0));
    let view = min_guard.delegate.view();
    assert!(view.view_state().observing_frame.get());
    // Calling `begin_frame_observations` again is a safe no-op.
    view.begin_frame_observations();
    assert!(view.view_state().observing_frame.get());

    let mut max_attrs = WindowAttributes::default();
    max_attrs.visible = false;
    max_attrs.inner_size = Some(Size::Logical(LogicalSize::new(900.0, 700.0)));
    max_attrs.max_inner_size = Some(Size::Logical(LogicalSize::new(500.0, 450.0)));
    let max_guard = TestWindowGuard::new(mtm, max_attrs);
    let max_content = max_guard
        .delegate
        .window()
        .content_rect_for_frame_rect(max_guard.delegate.window().frame())
        .size;
    assert_eq!(max_content, NSSize::new(500.0, 450.0));
    assert!(max_guard.delegate.view().view_state().observing_frame.get());

    // Deferred `Size::Physical` bound clamps against the attached window's live scale factor,
    // and non-finite/negative bound axes fall back without corrupting content size.
    let live_scale = min_guard.delegate.scale_factor();
    let mut phys_attrs = WindowAttributes::default();
    phys_attrs.visible = false;
    phys_attrs.inner_size = Some(Size::Logical(LogicalSize::new(300.0, 300.0)));
    phys_attrs.min_inner_size = Some(Size::Physical(crate::dpi::PhysicalSize::new(
        (460.0 * live_scale).round() as u32,
        (420.0 * live_scale).round() as u32,
    )));
    phys_attrs.max_inner_size = Some(Size::Logical(LogicalSize::new(f64::NAN, -1.0)));
    let phys_guard = TestWindowGuard::new(mtm, phys_attrs);
    let phys_content = phys_guard
        .delegate
        .window()
        .content_rect_for_frame_rect(phys_guard.delegate.window().frame())
        .size;
    assert_eq!(phys_content, NSSize::new(460.0, 420.0));
    assert!(phys_guard.delegate.view().view_state().observing_frame.get());
}

#[test]
fn initial_borderless_fullscreen_preserves_requested_frame() {
    run_on_appkit_main();
}

#[allow(unsafe_code)]
fn initial_borderless_fullscreen_preserves_requested_frame_on_main(mtm: super::MainThreadMarker) {
    use rune_objc::app_kit::NSScreen;

    use crate::dpi::{LogicalPosition, LogicalSize, Position, Size};
    use crate::window::{Fullscreen, WindowAttributes};

    // SAFETY: `mtm` proves main-thread execution.
    let Some(main) = (unsafe { NSScreen::main_screen() }) else {
        return;
    };
    let main_frame = main.frame();
    if main_frame.size.width < 600.0 || main_frame.size.height < 500.0 {
        return;
    }
    let top_left = super::monitor::flip_window_screen_coordinates(main_frame);
    let mut attrs = WindowAttributes::default();
    attrs.visible = false;
    attrs.position = Some(Position::Logical(LogicalPosition::new(top_left.x + 80.0, top_left.y + 80.0)));
    attrs.inner_size = Some(Size::Logical(LogicalSize::new(420.0, 320.0)));
    attrs.fullscreen = Some(Fullscreen::Borderless(None));
    let guard = TestWindowGuard::new(mtm, attrs);
    let content = guard
        .delegate
        .window()
        .content_rect_for_frame_rect(guard.delegate.window().frame());
    assert_eq!(content.size, NSSize::new(420.0, 320.0));
    assert_eq!(
        guard.delegate.state().pending_fullscreen.borrow().as_ref(),
        Some(&Fullscreen::Borderless(None)),
    );
}

#[test]
fn resolve_initial_frame_places_borderless_fullscreen_on_saved_secondary_monitor() {
    use super::initial_frame::{ScreenSnapshot, resolve_initial_frame};
    use crate::dpi::{LogicalPosition, LogicalSize, PhysicalSize, Position, Size};
    use crate::monitor::{MonitorHandle, MonitorInfo, MonitorNativeId};
    use crate::window::{Fullscreen, WindowAttributes};

    // Primary 2x (1512x982) at AppKit (0, 0); secondary 1x (1920x1080) to the right, top-aligned
    // (AppKit y = 982 - 1080 = -98); tertiary 2x (1440x900) to the left and above
    // (top-left (-1440, -200) -> AppKit y = 982 - 900 - (-200) = 282).
    let main_h = 982.0;
    let primary = ScreenSnapshot { frame: rect(0.0, 0.0, 1512.0, 982.0), scale: 2.0 };
    let right_1x = ScreenSnapshot { frame: rect(1512.0, -98.0, 1920.0, 1080.0), scale: 1.0 };
    let left_above = ScreenSnapshot { frame: rect(-1440.0, 282.0, 1440.0, 900.0), scale: 2.0 };
    let screens = [primary, right_1x, left_above];

    // 1. Secondary 1x monitor with mixed DPI (Logical position + Physical size): must use 1.0 scale
    //    and stay on `right_1x`, preserving the restored frame instead of `primary.frame`.
    let mut attrs = WindowAttributes::default();
    attrs.position = Some(Position::Logical(LogicalPosition::new(1600.0, 100.0)));
    attrs.inner_size = Some(Size::Physical(PhysicalSize::new(1280, 800)));
    attrs.fullscreen = Some(Fullscreen::Borderless(None));
    let out = resolve_initial_frame(&attrs, None, Some(primary), &screens, main_h);
    assert!(out.is_fullscreen);
    assert!(!out.should_center);
    assert_eq!(out.frame, rect(1600.0, 82.0, 1280.0, 800.0));

    // 2. Negative X/Y monitor with different height.
    attrs.position = Some(Position::Logical(LogicalPosition::new(-1200.0, -100.0)));
    attrs.inner_size = Some(Size::Logical(LogicalSize::new(900.0, 600.0)));
    let out = resolve_initial_frame(&attrs, None, Some(primary), &screens, main_h);
    assert_eq!(out.frame, rect(-1200.0, 482.0, 900.0, 600.0));

    // 3. Straddling boundary (mostly on `right_1x`): picks `right_1x` and clamps wholly inside it.
    attrs.position = Some(Position::Logical(LogicalPosition::new(1400.0, 50.0)));
    attrs.inner_size = Some(Size::Logical(LogicalSize::new(1000.0, 700.0)));
    let out = resolve_initial_frame(&attrs, None, Some(primary), &screens, main_h);
    assert_eq!(out.frame, rect(1512.0, 232.0, 1000.0, 700.0));

    // 4. Completely off-screen (disconnected monitor): falls back to `main_screen.frame`.
    attrs.position = Some(Position::Logical(LogicalPosition::new(9000.0, 9000.0)));
    let out = resolve_initial_frame(&attrs, None, Some(primary), &screens, main_h);
    assert_eq!(out.frame, primary.frame);
    assert!(!out.should_center);

    // 5. Explicit `Borderless(Some(mon))` with no position uses target frame without centering.
    let mon = MonitorHandle::new(MonitorInfo {
        name: Some("Right".into()),
        size: PhysicalSize::new(1920, 1080),
        position: PhysicalPosition::new(1512, 0),
        scale_factor: 1.0,
        refresh_rate_millihertz: Some(60_000),
        native_id: MonitorNativeId::MacOS { display_id: 2 },
        video_modes: vec![],
    });
    attrs.position = None;
    attrs.fullscreen = Some(Fullscreen::Borderless(Some(mon.clone())));
    let out = resolve_initial_frame(&attrs, Some(right_1x), Some(primary), &screens, main_h);
    assert_eq!(out.frame, right_1x.frame);
    assert!(!out.should_center);

    // 6. Explicit `Borderless(Some(mon))` with stale position on `primary` still targets `right_1x`.
    attrs.position = Some(Position::Logical(LogicalPosition::new(100.0, 100.0)));
    let out = resolve_initial_frame(&attrs, Some(right_1x), Some(primary), &screens, main_h);
    assert_eq!(out.frame, right_1x.frame);

    // 7. Explicit `Borderless(Some(mon))` with saved position on `right_1x` keeps restored frame.
    attrs.position = Some(Position::Logical(LogicalPosition::new(1600.0, 100.0)));
    attrs.inner_size = Some(Size::Physical(PhysicalSize::new(1280, 800)));
    let out = resolve_initial_frame(&attrs, Some(right_1x), Some(primary), &screens, main_h);
    assert_eq!(out.frame, rect(1600.0, 82.0, 1280.0, 800.0));

    // 8. `Borderless(None)` with no position uses `main_screen.frame` without centering.
    attrs.position = None;
    attrs.fullscreen = Some(Fullscreen::Borderless(None));
    let out = resolve_initial_frame(&attrs, None, Some(primary), &screens, main_h);
    assert_eq!(out.frame, primary.frame);
    assert!(!out.should_center);
}

#[test]
fn fit_frame_on_screen_and_sync_borderless_monitor_handle_moves() {
    use super::initial_frame::{fit_frame_on_screen, sync_borderless_fullscreen_monitor};
    use crate::dpi::PhysicalSize;
    use crate::monitor::{
        MonitorHandle, MonitorInfo, MonitorNativeId, VideoModeHandle, VideoModeInfo,
    };
    use crate::window::Fullscreen;

    // Moving a 3440x1440 window onto a smaller 1440x900 negative-X screen must clamp wholly inside
    // the target screen so `NSWindow.screen` resolves to the target before `toggleFullScreen:`.
    let target = rect(-1440.0, 0.0, 1440.0, 900.0);
    assert_eq!(fit_frame_on_screen(rect(0.0, 0.0, 3440.0, 1440.0), target), target);

    let make_mon = |id| {
        MonitorHandle::new(MonitorInfo {
            name: None,
            size: PhysicalSize::new(1920, 1080),
            position: PhysicalPosition::new(0, 0),
            scale_factor: 1.0,
            refresh_rate_millihertz: Some(60_000),
            native_id: MonitorNativeId::MacOS { display_id: id },
            video_modes: vec![],
        })
    };
    let (m1, m2) = (make_mon(1), make_mon(2));
    let mut slot = Some(Fullscreen::Borderless(Some(m1.clone())));
    // Ignored mid-transition or when not actually in native fullscreen.
    sync_borderless_fullscreen_monitor(&mut slot, true, true, Some(m2.clone()));
    assert_eq!(slot, Some(Fullscreen::Borderless(Some(m1.clone()))));
    sync_borderless_fullscreen_monitor(&mut slot, false, false, Some(m2.clone()));
    assert_eq!(slot, Some(Fullscreen::Borderless(Some(m1.clone()))));
    // Updated once settled in fullscreen (e.g. Mission Control Space drag).
    sync_borderless_fullscreen_monitor(&mut slot, false, true, Some(m2.clone()));
    assert_eq!(slot, Some(Fullscreen::Borderless(Some(m2.clone()))));

    let mode = VideoModeHandle::new(
        m1,
        VideoModeInfo {
            size: PhysicalSize::new(1920, 1080),
            bit_depth: 32,
            refresh_rate_millihertz: 60_000,
        },
    );
    let mut exclusive = Some(Fullscreen::Exclusive(mode.clone()));
    sync_borderless_fullscreen_monitor(&mut exclusive, false, true, Some(m2));
    assert_eq!(exclusive, Some(Fullscreen::Exclusive(mode)));
}
