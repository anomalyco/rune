//! Subprocess main-thread AppKit regression tests for macOS `EventLoop::run_app` panic propagation
//! and `RuneApplicationDelegate` exit idempotence / post-exit suppression.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::ffi::c_void;
use std::os::unix::process::ExitStatusExt;
use std::panic::{AssertUnwindSafe, catch_unwind, panic_any};
use std::process::Command;
use std::rc::Rc;

use rune_objc::app_kit::NSApplication;
use rune_objc::autoreleasepool;

use super::MainThreadMarker;
use super::app::RuneApplicationDelegate;
use super::event_loop::{PanicInfo, RunLoop};
use crate::event::{Event, WindowEvent};
use crate::event_loop::{ActiveEventLoop, ApplicationHandler, EventLoop};
use crate::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
use crate::window::WindowId;

const CHILD_ENV: &str = "RUNE_WINDOW_EVENT_LOOP_CHILD";

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const c_void);
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGSessionCopyCurrentDictionary() -> *const c_void;
}

/// Returns whether this process can reach a macOS window server session.
fn window_server_session() -> bool {
    // SAFETY: Copy-rule CoreGraphics query; a non-null dictionary is released once.
    unsafe {
        let session = CGSessionCopyCurrentDictionary();
        if session.is_null() {
            return false;
        }
        CFRelease(session);
    }
    true
}

#[derive(Debug, PartialEq, Eq)]
struct TypedPanic(u32);

type ChildBody = (&'static str, fn(MainThreadMarker));

const CHILD_TESTS: &[ChildBody] = &[
    (
        "run_app_propagates_typed_panic_from_exiting",
        run_app_propagates_typed_panic_from_exiting_on_main,
    ),
    (
        "run_app_propagates_typed_panic_from_resumed_and_skips_exiting",
        run_app_propagates_typed_panic_from_resumed_and_skips_exiting_on_main,
    ),
    (
        "run_app_propagates_typed_panic_from_early_resumed_and_skips_callbacks",
        run_app_propagates_typed_panic_from_early_resumed_and_skips_callbacks_on_main,
    ),
    (
        "run_app_returns_ok_on_clean_exit_after_exiting_runs",
        run_app_returns_ok_on_clean_exit_after_exiting_runs_on_main,
    ),
    (
        "terminate_exits_101_when_exiting_panics",
        terminate_exits_101_when_exiting_panics_on_main,
    ),
    (
        "internal_exit_is_idempotent_and_suppresses_post_exit_events",
        internal_exit_is_idempotent_and_suppresses_post_exit_events_on_main,
    ),
    (
        "unmark_text_commits_and_preserves_ime_document",
        super::ime_tests::unmark_text_commits_and_preserves_ime_document_on_main,
    ),
    (
        "intermediate_commit_preserves_order",
        super::ime_tests::intermediate_commit_preserves_order_on_main,
    ),
    #[cfg(not(feature = "apple-private-apis"))]
    ("ctrl_tab_and_ctrl_shift_tab_deliver_to_rune_view", ctrl_tab::deliver_to_rune_view),
    #[cfg(not(feature = "apple-private-apis"))]
    ("ctrl_tab_preserves_local_event_monitors", ctrl_tab::preserves_local_event_monitors),
    #[cfg(not(feature = "apple-private-apis"))]
    ("ctrl_tab_blocked_during_menu_tracking_when_unarmed", ctrl_tab::blocked_during_menu_tracking),
    #[cfg(not(feature = "apple-private-apis"))]
    ("ctrl_tab_rejects_hidden_and_non_key_windows", ctrl_tab::rejects_hidden_and_non_key_windows),
    #[cfg(not(feature = "apple-private-apis"))]
    ("ctrl_tab_yields_to_enabled_menu_key_equivalent", ctrl_tab::yields_to_enabled_menu_key_equivalent),
    #[cfg(not(feature = "apple-private-apis"))]
    ("ctrl_tab_ignores_plain_child_nsview_first_responder", ctrl_tab::ignores_plain_child_nsview),
];

extern "C" fn run_event_loop_child() {
    let Some(name) = rune_core::env::var_os(CHILD_ENV) else {
        return;
    };
    let name = name.to_string_lossy();
    let target: &str = &name;
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Some((_, body)) = CHILD_TESTS.iter().find(|(k, _)| *k == target) else {
        return;
    };
    let passed = catch_unwind(AssertUnwindSafe(|| autoreleasepool(|| body(mtm)))).is_ok();
    std::process::exit(if passed { 0 } else { 1 });
}

#[used]
// SAFETY: Mach-O `__DATA,__mod_init_func` holds C-ABI function pointers invoked by dyld on the
// main thread before `main`.
#[unsafe(link_section = "__DATA,__mod_init_func")]
static RUN_EVENT_LOOP_CHILD: extern "C" fn() = run_event_loop_child;

pub(super) fn run_child_expect(case: &str, expected_code: i32, requires_window_server: bool) {
    if requires_window_server && !window_server_session() {
        return;
    }
    assert!(
        rune_core::env::var_os(CHILD_ENV).is_none(),
        "{case}: child env still set in parent process",
    );
    let exe = std::env::current_exe().expect("current test binary path");
    let out = Command::new(exe)
        .args(["--list"])
        .env_remove("RUNE_WINDOW_APPKIT_CHILD")
        .env(CHILD_ENV, case)
        .env("RUST_BACKTRACE", "0")
        .output()
        .expect("spawn main-thread event-loop test child");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert_eq!(out.status.signal(), None, "{case}: aborted with signal {:?}\n{log}", out.status);
    assert_eq!(
        out.status.code(),
        Some(expected_code),
        "{case}: expected exit code {expected_code}, got {:?}\n{log}",
        out.status,
    );
}

fn build_accessory_event_loop() -> EventLoop<()> {
    let mut builder = EventLoop::builder();
    builder
        .with_activation_policy(ActivationPolicy::Accessory)
        .with_default_menu(false)
        .with_activate_ignoring_other_apps(false);
    builder.build().expect("build accessory EventLoop")
}

struct ExitingPanicHandler {
    exiting_calls: usize,
}

impl ApplicationHandler for ExitingPanicHandler {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        event_loop.exit();
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}

    fn exiting(&mut self, _: &ActiveEventLoop) {
        self.exiting_calls += 1;
        panic_any(TypedPanic(11061));
    }
}

