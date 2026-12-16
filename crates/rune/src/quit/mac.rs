//! AppKit asks the app delegate `applicationShouldTerminate:` before every quit: ⌘Q, the Dock's
//! Quit, logout, restart and shutdown. winit's delegate doesn't implement it, so Rune adds the
//! method to the delegate's class once (as `platform::reopen` does for reopening).
//!
//! Inside `applicationShouldTerminate:`, Rune synchronously reads
//! `NSAppleEventManager.sharedAppleEventManager().currentAppleEvent`'s `kAEQuitReason` attribute
//! (or parameter) before returning `NSTerminateNow` or `NSTerminateLater`, because AppKit clears
//! `currentAppleEvent` once `NSTerminateLater` enters `NSModalPanelRunLoopMode`.
//!
//! When no live host registers `App::on_quit_request` / `App::on_quit_request_with_reason` (or a
//! quit is already under way), the delegate marks the app quitting with that captured
//! [`QuitReason`](super::QuitReason) and returns `NSTerminateNow` immediately — bit-identical to
//! an app without the hook. When at least one live host registers a quit-request hook, the
//! delegate steps `quit::request` to `Asking { reason, action: Exit, mac: MacReply::Open }`, wakes
//! the event loop with `WakeEvent::QuitRequest`, and returns `NSTerminateLater`. AppKit enters
//! `NSModalPanelRunLoopMode`, where winit's common-mode proxy and observers still deliver the
//! wake. Once hooks decide, Rune schedules one `CFRunLoopPerformBlock` in
//! `kCFRunLoopCommonModes` so `replyToApplicationShouldTerminate:` runs outside any winit
//! handler (`Loop::Idle`) and synchronous `applicationWillTerminate:` can never re-enter winit's
//! `EventHandler` borrow. App-initiated requests (`MacReply::None`) never call
//! `replyToApplicationShouldTerminate:`.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};

use rune_objc::app_kit::{NSApplication, NSWindow};
use rune_objc::foundation::NSThread;
use rune_objc::quartz_core::CATransaction;
use rune_objc::{AnyObject, Block, RcBlock, Retained, autoreleasepool, class, lookup_class, msg_send};

use super::request::{self, ConsentEffect, ConsentEvent, ReplyDecision};
use super::{QuitReason, mac_ae};

/// True when an existing non-Rune delegate already implements `applicationShouldTerminate:`.
static FOREIGN_DELEGATE: AtomicBool = AtomicBool::new(false);
/// Ensures the foreign-delegate warning logs at most once per process.
static WARNED_FOREIGN: AtomicBool = AtomicBool::new(false);

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFRunLoopCommonModes: *const c_void;
    fn CFRunLoopGetMain() -> *mut c_void;
    // TODO(rune-objc): drop `#[allow(clashing_extern_declarations)]` once `platform/macos.rs`
    // migrates `CFRunLoopPerformBlock` from `block2::Block` to `rune_objc::Block`. Both types are
    // `#[repr(C)]` thin single-word pointers to `Block_layout`; `platform` precedes `quit` in
    // `lib.rs`, so this allow suppresses the temporary cross-module declaration mismatch here
    // without re-introducing `block2`.
    #[allow(clashing_extern_declarations)]
    fn CFRunLoopPerformBlock(run_loop: *mut c_void, mode: *const c_void, block: &Block<dyn Fn()>);
    fn CFRunLoopWakeUp(run_loop: *mut c_void);
}

/// `NSTerminateNow`.
const TERMINATE_NOW: usize = 1;
/// `NSTerminateLater`.
const TERMINATE_LATER: usize = 2;

