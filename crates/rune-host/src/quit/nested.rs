//! Deferring macOS process termination while another framework's event loop runs nested inside
//! Rune's ([`nested_loop`]).

use super::QuitReason;

/// `NSTerminateCancel`.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(super) const TERMINATE_CANCEL: usize = 0;
/// `NSTerminateLater`.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(super) const TERMINATE_LATER: usize = 2;

/// Chooses the `NSApplicationTerminateReply` returned while a [`nested_loop`] is active, and
/// whether a `replyToApplicationShouldTerminate:` reply must be sent once the nested loop returns.
///
/// User-initiated quits return `NSTerminateCancel` so `terminate:` returns immediately without
/// ending the process or blocking in `NSModalPanelRunLoopMode`. Session-end quits (logout, restart,
/// shutdown) return `NSTerminateLater` so the OS holds termination instead of cancelling logout.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(super) const fn nested_terminate_reply(reason: QuitReason) -> (usize, bool) {
    match reason {
        QuitReason::SessionEnd => (TERMINATE_LATER, true),
        _ => (TERMINATE_CANCEL, false),
    }
}

/// Runs another framework's event loop (such as an embedded Chromium/CEF message loop) nested
/// inside Rune's own.
///
/// On macOS, while `run` executes on the main thread:
/// - A quit via `terminate:` (app menu, Dock, or quit Apple Event) marks [`quitting`](super::quitting)
///   `true` without ending the process so the embedded framework can exit its loop and shut down
///   inside `run`. `App::on_quit_request` hooks are **not** asked while `run` is active.
/// - At logout, restart, or shutdown ([`QuitReason::SessionEnd`]), AppKit is answered with
///   `NSTerminateLater` so the session quit is held until `run` returns rather than cancelled.
/// - `applicationWillTerminate:` (including notifications posted directly by the embedded
///   framework) marks [`quitting`](super::quitting) `true` and defers `LoopExiting` until `run`
///   returns.
/// - Once the outermost `run` returns normally while a quit is under way, Rune finishes the quit
///   synchronously (running `App::on_quit` and the [`fast_exit`](super::fast_exit) callback once,
///   without turning the main run loop again; under [`orderly_exit`](super::orderly_exit), stopping
///   `NSApplication`). Call `nested_loop` outside an active Rune event handler (for example from a
///   scheduled main-run-loop block) so `LoopExiting` can be delivered synchronously on return.
/// - If `run` returns with no quit under way, the app continues normally.
///
/// On non-macOS platforms (and off the macOS main thread), this simply calls `run()`.
pub fn nested_loop(run: impl FnOnce()) {
    #[cfg(target_os = "macos")]
    {
        mac::run_nested(run);
    }
    #[cfg(not(target_os = "macos"))]
    {
        run();
    }
}

#[cfg(target_os = "macos")]
pub(super) fn on_should_terminate(reason: QuitReason) -> Option<usize> {
    mac::on_should_terminate(reason)
}

#[cfg(target_os = "macos")]
mod mac {
    use std::cell::Cell;

    use rune_objc::foundation::NSThread;

    use super::super::{After, Event, QuitReason, quitting, send};
    use super::nested_terminate_reply;

    thread_local! {
        static DEPTH: Cell<usize> = const { Cell::new(0) };
        static DEFERRED_WILL_TERMINATE: Cell<bool> = const { Cell::new(false) };
        static PENDING_SESSION_REPLY: Cell<bool> = const { Cell::new(false) };
    }

    struct DepthGuard;

    impl Drop for DepthGuard {
        fn drop(&mut self) {
            let next = DEPTH.get().saturating_sub(1);
            DEPTH.set(next);
            if next == 0 {
                winit::platform::macos::set_will_terminate_defer_handler(None);
            }
        }
    }

    fn on_will_terminate() -> bool {
        if DEPTH.get() == 0 {
            return false;
        }
        DEFERRED_WILL_TERMINATE.set(true);
        let _ = send(Event::Start {
            ending: false,
            after: After::Exit,
            reason: QuitReason::User,
        });
        true
    }

    pub(super) fn on_should_terminate(reason: QuitReason) -> Option<usize> {
        if DEPTH.get() == 0 {
            return None;
        }
        let _ = send(Event::Start {
            ending: false,
            after: After::Exit,
            reason,
        });
        let (reply, needs_reply) = nested_terminate_reply(reason);
        if needs_reply {
            PENDING_SESSION_REPLY.set(true);
        }
        Some(reply)
    }

    pub(super) fn run_nested(run: impl FnOnce()) {
        if !NSThread::is_main_thread() {
            run();
            return;
        }
        let prev = DEPTH.get();
        DEPTH.set(prev + 1);
        if prev == 0 {
            winit::platform::macos::set_will_terminate_defer_handler(Some(on_will_terminate));
        }
        let guard = DepthGuard;
        run();
        drop(guard);

        if DEPTH.get() != 0 {
            return;
        }
        let deferred = DEFERRED_WILL_TERMINATE.replace(false);
        let pending_reply = PENDING_SESSION_REPLY.replace(false);
        if !(deferred || pending_reply || quitting()) {
            return;
        }
        if pending_reply
            && let Some(app) = crate::platform::macos::appearance::existing_shared_app()
        {
            app.reply_to_application_should_terminate(true);
        }
        winit::platform::macos::trigger_internal_exit();
        if let Some(app) = crate::platform::macos::appearance::existing_shared_app() {
            app.stop(None);
        }
    }
}