fn run_app_propagates_typed_panic_from_exiting_on_main(_mtm: MainThreadMarker) {
    let event_loop = build_accessory_event_loop();
    let mut handler = ExitingPanicHandler { exiting_calls: 0 };
    let caught = catch_unwind(AssertUnwindSafe(|| event_loop.run_app(&mut handler)));
    let payload = caught.expect_err("panic in exiting must unwind out of run_app");
    assert_eq!(payload.downcast_ref::<TypedPanic>(), Some(&TypedPanic(11061)));
    assert_eq!(handler.exiting_calls, 1);
}

struct ResumedPanicHandler {
    exiting_calls: usize,
}

impl ApplicationHandler for ResumedPanicHandler {
    fn resumed(&mut self, _: &ActiveEventLoop) {
        panic_any(TypedPanic(1));
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}

    fn exiting(&mut self, _: &ActiveEventLoop) {
        self.exiting_calls += 1;
    }
}

fn run_app_propagates_typed_panic_from_resumed_and_skips_exiting_on_main(_mtm: MainThreadMarker) {
    let event_loop = build_accessory_event_loop();
    let mut handler = ResumedPanicHandler { exiting_calls: 0 };
    let caught = catch_unwind(AssertUnwindSafe(|| event_loop.run_app(&mut handler)));
    let payload = caught.expect_err("panic in resumed must unwind out of run_app");
    assert_eq!(payload.downcast_ref::<TypedPanic>(), Some(&TypedPanic(1)));
    assert_eq!(handler.exiting_calls, 0, "exiting must not run after a resumed panic");
}

#[derive(Default)]
struct EarlyResumedPanicHandler {
    panicked: bool,
    callbacks_after_panic: usize,
    exiting_calls: usize,
}

impl ApplicationHandler for EarlyResumedPanicHandler {
    fn new_events(&mut self, _: &ActiveEventLoop, _: crate::event::StartCause) {
        if self.panicked {
            self.callbacks_after_panic += 1;
        }
    }

    fn resumed(&mut self, _: &ActiveEventLoop) {
        if self.panicked {
            self.callbacks_after_panic += 1;
            return;
        }
        self.panicked = true;
        panic_any(TypedPanic(13003));
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {
        if self.panicked {
            self.callbacks_after_panic += 1;
        }
    }

    fn about_to_wait(&mut self, _: &ActiveEventLoop) {
        if self.panicked {
            self.callbacks_after_panic += 1;
        }
    }

    fn exiting(&mut self, _: &ActiveEventLoop) {
        self.exiting_calls += 1;
        if self.panicked {
            self.callbacks_after_panic += 1;
        }
    }
}

fn run_app_propagates_typed_panic_from_early_resumed_and_skips_callbacks_on_main(
    _mtm: MainThreadMarker,
) {
    // Leave activation policy unset so `applicationWillFinishLaunching:` dispatches init early.
    let mut builder = EventLoop::builder();
    builder
        .with_init_before_finish_launching(true)
        .with_default_menu(false)
        .with_activate_ignoring_other_apps(false);
    let event_loop = builder.build().expect("build early-init EventLoop");
    let mut handler = EarlyResumedPanicHandler::default();
    let caught = catch_unwind(AssertUnwindSafe(|| event_loop.run_app(&mut handler)));
    let payload = caught.expect_err("panic in early resumed must unwind out of run_app");
    assert_eq!(payload.downcast_ref::<TypedPanic>(), Some(&TypedPanic(13003)));
    assert_eq!(handler.callbacks_after_panic, 0, "no callbacks may run after an early panic");
    assert_eq!(handler.exiting_calls, 0, "exiting must not run after an early resumed panic");
}

struct CleanExitHandler {
    exiting_calls: usize,
}

impl ApplicationHandler for CleanExitHandler {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        event_loop.exit();
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}