/// Classifies an `NSAppleEventDescriptor` representing the current Apple Event (or `None` when
/// there is no current Apple Event, as on ⌘Q / Quit menu item).
pub(super) fn classify_apple_event(event: Option<&AnyObject>) -> QuitReason {
    let Some(event) = event else {
        return QuitReason::User;
    };
    // SAFETY: `event` is an `NSAppleEventDescriptor`; every selector below is a standard
    // Foundation method returning an `OSType` (`u32`) or an autoreleased descriptor / nil.
    autoreleasepool(|| unsafe {
        let class_code: u32 = msg_send![event, eventClass];
        let id_code: u32 = msg_send![event, eventID];
        if class_code != mac_ae::CORE_EVENT_CLASS || id_code != mac_ae::QUIT_APPLICATION {
            return QuitReason::User;
        }
        let mut desc: *mut AnyObject =
            msg_send![event, attributeDescriptorForKeyword: mac_ae::QUIT_REASON_KEYWORD];
        if desc.is_null() {
            desc = msg_send![event, paramDescriptorForKeyword: mac_ae::QUIT_REASON_KEYWORD];
        }
        let Some(desc) = desc.as_ref() else {
            return mac_ae::classify_quit_reason(None);
        };
        let mut code: u32 = msg_send![desc, enumCodeValue];
        if code == 0 {
            code = msg_send![desc, typeCodeValue];
        }
        mac_ae::classify_quit_reason(Some(code))
    })
}

/// Captures the quit reason synchronously from
/// `NSAppleEventManager.sharedAppleEventManager().currentAppleEvent`.
fn current_quit_reason() -> QuitReason {
    // SAFETY: called on the main thread inside `applicationShouldTerminate:`;
    // `sharedAppleEventManager` and `currentAppleEvent` are standard Foundation selectors.
    autoreleasepool(|| unsafe {
        let manager: *mut AnyObject = msg_send![class!(NSAppleEventManager), sharedAppleEventManager];
        let Some(manager) = manager.as_ref() else {
            return QuitReason::User;
        };
        let event: *mut AnyObject = msg_send![manager, currentAppleEvent];
        classify_apple_event(event.as_ref())
    })
}

/// Invoked by `RuneApplicationDelegate::applicationShouldTerminate:`. A panic answers
/// `NSTerminateNow`, as an app without the hook would, instead of unwinding into AppKit.
fn should_terminate() -> usize {
    std::panic::catch_unwind(terminate_reply).unwrap_or_else(|_| {
        eprintln!("rune: quit request panicked");
        TERMINATE_NOW
    })
}

fn terminate_reply() -> usize {
    let reason = current_quit_reason();
    let effects = request::send(ConsentEvent::OsQuitRequested {
        has_hooks: request::has_mac_terminate_hooks(),
        quitting: super::quitting(),
        reason,
    });
    let mut reply = None;
    let mut pending_callbacks = Vec::new();
    for effect in effects {
        match effect {
            ConsentEffect::ResolveToken { token, allow } => {
                if let Some(cb) = request::take_callback(token) {
                    pending_callbacks.push((cb, allow));
                }
            }
            ConsentEffect::ReturnMacNow => {
                let _ = super::send(super::Event::Start {
                    ending: false,
                    after: super::After::Exit,
                    reason,
                });
                reply = Some(TERMINATE_NOW);
            }
            ConsentEffect::WakeAndReturnMacLater => {
                if request::wake_loop() {
                    reply = Some(TERMINATE_LATER);
                } else {
                    for fail_effect in request::send(ConsentEvent::WakeFailed) {
                        if let ConsentEffect::ResolveToken { token, allow } = fail_effect
                            && let Some(cb) = request::take_callback(token)
                        {
                            pending_callbacks.push((cb, allow));
                        }
                    }
                    let _ = super::send(super::Event::Start {
                        ending: false,
                        after: super::After::Exit,
                        reason,
                    });
                    reply = Some(TERMINATE_NOW);
                }
            }
            ConsentEffect::ReturnMacLater => reply = Some(TERMINATE_LATER),
            ConsentEffect::ScheduleMacReply => schedule_reply(),
            ConsentEffect::WakeLoop
            | ConsentEffect::SendMacReply { .. }
            | ConsentEffect::SuppressExit
            | ConsentEffect::ExecuteAction { .. } => {}
        }
    }
    request::resolve_callbacks_off_ffi(pending_callbacks);
    if let Some(code) = reply {
        return code;
    }
    let _ = super::send(super::Event::Start {
        ending: false,
        after: super::After::Exit,
        reason,
    });
    TERMINATE_NOW
}

