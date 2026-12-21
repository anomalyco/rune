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