    fn exiting(&mut self, _: &ActiveEventLoop) {
        self.exiting_calls += 1;
    }
}

fn run_app_returns_ok_on_clean_exit_after_exiting_runs_on_main(_mtm: MainThreadMarker) {
    let event_loop = build_accessory_event_loop();
    let mut handler = CleanExitHandler { exiting_calls: 0 };
    let res = event_loop.run_app(&mut handler);
    assert!(res.is_ok(), "clean exit must return Ok(()), got {res:?}");
    assert_eq!(handler.exiting_calls, 1);
}

struct TerminateExitingPanicHandler {
    mtm: MainThreadMarker,
}

impl ApplicationHandler for TerminateExitingPanicHandler {
    fn resumed(&mut self, _: &ActiveEventLoop) {
        // Defer `terminate:` onto the main run loop so `applicationWillTerminate:` fires outside
        // the active `event_handler` borrow.
        RunLoop::main(self.mtm).queue_closure(|| {
            // SAFETY: `RunLoop::main` executes on the AppKit main thread.
            let app = unsafe { NSApplication::shared_application() };
            app.terminate(None);
        });
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}

    fn exiting(&mut self, _: &ActiveEventLoop) {
        panic_any(TypedPanic(11061));
    }
}

fn terminate_exits_101_when_exiting_panics_on_main(mtm: MainThreadMarker) {
    let event_loop = build_accessory_event_loop();
    let mut handler = TerminateExitingPanicHandler { mtm };
    let res = event_loop.run_app(&mut handler);
    panic!("terminate: should have exited with status 101, got {res:?}");
}

fn internal_exit_is_idempotent_and_suppresses_post_exit_events_on_main(mtm: MainThreadMarker) {
    let panic_info = Rc::new(PanicInfo::default());
    let delegate =
        RuneApplicationDelegate::new(mtm, None, false, false, false, Rc::clone(&panic_info));
    delegate.set_is_running(true);

    let exit_calls = Rc::new(Cell::new(0usize));
    let user_calls = Rc::new(Cell::new(0usize));
    let exit_c = Rc::clone(&exit_calls);
    let user_c = Rc::clone(&user_calls);
    let delegate_for_handler = delegate.retain();
    delegate.set_event_handler(
        move |event, _| match event {
            Event::LoopExiting => {
                exit_c.set(exit_c.get() + 1);
                // Re-entrant queueing during `LoopExiting` must be dropped once `loop_exited` is set.
                delegate_for_handler.maybe_queue_event(Event::UserEvent(()));
            }
            Event::UserEvent(()) => user_c.set(user_c.get() + 1),
            _ => {}
        },
        || {
            delegate.maybe_queue_event(Event::UserEvent(()));
            assert_eq!(user_calls.get(), 1);
            delegate.internal_exit();
            assert!(!delegate.exiting(), "internal_exit must not set the exit flag");
            assert!(!delegate.is_running());
            assert_eq!(exit_calls.get(), 1);
            delegate.internal_exit();
            assert_eq!(exit_calls.get(), 1, "internal_exit must dispatch LoopExiting once");
            delegate.maybe_queue_event(Event::UserEvent(()));
            assert_eq!(user_calls.get(), 1, "events queued after loop_exited must be dropped");
        },
    );

    let panicked = Rc::new(PanicInfo::default());
    panicked.set_panic(Box::new(TypedPanic(9)));
    let delegate2 =
        RuneApplicationDelegate::new(mtm, None, false, false, false, Rc::clone(&panicked));
    delegate2.set_is_running(true);
    let exit_calls2 = Rc::new(Cell::new(0usize));
    let exit_c2 = Rc::clone(&exit_calls2);
    delegate2.set_event_handler(
        move |event, _| {
            if matches!(event, Event::LoopExiting) {
                exit_c2.set(exit_c2.get() + 1);
            }
        },
        || {
            delegate2.internal_exit();
            assert_eq!(exit_calls2.get(), 0, "LoopExiting must be skipped when panicking");
            assert!(!delegate2.is_running());
        },
    );
}

#[cfg(not(feature = "apple-private-apis"))]
mod ctrl_tab {
    use std::cell::{Cell, RefCell};
    use std::ptr::{self, NonNull};
    use std::rc::Rc;
    use std::sync::OnceLock;

