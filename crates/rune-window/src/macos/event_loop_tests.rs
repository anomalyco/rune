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
    #[cfg(not(feature = "apple-private-apis"))]
    (
        "ctrl_tab_and_ctrl_shift_tab_deliver_to_rune_view",
        ctrl_tab::deliver_to_rune_view,
    ),
    #[cfg(not(feature = "apple-private-apis"))]
    (
        "ctrl_tab_yields_to_enabled_menu_key_equivalent",
        ctrl_tab::yields_to_enabled_menu_key_equivalent,
    ),
    #[cfg(not(feature = "apple-private-apis"))]
    (
        "ctrl_tab_ignores_plain_child_nsview_first_responder",
        ctrl_tab::ignores_plain_child_nsview_first_responder,
    ),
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

fn run_child_expect(case: &str, expected_code: i32, requires_window_server: bool) {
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
    use std::ptr;
    use std::rc::Rc;
    use std::sync::OnceLock;

    use rune_objc::app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSEvent, NSEventModifierFlags, NSEventType,
        NSMenu, NSMenuItem, NSResponder, NSView,
    };
    use rune_objc::{
        AnyObject, BOOL, Class, NO, NSInteger, NSPoint, NSRect, NSSize, NSString, Retained, Sel,
        YES, class, msg_send, register_once, sel,
    };

    use super::super::MainThreadMarker;
    use super::super::app::RuneApplicationDelegate;
    use super::super::event_loop::PanicInfo;
    use super::super::objc::{ENC_BOOL_0, ENC_VOID_1, add_m, impl_objc_subclass};
    use super::super::send_event::{
        dispatch_ctrl_key_to_target, match_ctrl_key_target, override_send_event,
    };
    use super::super::window_delegate::RuneWindowDelegate;
    use crate::event::{ElementState, Event, WindowEvent};
    use crate::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
    use crate::window::WindowAttributes;

    const VK_TAB: u16 = 0x30;

    static MENU_TARGET_CLASS: OnceLock<&'static Class> = OnceLock::new();
    static CHILD_VIEW_CLASS: OnceLock<&'static Class> = OnceLock::new();

    thread_local! {
        static MENU_HITS: Cell<usize> = const { Cell::new(0) };
    }

    impl_objc_subclass!(FocusableChildView => NSView);

    unsafe extern "C-unwind" fn imp_menu_hit(
        _this: *mut AnyObject,
        _cmd: Sel,
        _sender: *mut AnyObject,
    ) {
        MENU_HITS.set(MENU_HITS.get() + 1);
    }

    unsafe extern "C-unwind" fn imp_accepts_first_responder(
        _this: *mut AnyObject,
        _cmd: Sel,
    ) -> BOOL {
        YES
    }

    fn new_menu_target() -> Retained<AnyObject> {
        let cls = register_once(
            &MENU_TARGET_CLASS,
            class!(NSObject),
            c"RuneWindowCtrlTabMenuTarget",
            |b| {
                // SAFETY: `imp_menu_hit` matches `void (*)(id, SEL, id)` (`v@:@`).
                unsafe {
                    add_m!(
                        b,
                        sel!(runeCtrlTabHit:),
                        imp_menu_hit,
                        unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject),
                        ENC_VOID_1
                    );
                }
            },
        );
        // SAFETY: `cls` is an `NSObject` subclass; `alloc` + `init` returns a `+1` instance.
        let raw: *mut AnyObject = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, init]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }.expect("menu target alloc/init failed")
    }

    impl FocusableChildView {
        fn class() -> &'static Class {
            register_once(
                &CHILD_VIEW_CLASS,
                class!(NSView),
                c"RuneWindowCtrlTabChildView",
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

        fn new(_mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
            let cls = Self::class();
            // SAFETY: `alloc` + `initWithFrame:` on the AppKit main thread returns a `+1` view.
            let raw: *mut Self = unsafe {
                let alloc: *mut AnyObject = msg_send![cls, alloc];
                msg_send![alloc, initWithFrame: frame]
            };
            // SAFETY: `raw` is `+1` retained per the `init` method family.
            unsafe { Retained::from_retained(raw) }.expect("child view initWithFrame: failed")
        }
    }

    struct TestHost {
        app: Retained<NSApplication>,
        app_delegate: Retained<RuneApplicationDelegate>,
        window_delegate: Retained<RuneWindowDelegate>,
    }

    impl TestHost {
        fn new(mtm: MainThreadMarker) -> Self {
            // SAFETY: `mtm` proves main-thread execution.
            let app = unsafe { NSApplication::shared_application() };
            let _ = app.set_activation_policy(NSApplicationActivationPolicy::Accessory);
            app.set_main_menu(None);
            override_send_event(&app);

            let app_delegate = RuneApplicationDelegate::new(
                mtm,
                None,
                false,
                false,
                false,
                Rc::new(PanicInfo::default()),
            );
            app_delegate.set_is_running(true);
            // SAFETY: `app_delegate` conforms to `NSApplicationDelegate` and is cleared in `Drop`.
            unsafe { app.set_delegate(Some(app_delegate.as_any_object())) };

            let mut attrs = WindowAttributes::default();
            attrs.visible = false;
            let window_delegate = RuneWindowDelegate::new(&app_delegate, attrs, mtm)
                .expect("create RuneWindowDelegate for ctrl-tab test");
            let window = window_delegate.window();
            let view = window_delegate.view();
            let view_resp: &NSResponder = &*view;
            assert!(
                window.make_first_responder(Some(view_resp)),
                "RuneView must accept first responder",
            );
            window.make_key_window();
            if app.key_window().is_none() && window.window_number() <= 0 {
                // SAFETY: `window` is a live `RuneWindow` on the main thread; `-setAlphaValue:`
                // accepts `CGFloat` (`f64`).
                unsafe {
                    let (): () = msg_send![window.as_objc_ptr(), setAlphaValue: 0.0_f64];
                }
                window.order_front(None);
            }
            Self { app, app_delegate, window_delegate }
        }
    }

    impl Drop for TestHost {
        fn drop(&mut self) {
            self.app.set_main_menu(None);
            self.window_delegate.window().close();
            // SAFETY: Clearing the delegate before `app_delegate` drops.
            unsafe { self.app.set_delegate(None) };
        }
    }

    fn make_key_event(
        window_number: NSInteger,
        flags: NSEventModifierFlags,
        chars: &str,
        chars_ignoring_mods: &str,
        key_code: u16,
    ) -> Retained<NSEvent> {
        let chars_ns = NSString::from_str(chars);
        let chars_ign_ns = NSString::from_str(chars_ignoring_mods);
        // SAFETY: All 10 arguments match `+[NSEvent keyEventWithType:...]` ABI on the main thread;
        // returns a `+0` autoreleased `NSEvent *` or null.
        let raw: *mut NSEvent = unsafe {
            msg_send![
                class!(NSEvent),
                keyEventWithType: NSEventType::KeyDown,
                location: NSPoint::new(0.0, 0.0),
                modifierFlags: flags,
                timestamp: 0.0_f64,
                windowNumber: window_number,
                context: ptr::null::<AnyObject>(),
                characters: chars_ns.as_objc_ptr(),
                charactersIgnoringModifiers: chars_ign_ns.as_objc_ptr(),
                isARepeat: NO,
                keyCode: key_code,
            ]
        };
        // SAFETY: Retains the `+0` `NSEvent *` if non-null.
        unsafe { Retained::retain_raw(raw) }.expect("synthetic key NSEvent")
    }

    pub(super) fn deliver_to_rune_view(mtm: MainThreadMarker) {
        let host = TestHost::new(mtm);
        let win_num = host.window_delegate.window().window_number();
        let keys = Rc::new(RefCell::new(Vec::new()));
        let mods = Rc::new(Cell::new(ModifiersState::empty()));
        let keys_c = Rc::clone(&keys);
        let mods_c = Rc::clone(&mods);

        host.app_delegate.set_event_handler(
            move |event, _| match event {
                Event::WindowEvent { event: WindowEvent::ModifiersChanged(m), .. } => {
                    mods_c.set(m.state());
                }
                Event::WindowEvent { event: WindowEvent::KeyboardInput { event, .. }, .. } => {
                    keys_c.borrow_mut().push((event.state, event.physical_key, event.logical_key));
                }
                _ => {}
            },
            || {
                let ctrl_tab =
                    make_key_event(win_num, NSEventModifierFlags::Control, "\t", "\t", VK_TAB);
                host.app.send_event(&ctrl_tab);
                assert_eq!(
                    keys.borrow().as_slice(),
                    &[(ElementState::Pressed, PhysicalKey::Code(KeyCode::Tab), Key::Named(NamedKey::Tab))],
                    "Ctrl+Tab must reach RuneView via NSApplication::sendEvent:",
                );
                assert!(mods.get().control_key() && !mods.get().shift_key());

                let ctrl_shift_tab = make_key_event(
                    win_num,
                    NSEventModifierFlags::Control | NSEventModifierFlags::Shift,
                    "\u{19}",
                    "\u{19}",
                    VK_TAB,
                );
                host.app.send_event(&ctrl_shift_tab);
                assert_eq!(keys.borrow().len(), 2, "Ctrl+Shift+Tab must reach RuneView");
                assert_eq!(
                    keys.borrow()[1],
                    (ElementState::Pressed, PhysicalKey::Code(KeyCode::Tab), Key::Named(NamedKey::Tab)),
                );
                assert!(mods.get().control_key() && mods.get().shift_key());
            },
        );
    }

    pub(super) fn yields_to_enabled_menu_key_equivalent(mtm: MainThreadMarker) {
        let host = TestHost::new(mtm);
        let win_num = host.window_delegate.window().window_number();
        let target = new_menu_target();
        MENU_HITS.set(0);

        // SAFETY: Main-thread AppKit menu construction (`mtm` witness); `target` responds to
        // `runeCtrlTabHit:` and stays alive until `set_main_menu(None)` below.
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

        let key_count = Rc::new(Cell::new(0usize));
        let key_count_c = Rc::clone(&key_count);
        host.app_delegate.set_event_handler(
            move |event, _| {
                if matches!(event, Event::WindowEvent { event: WindowEvent::KeyboardInput { .. }, .. })
                {
                    key_count_c.set(key_count_c.get() + 1);
                }
            },
            || {
                let ev =
                    make_key_event(win_num, NSEventModifierFlags::Control, "\t", "\t", VK_TAB);
                let (win, view, _) = match_ctrl_key_target(&host.app, &ev)
                    .expect("Ctrl+Tab must target the focused RuneView");

                // Active app: enabled menu item consumes Ctrl+Tab with no keyDown: dispatch.
                dispatch_ctrl_key_to_target(&host.app, &win, &view, ev.as_ptr(), true);
                assert_eq!(MENU_HITS.get(), 1);
                assert_eq!(key_count.get(), 0);

                // Disabled menu item: falls through to RuneView keyDown:.
                item.set_enabled(false);
                dispatch_ctrl_key_to_target(&host.app, &win, &view, ev.as_ptr(), true);
                assert_eq!(MENU_HITS.get(), 1);
                assert_eq!(key_count.get(), 1);

                // Inactive app (e.g. non-activating panel): main menu does not fire.
                item.set_enabled(true);
                dispatch_ctrl_key_to_target(&host.app, &win, &view, ev.as_ptr(), false);
                assert_eq!(MENU_HITS.get(), 1);
                assert_eq!(key_count.get(), 2);
            },
        );

        host.app.set_main_menu(None);
        drop(target);
    }

    pub(super) fn ignores_plain_child_nsview_first_responder(mtm: MainThreadMarker) {
        let host = TestHost::new(mtm);
        let window = host.window_delegate.window();
        let child = FocusableChildView::new(mtm, NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(80.0, 40.0)));
        host.window_delegate.view().add_subview(&child);
        let child_resp: &NSResponder = &*child;
        assert!(
            window.make_first_responder(Some(child_resp)),
            "child NSView must become first responder",
        );

        let key_count = Rc::new(Cell::new(0usize));
        let key_count_c = Rc::clone(&key_count);
        host.app_delegate.set_event_handler(
            move |event, _| {
                if matches!(event, Event::WindowEvent { event: WindowEvent::KeyboardInput { .. }, .. })
                {
                    key_count_c.set(key_count_c.get() + 1);
                }
            },
            || {
                let ev = make_key_event(
                    window.window_number(),
                    NSEventModifierFlags::Control,
                    "\t",
                    "\t",
                    VK_TAB,
                );
                assert!(
                    match_ctrl_key_target(&host.app, &ev).is_none(),
                    "bypass must not intercept Ctrl+Tab when a plain child NSView is first responder",
                );
                host.app.send_event(&ev);
                assert_eq!(key_count.get(), 0);
            },
        );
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
fn ctrl_tab_yields_to_enabled_menu_key_equivalent() {
    run_child_expect("ctrl_tab_yields_to_enabled_menu_key_equivalent", 0, true);
}

#[cfg(not(feature = "apple-private-apis"))]
#[test]
fn ctrl_tab_ignores_plain_child_nsview_first_responder() {
    run_child_expect("ctrl_tab_ignores_plain_child_nsview_first_responder", 0, true);
}