pub(super) fn warn_if_foreign_delegate() {
    if FOREIGN_DELEGATE.load(Ordering::Relaxed) && !WARNED_FOREIGN.swap(true, Ordering::Relaxed) {
        eprintln!(
            "rune: app delegate already implements applicationShouldTerminate:; App::on_quit_request will not be called"
        );
    }
}

pub(super) fn on_loop_idle() {
    for effect in request::send(ConsentEvent::LoopIdle) {
        if effect == ConsentEffect::ScheduleMacReply {
            schedule_reply();
        }
    }
}

/// Schedules one main-run-loop block in `kCFRunLoopCommonModes` so it runs inside AppKit's
/// `NSModalPanelRunLoopMode` once the active winit handler has returned (`Loop::Idle`).
pub(super) fn schedule_reply() {
    let ran = Cell::new(false);
    let block = RcBlock::new(move || {
        if ran.replace(true) {
            return;
        }
        flush_reply();
    });
    // SAFETY: called on the main thread; `CFRunLoopGetMain()` and `kCFRunLoopCommonModes` are
    // valid for the process lifetime, and `CFRunLoopPerformBlock` copies `block`.
    unsafe {
        let run_loop = CFRunLoopGetMain();
        CFRunLoopPerformBlock(run_loop, kCFRunLoopCommonModes, &block);
        CFRunLoopWakeUp(run_loop);
    }
}

fn flush_reply() {
    if !NSThread::is_main_thread() {
        return;
    }
    for effect in request::send(ConsentEvent::FlushReply { loop_state: super::loop_state() }) {
        if let ConsentEffect::SendMacReply { decision } = effect {
            let allow = match decision {
                ReplyDecision::Allow(reason) => {
                    let _ = super::send(super::Event::Start {
                        ending: false,
                        after: super::After::Exit,
                        reason,
                    });
                    true
                }
                ReplyDecision::Defer => false,
            };
            // SAFETY: Verified above that we are on the main thread, outside any winit handler
            // (`Loop::Idle`), replying once to a prior `NSTerminateLater` return.
            let app = unsafe { NSApplication::shared_application() };
            app.reply_to_application_should_terminate(allow);
        }
    }
}

// TODO(rune-objc): remove bridge once `platform::macos::appearance::existing_shared_app` migrates.
fn existing_shared_app() -> Option<Retained<NSApplication>> {
    let mtm = objc2::MainThreadMarker::new()?;
    let app = crate::platform::macos::appearance::existing_shared_app(mtm)?;
    // SAFETY: `objc2::rc::Retained::into_raw` transfers the exact `+1` retain count of the live
    // `NSApplication` pointer into `rune_objc::Retained::from_retained`.
    unsafe { Retained::from_retained(objc2::rc::Retained::into_raw(app).cast::<NSApplication>()) }
}

/// Orders every `NSWindow` in `NSApp.windows` off screen and flushes Core Animation
/// synchronously before `quit.last` (`storage::close()`, WAL flush, trace finish) runs on a fast
/// exit, matching Windows's instant window teardown.
///
/// No-ops off the main thread or when `NSApp` has not been initialized yet so headless CLI and
/// unit-test exits never initialize `NSApplication`.
pub(super) fn order_out_own_windows() {
    if !NSThread::is_main_thread() {
        return;
    }
    let Some(app) = existing_shared_app() else {
        return;
    };
    autoreleasepool(|| {
        let windows = app.windows();
        let count = windows.count();
        if count == 0 {
            return;
        }
        for i in 0..count {
            if let Some(window) = windows.object_at_index(i) {
                // SAFETY: `NSApplication.windows` contains `NSWindow` instances.
                let window = unsafe { window.cast::<NSWindow>() };
                window.order_out(None);
            }
        }
        if lookup_class(c"CATransaction").is_some() {
            CATransaction::flush();
        }
    });
}

pub(super) fn install() {
    if !NSThread::is_main_thread() {
        return;
    }
    if !winit::platform::macos::set_should_terminate_handler(Some(should_terminate)) {
        FOREIGN_DELEGATE.store(true, Ordering::Relaxed);
        if request::has_mac_terminate_hooks() {
            warn_if_foreign_delegate();
        }
    }
}