    use rune_objc::app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSEvent, NSEventMask,
        NSEventModifierFlags, NSEventType, NSMenu, NSMenuDidBeginTrackingNotification,
        NSMenuDidEndTrackingNotification, NSMenuItem, NSPanel, NSResponder, NSView, NSWindow,
        NSWindowStyleMask,
    };
    use rune_objc::foundation::NSNotificationCenter;
    use rune_objc::{
        AnyObject, BOOL, Class, NO, NSInteger, NSPoint, NSRect, NSSize, NSString, RcBlock,
        Retained, Sel, YES, class, msg_send, msg_send_super, objc_bool, register_once, sel,
    };

    use super::super::MainThreadMarker;
    use super::super::app::RuneApplicationDelegate;
    use super::super::event_loop::PanicInfo;
    use super::super::objc::{ENC_BOOL_0, ENC_VOID_1, add_m, impl_objc_subclass};
    use super::super::quit_key;
    use super::super::send_event::{
        dispatch_ctrl_key_to_target, handle_window_ctrl_key_down, match_window_ctrl_key_target,
        override_send_event,
    };
    use super::super::window_delegate::RuneWindowDelegate;
    use crate::event::{ElementState, Event, WindowEvent};
    use crate::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
    use crate::platform::macos::handle_macos_ctrl_key_down;
    use crate::window::WindowAttributes;

    const VK_TAB: u16 = 0x30;
    const VK_ESCAPE: u16 = 0x35;

    static MENU_TARGET_CLASS: OnceLock<&'static Class> = OnceLock::new();
    static CHILD_VIEW_CLASS: OnceLock<&'static Class> = OnceLock::new();
    static KEY_PANEL_CLASS: OnceLock<&'static Class> = OnceLock::new();

    thread_local! {
        static MENU_HITS: Cell<usize> = const { Cell::new(0) };
        static MONITOR_HITS: Cell<usize> = const { Cell::new(0) };
    }

    impl_objc_subclass!(FocusableChildView => NSView);
    impl_objc_subclass!(TestKeyPanel => NSPanel);

    unsafe extern "C-unwind" fn imp_menu_hit(_: *mut AnyObject, _: Sel, _: *mut AnyObject) {
        MENU_HITS.set(MENU_HITS.get() + 1);
    }

    unsafe extern "C-unwind" fn imp_yes(_: *mut AnyObject, _: Sel) -> BOOL { YES }

    unsafe extern "C-unwind" fn imp_panel_send_event(this: *mut AnyObject, _: Sel, ev: *mut NSEvent) {
        if this.is_null() { return; }
        // SAFETY: `this` is a live `TestKeyPanel` (`NSWindow`); `ev` is checked non-null before deref.
        if unsafe { !ev.is_null() && handle_macos_ctrl_key_down(&*this.cast(), &*ev) } { return; }
        // SAFETY: `TestKeyPanel` subclasses `NSPanel`; `ev` is forwarded from AppKit.
        unsafe { let (): () = msg_send_super![this, class!(NSPanel), sendEvent: ev]; }
    }

    fn new_menu_target() -> Retained<AnyObject> {
        let cls = register_once(&MENU_TARGET_CLASS, class!(NSObject), c"RuneWindowCtrlTabMenuTarget", |b| {
            // SAFETY: `imp_menu_hit` matches `void (*)(id, SEL, id)` (`v@:@`).
            unsafe {
                add_m!(b, sel!(runeCtrlTabHit:), imp_menu_hit, unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject), ENC_VOID_1);
            }
        });
        // SAFETY: `cls` is an `NSObject` subclass; `alloc` + `init` returns a `+1` instance.
        let raw: *mut AnyObject = unsafe { let a: *mut AnyObject = msg_send![cls, alloc]; msg_send![a, init] };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }.expect("menu target alloc/init failed")
    }

    impl FocusableChildView {
        fn class() -> &'static Class {
            register_once(&CHILD_VIEW_CLASS, class!(NSView), c"RuneWindowCtrlTabChildView", |b| {
                // SAFETY: `imp_yes` matches `-[NSResponder acceptsFirstResponder]` and `-[NSView canBecomeKeyView]`.
                unsafe {
                    add_m!(b, sel!(acceptsFirstResponder), imp_yes, unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL, ENC_BOOL_0);
                    add_m!(b, sel!(canBecomeKeyView), imp_yes, unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL, ENC_BOOL_0);
                }
            })
        }

        fn new(_mtm: MainThreadMarker) -> Retained<Self> {
            let cls = Self::class();
            let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(80.0, 40.0));
            // SAFETY: `alloc` + `initWithFrame:` on the AppKit main thread returns a `+1` view.
            let raw: *mut Self = unsafe {
                let alloc: *mut AnyObject = msg_send![cls, alloc];
                msg_send![alloc, initWithFrame: frame]
            };
            // SAFETY: `raw` is `+1` retained per the `init` method family.
            unsafe { Retained::from_retained(raw) }.expect("child view initWithFrame: failed")
        }
    }

    impl TestKeyPanel {
        fn class() -> &'static Class {
            register_once(&KEY_PANEL_CLASS, class!(NSPanel), c"RuneWindowCtrlTabKeyPanel", |b| {
                // SAFETY: IMP signatures match `NSPanel::canBecomeKeyWindow` and `NSPanel::sendEvent:`.
                unsafe {
                    add_m!(b, sel!(canBecomeKeyWindow), imp_yes, unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL, ENC_BOOL_0);
                    add_m!(b, sel!(sendEvent:), imp_panel_send_event, unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSEvent), ENC_VOID_1);
                }
            })
        }

        /// Non-activating offscreen panel that acquires `isKeyWindow == true` without stealing
        /// frontmost-application focus from other apps on the test runner.
        fn new(_mtm: MainThreadMarker) -> Retained<Self> {
            let cls = Self::class();
            let rect = NSRect::new(NSPoint::new(-10_000.0, -10_000.0), NSSize::new(160.0, 120.0));
            let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
            // SAFETY: Designated `NSWindow` initializer on `NSPanel` subclass on the main thread.
            let raw: *mut Self = unsafe {
                let alloc: *mut AnyObject = msg_send![cls, alloc];
                let obj: *mut AnyObject = msg_send![
                    alloc,
                    initWithContentRect: rect,
                    styleMask: style,
                    backing: NSBackingStoreType::Buffered,
                    defer: objc_bool(false),
                ];
                obj.cast()
            };
            // SAFETY: `raw` is `+1` retained per the `init` method family.
            let panel = unsafe { Retained::from_retained(raw) }.expect("TestKeyPanel init failed");
            // SAFETY: Freshly initialized panel owned by `Retained`.
            unsafe { panel.set_released_when_closed(false) };
            panel.set_floating_panel(true);
            panel.set_hides_on_deactivate(false);
            panel.set_becomes_key_only_if_needed(false);
            // SAFETY: `panel` is a live `NSWindow`; `-setAlphaValue:` takes `CGFloat`.
            unsafe { let (): () = msg_send![panel.as_objc_ptr(), setAlphaValue: 0.0_f64]; }
            panel
        }
    }

    struct TestHost {
        app: Retained<NSApplication>,
        app_delegate: Retained<RuneApplicationDelegate>,
        window_delegate: Retained<RuneWindowDelegate>,
        panel: Option<Retained<TestKeyPanel>>,
        _peer: Retained<FocusableChildView>,
    }

    impl TestHost {
        fn new(mtm: MainThreadMarker, use_key_panel: bool) -> Self {
            // SAFETY: `mtm` proves main-thread execution.
            let app = unsafe { NSApplication::shared_application() };
            let _ = app.set_activation_policy(NSApplicationActivationPolicy::Accessory);
            app.set_main_menu(None);
            override_send_event(&app);

            let app_delegate = RuneApplicationDelegate::new(mtm, None, false, false, false, Rc::new(PanicInfo::default()));
            app_delegate.set_is_running(true);
            // SAFETY: `app_delegate` conforms to `NSApplicationDelegate` and is cleared in `Drop`.
            unsafe { app.set_delegate(Some(app_delegate.as_any_object())) };

            let mut attrs = WindowAttributes::default();
            attrs.visible = false;
            let window_delegate = RuneWindowDelegate::new(&app_delegate, attrs, mtm).expect("create RuneWindowDelegate");
            let window = window_delegate.window();
            let view = window_delegate.view();
            // Wire a 2-view key-view loop so AppKit's default `NSWindow::sendEvent:` genuinely
            // swallows `Ctrl+Tab` and `Ctrl+Escape` unless our bypass forwards them to `RuneView`.
            let peer = FocusableChildView::new(mtm);
            view.add_subview(&*peer);
            // SAFETY: Both `view` and `peer` are live `NSView`s on the main thread.
            unsafe {
                let (): () = msg_send![view.as_objc_ptr(), setNextKeyView: peer.as_objc_ptr()];
                let (): () = msg_send![peer.as_objc_ptr(), setNextKeyView: view.as_objc_ptr()];
            }
            let view_resp: &NSResponder = &*view;
            let panel = if use_key_panel {
                let panel = TestKeyPanel::new(mtm);
                window.set_content_view(None);
                panel.set_content_view(Some(&*view));
                panel.order_front_regardless();
                panel.make_key_window();
                assert!(panel.make_first_responder(Some(view_resp)), "RuneView must accept first responder");
                assert!(panel.is_visible() && panel.is_key_window(), "panel must be visible and key");
                Some(panel)
            } else {
                assert!(window.make_first_responder(Some(view_resp)), "RuneView must accept first responder");
                None
            };
            Self { app, app_delegate, window_delegate, panel, _peer: peer }
        }

        fn active_window(&self) -> &NSWindow {
            match &self.panel {
                Some(panel) => panel,
                None => self.window_delegate.window(),
            }
        }
    }

    impl Drop for TestHost {
        fn drop(&mut self) {
            self.app.set_main_menu(None);
            let view = self.window_delegate.view();
            if let Some(panel) = self.panel.take() {
                panel.resign_key_window();
                panel.set_content_view(None);
                panel.close();
                self.window_delegate.window().set_content_view(Some(&*view));
            }
            self.window_delegate.window().close();
            // SAFETY: Clearing the delegate before `app_delegate` drops.
            unsafe { self.app.set_delegate(None) };
        }
    }

    struct MonitorGuard(Retained<AnyObject>);
    impl Drop for MonitorGuard {
        fn drop(&mut self) {
            // SAFETY: Token was returned by `NSEvent::add_local_monitor` in this test.
            unsafe { NSEvent::remove_monitor(&self.0); }
        }
    }

    struct MenuTrackingGuard(Retained<NSNotificationCenter>);
    impl MenuTrackingGuard {
        fn begin() -> Self {
            let center = NSNotificationCenter::default_center();
            // SAFETY: AppKit exports `NSMenuDidBeginTrackingNotification` for process lifetime.
            unsafe {
                let name = NSString::retain_ptr(NSMenuDidBeginTrackingNotification).expect("begin name");
                center.post_notification_name(&name, None, None);
            }
            Self(center)
        }
    }
    impl Drop for MenuTrackingGuard {
        fn drop(&mut self) {
            // SAFETY: AppKit exports `NSMenuDidEndTrackingNotification` for process lifetime.
            unsafe {
                let name = NSString::retain_ptr(NSMenuDidEndTrackingNotification).expect("end name");
                self.0.post_notification_name(&name, None, None);
            }
        }
    }

    fn key_event(window_number: NSInteger, flags: NSEventModifierFlags, chars: &str, key_code: u16) -> Retained<NSEvent> {
        let s = NSString::from_str(chars);
        // SAFETY: All 10 arguments match `+[NSEvent keyEventWithType:...]` ABI on the main thread.
        let raw: *mut NSEvent = unsafe {
            msg_send![
                class!(NSEvent),
                keyEventWithType: NSEventType::KeyDown,
                location: NSPoint::new(0.0, 0.0),
                modifierFlags: flags,
                timestamp: 0.0_f64,
                windowNumber: window_number,
                context: ptr::null::<AnyObject>(),
                characters: s.as_objc_ptr(),
                charactersIgnoringModifiers: s.as_objc_ptr(),
                isARepeat: NO,
                keyCode: key_code,
            ]
        };
        // SAFETY: Retains the `+0` `NSEvent *` if non-null.
        unsafe { Retained::retain_raw(raw) }.expect("synthetic key NSEvent")
    }

    fn with_key_counter(host: &TestHost, body: impl FnOnce(&Cell<usize>)) {
        let count = Rc::new(Cell::new(0usize));
        let count_c = Rc::clone(&count);
        host.app_delegate.set_event_handler(
            move |event, _| {
                if matches!(event, Event::WindowEvent { event: WindowEvent::KeyboardInput { .. }, .. }) {
                    count_c.set(count_c.get() + 1);
                }
            },
            || body(&count),
        );
    }

    pub(super) fn deliver_to_rune_view(mtm: MainThreadMarker) {
        let host = TestHost::new(mtm, true);
        let win_num = host.active_window().window_number();
        let keys = Rc::new(RefCell::new(Vec::new()));
        let mods = Rc::new(Cell::new(ModifiersState::empty()));
        let (keys_c, mods_c) = (Rc::clone(&keys), Rc::clone(&mods));

        host.app_delegate.set_event_handler(
            move |event, _| match event {
                Event::WindowEvent { event: WindowEvent::ModifiersChanged(m), .. } => mods_c.set(m.state()),
                Event::WindowEvent { event: WindowEvent::KeyboardInput { event, .. }, .. } => {
                    keys_c.borrow_mut().push((event.state, event.physical_key, event.logical_key));
                }
                _ => {}
            },
            || {
                host.app.send_event(&key_event(win_num, NSEventModifierFlags::Control, "\t", VK_TAB));
                assert_eq!(
                    keys.borrow().as_slice(),
                    &[(ElementState::Pressed, PhysicalKey::Code(KeyCode::Tab), Key::Named(NamedKey::Tab))],
                    "Ctrl+Tab must reach RuneView via NSApplication::sendEvent:",
                );
                assert!(mods.get().control_key() && !mods.get().shift_key());

                host.app.send_event(&key_event(
                    win_num,
                    NSEventModifierFlags::Control | NSEventModifierFlags::Shift,
                    "\u{19}",
                    VK_TAB,
                ));
                assert_eq!(keys.borrow().len(), 2, "Ctrl+Shift+Tab must reach RuneView");
                assert_eq!(keys.borrow()[1], (ElementState::Pressed, PhysicalKey::Code(KeyCode::Tab), Key::Named(NamedKey::Tab)));
                assert!(mods.get().control_key() && mods.get().shift_key());

                host.app.send_event(&key_event(win_num, NSEventModifierFlags::Control, "\u{1b}", VK_ESCAPE));
                assert_eq!(keys.borrow().len(), 3, "Ctrl+Escape must reach RuneView");
                assert_eq!(keys.borrow()[2], (ElementState::Pressed, PhysicalKey::Code(KeyCode::Escape), Key::Named(NamedKey::Escape)));
            },
        );
    }

    pub(super) fn preserves_local_event_monitors(mtm: MainThreadMarker) {
        let host = TestHost::new(mtm, true);
        let win_num = host.active_window().window_number();
        MONITOR_HITS.set(0);

        let block = RcBlock::new(|ev: NonNull<NSEvent>| -> *mut NSEvent {
            // SAFETY: AppKit passes a live `NSEvent` pointer to the local monitor block.
            let code = unsafe { ev.as_ref() }.key_code();
            if matches!(code, Some(VK_TAB | VK_ESCAPE)) {
                MONITOR_HITS.set(MONITOR_HITS.get() + 1);
                ptr::null_mut()
            } else {
                ev.as_ptr()
            }
        });
        // SAFETY: Main thread; `MonitorGuard` removes the token before returning.
        let _guard = MonitorGuard(unsafe { NSEvent::add_local_monitor(NSEventMask::KeyDown, &block) }.expect("install local monitor"));

        with_key_counter(&host, |count| {
            host.app.send_event(&key_event(win_num, NSEventModifierFlags::Control, "\t", VK_TAB));
            host.app.send_event(&key_event(win_num, NSEventModifierFlags::Control, "\u{1b}", VK_ESCAPE));
            assert_eq!(MONITOR_HITS.get(), 2, "local monitor must run for Ctrl+Tab and Ctrl+Escape");
            assert_eq!(count.get(), 0, "swallowed events must not reach RuneView");
        });
    }

    pub(super) fn blocked_during_menu_tracking(mtm: MainThreadMarker) {
        let host = TestHost::new(mtm, true);
        let window = host.active_window();
        let ev = key_event(window.window_number(), NSEventModifierFlags::Control, "\t", VK_TAB);

        quit_key::set_armed(false);
        assert!(!quit_key::is_blocked(&host.app));
        with_key_counter(&host, |count| {
            let guard = MenuTrackingGuard::begin();
            assert!(quit_key::is_blocked(&host.app), "menu tracking must block while quit_key is unarmed");
            assert!(!handle_window_ctrl_key_down(window, &ev), "bypass must yield during menu tracking");
            host.app.send_event(&ev);
            assert_eq!(count.get(), 0, "Ctrl+Tab must not reach RuneView during menu tracking");
            drop(guard);
            assert!(!quit_key::is_blocked(&host.app));
        });

        quit_key::set_armed(true);
        quit_key::set_armed(false);
        let guard = MenuTrackingGuard::begin();
        assert!(quit_key::is_blocked(&host.app), "disarming quit_key must keep menu-tracking observers");
        drop(guard);
        assert!(!quit_key::is_blocked(&host.app));
    }

    pub(super) fn rejects_hidden_and_non_key_windows(mtm: MainThreadMarker) {
        let host = TestHost::new(mtm, false);
        let window = host.window_delegate.window();
        // SAFETY: `window` is a live `RuneWindow`; keep it transparent offscreen when ordered.
        unsafe { let (): () = msg_send![window.as_objc_ptr(), setAlphaValue: 0.0_f64]; }
        assert!(!window.is_visible());
        with_key_counter(&host, |count| {
            let ev = key_event(window.window_number(), NSEventModifierFlags::Control, "\t", VK_TAB);
            assert!(!handle_window_ctrl_key_down(window, &ev), "hidden RuneWindow must be rejected");
            window.order_front(None);
            window.resign_key_window();
            assert!(window.is_visible() && !window.is_key_window());
            let ev_vis = key_event(window.window_number(), NSEventModifierFlags::Control, "\t", VK_TAB);
            assert!(!handle_window_ctrl_key_down(window, &ev_vis), "visible non-key RuneWindow must be rejected");
            assert_eq!(count.get(), 0);
        });
    }

    pub(super) fn yields_to_enabled_menu_key_equivalent(mtm: MainThreadMarker) {
        let host = TestHost::new(mtm, true);
        let window = host.active_window();
        let win_num = window.window_number();
        let target = new_menu_target();
        MENU_HITS.set(0);

        // SAFETY: Main-thread AppKit menu construction; `target` stays alive until `set_main_menu(None)`.
        let (_menubar, item) = unsafe {
            let menubar = NSMenu::new();
            let top = NSMenuItem::new();
            let submenu = NSMenu::with_title(&NSString::from_str("Window"));
            submenu.set_autoenables_items(false);
            let item = NSMenuItem::with_title_action_key_equivalent(
                &NSString::from_str("Next Tab"),
                Some(sel!(runeCtrlTabHit:)),
                &NSString::from_str("\t"),
            );
            item.set_key_equivalent_modifier_mask(NSEventModifierFlags::Control);
            item.set_target(Some(&target));
            item.set_enabled(true);
            submenu.add_item(&item);
            top.set_submenu(Some(&submenu));
            menubar.add_item(&top);
            host.app.set_main_menu(Some(&menubar));
            (menubar, item)
        };

        with_key_counter(&host, |count| {
            let ev = key_event(win_num, NSEventModifierFlags::Control, "\t", VK_TAB);

            // End-to-end `NSApplication::sendEvent:` with enabled `NSMenuItem`: menu fires once, no keyDown:.
            host.app.send_event(&ev);
            assert_eq!((MENU_HITS.get(), count.get()), (1, 0), "sendEvent: must fire menu once without keyDown:");

            // Direct production window bypass with enabled `NSMenuItem` while active: menu fires once, no keyDown:.
            assert!(host.app.is_active());
            assert!(handle_window_ctrl_key_down(window, &ev));
            assert_eq!((MENU_HITS.get(), count.get()), (2, 0), "direct window bypass must yield to mainMenu");

            // Disabled matching `NSMenuItem`: AppKit's `NSMenu::performKeyEquivalent:` returns YES
            // without firing the action, suppressing the shortcut rather than falling through.
            item.set_enabled(false);
            assert!(handle_window_ctrl_key_down(window, &ev));
            assert_eq!((MENU_HITS.get(), count.get()), (2, 0), "disabled matching item must neither fire nor leak to keyDown:");

            // Inactive dispatch must not fire `mainMenu`.
            item.set_enabled(true);
            let (app, view, _) = match_window_ctrl_key_target(window, &ev).expect("must target focused RuneView");
            dispatch_ctrl_key_to_target(&app, window, &view, &ev, false);
            assert_eq!((MENU_HITS.get(), count.get()), (2, 1), "inactive app must not fire mainMenu");
        });

        host.app.set_main_menu(None);
        drop(target);
    }

    pub(super) fn ignores_plain_child_nsview(mtm: MainThreadMarker) {
        let host = TestHost::new(mtm, true);
        let window = host.active_window();
        let child_resp: &NSResponder = &*host._peer;
        assert!(window.make_first_responder(Some(child_resp)), "child NSView must become first responder");

        with_key_counter(&host, |count| {
            let ev = key_event(window.window_number(), NSEventModifierFlags::Control, "\t", VK_TAB);
            assert!(!handle_window_ctrl_key_down(window, &ev), "must not intercept for plain child NSView");
            host.app.send_event(&ev);
            assert_eq!(count.get(), 0, "AppKit must handle Ctrl+Tab without forwarding to RuneView");
        });
    }
}

#[test]
fn run_app_propagates_typed_panic_from_exiting() {
    run_child_expect("run_app_propagates_typed_panic_from_exiting", 0, true);
}

#[test]
fn run_app_propagates_typed_panic_from_resumed_and_skips_exiting() {
    run_child_expect("run_app_propagates_typed_panic_from_resumed_and_skips_exiting", 0, true);
}

#[test]
fn run_app_propagates_typed_panic_from_early_resumed_and_skips_callbacks() {
    run_child_expect(
        "run_app_propagates_typed_panic_from_early_resumed_and_skips_callbacks",
        0,
        true,
    );
}

#[test]
fn run_app_returns_ok_on_clean_exit_after_exiting_runs() {
    run_child_expect("run_app_returns_ok_on_clean_exit_after_exiting_runs", 0, true);
}

#[test]
fn terminate_exits_101_when_exiting_panics() {
    run_child_expect("terminate_exits_101_when_exiting_panics", 101, true);
}

#[test]
fn internal_exit_is_idempotent_and_suppresses_post_exit_events() {
    run_child_expect("internal_exit_is_idempotent_and_suppresses_post_exit_events", 0, false);
}

#[cfg(not(feature = "apple-private-apis"))]
#[test]
fn ctrl_tab_and_ctrl_shift_tab_deliver_to_rune_view() {
    run_child_expect("ctrl_tab_and_ctrl_shift_tab_deliver_to_rune_view", 0, true);
}

#[cfg(not(feature = "apple-private-apis"))]
#[test]
fn ctrl_tab_preserves_local_event_monitors() {
    run_child_expect("ctrl_tab_preserves_local_event_monitors", 0, true);
}

#[cfg(not(feature = "apple-private-apis"))]
#[test]
fn ctrl_tab_blocked_during_menu_tracking_when_unarmed() {
    run_child_expect("ctrl_tab_blocked_during_menu_tracking_when_unarmed", 0, true);
}

#[cfg(not(feature = "apple-private-apis"))]
#[test]
fn ctrl_tab_rejects_hidden_and_non_key_windows() {
    run_child_expect("ctrl_tab_rejects_hidden_and_non_key_windows", 0, true);
}

#[cfg(not(feature = "apple-private-apis"))]
#[test]
fn ctrl_tab_yields_to_enabled_menu_key_equivalent() {
    run_child_expect("ctrl_tab_yields_to_enabled_menu_key_equivalent", 0, true);
}

#[cfg(not(feature = "apple-private-apis"))]
#[test]
fn ctrl_tab_ignores_plain_child_nsview_first_responder() {
    run_child_expect("ctrl_tab_ignores_plain_child_nsview_first_responder", 0, true);
}
