//! Pure state machine, wire seam, and close/quit deferral rules for opt-in Wayland
//! `WindowHandle::flash(true)` compositor confirmation (`App::flash_wait` /
//! `WindowSpec::flash_wait`).
//!
//! On Wayland, `winit`'s `request_user_attention(Some(Informational))` only commits an
//! `xdg_activation_token_v1` request and sends `xdg_activation_v1.activate` asynchronously when
//! `done` arrives later. When a window opts into `flash_wait(Some(limit))`, Rune routes Wayland
//! `flash(true)` through `platform::activation::Activator`:
//!
//! `get_activation_token` -> `set_surface` -> `commit` -> `done` ->
//! `xdg_activation_v1.activate` -> `wl_display.sync` -> `wl_callback.done`
//!
//! Programmatic closes (`WindowHandle::close`, `AppHandle::close`, `Tx::close_window`) and quits
//! (`AppHandle::quit`, `Tx::quit`, `AppHandle::relaunch`, `Tx::relaunch`) defer until
//! `wl_callback.done` or `limit` expires, keeping the Wayland `wl_surface` mapped before running
//! `on_close` / `on_quit` / teardown. Once a wait times out on a window, that window latches
//! [`Latch::TimedOut`] so later `flash(true)` calls still issue non-blocking requests without
//! holding up closes or quits until either a later request completes or the window is shown again.

#[doc(hidden)] pub mod machine;

use std::time::Duration;

use crate::time::Instant;

use super::activation::StartFlush;
#[doc(hidden)] pub use machine::{Effect, Event, Latch, State, step};

/// Upper-bound fallback when `now.checked_add(wait)` overflows (for example `Duration::MAX`).
const MAX_FALLBACK_WAIT: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// Normalizes an `App::flash_wait` / `WindowSpec::flash_wait` duration so `Some(Duration::ZERO)`
/// behaves identically to `None` (no wait).
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub const fn normalize_wait(wait: Option<Duration>) -> Option<Duration> {
    match wait {
        Some(d) if !d.is_zero() => Some(d),
        _ => None,
    }
}

/// Computes a monotonic deadline without panicking or wrapping on extreme durations such as
/// `Duration::MAX`.
#[cfg_attr(
    not(any(
        test, feature = "test-hooks",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
#[doc(hidden)] pub fn compute_deadline(now: Instant, wait: Duration) -> Instant {
    now.checked_add(wait)
        .or_else(|| now.checked_add(MAX_FALLBACK_WAIT))
        .unwrap_or(now)
}

/// Wire seam for sending `wl_display.get_registry` followed by `wl_display.sync` and a
/// non-blocking flush so request order and fatal-flush teardown are tested deterministically.
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[doc(hidden)] pub trait RegistryWire {
    fn get_registry(&mut self);
    fn display_sync(&mut self);
    fn flush_registry(&mut self) -> StartFlush;
    fn destroy_sync(&mut self);
    fn destroy_registry(&mut self);
    fn drain_pending(&mut self);
    fn flush(&mut self);
}

/// Starts non-blocking Wayland registry discovery (`get_registry` -> `sync` -> flush).
/// Returns `true` when `wl_callback.done` is awaited, or `false` after cleaning up both proxies
/// if flushing hit a fatal connection error.
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[doc(hidden)] pub fn begin_registry_discovery(wire: &mut impl RegistryWire) -> bool {
    wire.get_registry();
    wire.display_sync();
    match wire.flush_registry() {
        StartFlush::Sent => true,
        StartFlush::Fatal => {
            wire.drain_pending();
            wire.destroy_sync();
            wire.destroy_registry();
            wire.drain_pending();
            wire.flush();
            false
        }
    }
}

/// Wire seam for sending `xdg_activation_v1.activate(token, surface)` immediately followed by
/// `wl_display.sync` and a non-blocking flush so request order and fatal-flush teardown are
/// verified deterministically on every host.
#[cfg_attr(
    not(any(
        test, feature = "test-hooks",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
#[doc(hidden)] pub trait SyncWire {
    fn activate(&mut self, token: String);
    fn display_sync(&mut self);
    fn flush_sync(&mut self) -> StartFlush;
    fn destroy_sync(&mut self);
    fn drain_pending(&mut self);
    fn flush(&mut self);
}

/// Sends `xdg_activation_v1.activate` then `wl_display.sync` on the shared Wayland connection
/// without blocking. Returns `true` when `wl_callback.done` is now awaited, or `false` after
/// destroying the callback proxy if flushing hit a fatal connection error.
#[cfg_attr(
    not(any(
        test, feature = "test-hooks",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
#[doc(hidden)] pub fn activate_and_sync(wire: &mut impl SyncWire, token: String) -> bool {
    wire.activate(token);
    wire.display_sync();
    match wire.flush_sync() {
        StartFlush::Sent => true,
        StartFlush::Fatal => {
            wire.drain_pending();
            wire.destroy_sync();
            wire.drain_pending();
            wire.flush();
            false
        }
    }
}

/// Per-window deferred programmatic close (`WindowHandle::close`, `AppHandle::close`,
/// `Tx::close_window`) waiting for Wayland `flash(true)` confirmation.
#[cfg_attr(
    not(any(
        test, feature = "test-hooks",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum CloseDefer {
    #[default]
    None,
    Pending,
}

#[cfg_attr(
    not(any(
        test, feature = "test-hooks",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
impl CloseDefer {
    #[doc(hidden)] pub const fn is_pending(self) -> bool {
        matches!(self, Self::Pending)
    }

    #[doc(hidden)] pub fn mark_pending(&mut self) {
        *self = Self::Pending;
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn take(&mut self) -> bool {
        matches!(std::mem::replace(self, Self::None), Self::Pending)
    }

    #[cfg_attr(
        not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn clear(&mut self) {
        *self = Self::None;
    }
}

/// App-wide deferred programmatic quit/relaunch (`AppHandle::quit`, `Tx::quit`,
/// `AppHandle::relaunch`, `Tx::relaunch`) waiting on one or more windows' Wayland `flash(true)`
/// confirmations.
#[cfg_attr(
    not(any(
        test, feature = "test-hooks",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum QuitDefer {
    #[default]
    None,
    Pending(crate::quit::After),
}

#[cfg_attr(
    not(any(
        test, feature = "test-hooks",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
impl QuitDefer {
    #[doc(hidden)] pub const fn is_pending(self) -> bool {
        matches!(self, Self::Pending(_))
    }

    /// Records a programmatic quit/relaunch, letting `After::Relaunch` win over `After::Exit`.
    #[doc(hidden)] pub fn record(&mut self, after: crate::quit::After) {
        *self = match *self {
            Self::None => Self::Pending(after),
            Self::Pending(prev) => Self::Pending(prev.max(after)),
        };
    }

    /// Takes the deferred quit once no window holds a blocking Wayland `flash(true)` wait.
    #[doc(hidden)] pub fn take_if_ready(&mut self, any_blocking: bool) -> Option<crate::quit::After> {
        if any_blocking {
            return None;
        }
        match std::mem::replace(self, Self::None) {
            Self::None => None,
            Self::Pending(after) => Some(after),
        }
    }

    #[doc(hidden)] pub fn clear(&mut self) {
        *self = Self::None;
    }
}

/// How `Windows` asks each host to reconcile its Wayland `flash(true)` wait during cleanup or quit.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum FlashReconcile {
    /// Flush any deferred programmatic close whose wait already ended (completed, timed out,
    /// cancelled, hidden, or GPU-loss-latched) and report whether this host is still blocking.
    Poll,
    /// Display connection reported a fatal error: cancel any pending wait and flush deferred close.
    CancelForDisplayError,
    /// `QuitReason::SessionEnd`: cancel any pending wait and discard deferred close (`quit_hosts`
    /// runs immediately after).
    CancelForSessionEnd,
}

/// Inputs deciding whether a programmatic window close should defer for Wayland `flash(true)`.
#[cfg_attr(
    not(any(
        test, feature = "test-hooks",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct DeferFacts {
    pub wayland: bool,
    pub has_blocking_flash: bool,
    pub shown: bool,
    pub finished: bool,
    pub gpu_loss_failed: bool,
    pub loop_exiting: bool,
    pub quitting: bool,
    pub quit_cleanup_active: bool,
    pub session_end: bool,
    pub display_error: bool,
}

/// Returns `true` when programmatic close should stay deferred with `wl_surface` still mapped.
#[cfg_attr(
    not(any(
        test, feature = "test-hooks",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
#[doc(hidden)] pub const fn should_defer_programmatic_close(f: DeferFacts) -> bool {
    f.wayland
        && f.has_blocking_flash
        && f.shown
        && !f.finished
        && !f.gpu_loss_failed
        && !f.loop_exiting
        && !f.quitting
        && !f.quit_cleanup_active
        && !f.session_end
        && !f.display_error
}

/// Returns `true` when programmatic quit/relaunch should stay deferred until all blocking Wayland
/// `flash(true)` waits settle, time out, or cancel.
#[cfg_attr(
    not(any(
        test, feature = "test-hooks",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub const fn should_defer_programmatic_quit(
    wayland: bool,
    any_blocking_flash: bool,
    caller_gpu_loss_failed: bool,
    loop_exiting: bool,
    quitting: bool,
    quit_cleanup_active: bool,
    session_end: bool,
    display_error: bool,
) -> bool {
    wayland
        && any_blocking_flash
        && !caller_gpu_loss_failed
        && !loop_exiting
        && !quitting
        && !quit_cleanup_active
        && !session_end
        && !display_error
}

#[cfg(any(
    all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")),
    all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
))]
mod ui_thread {
    use std::cell::Cell;

    use crate::quit::After;

    use super::{QuitDefer, should_defer_programmatic_quit};

    thread_local! {
        static ANY_BLOCKING: Cell<bool> = const { Cell::new(false) };
        static DEFERRED_QUIT_ACTIVE: Cell<bool> = const { Cell::new(false) };
        static QUEUED_QUIT: Cell<QuitDefer> = const { Cell::new(QuitDefer::None) };
    }

    #[doc(hidden)] pub fn any_blocking() -> bool {
        ANY_BLOCKING.get()
    }

    #[doc(hidden)] pub fn set_any_blocking(blocking: bool) {
        ANY_BLOCKING.set(blocking);
    }

    #[doc(hidden)] pub fn has_deferred_quit() -> bool {
        DEFERRED_QUIT_ACTIVE.get() || QUEUED_QUIT.get().is_pending()
    }

    #[doc(hidden)] pub fn set_deferred_quit_active(active: bool) {
        DEFERRED_QUIT_ACTIVE.set(active);
    }

    #[doc(hidden)] pub fn has_queued_quit() -> bool {
        QUEUED_QUIT.get().is_pending()
    }

    #[doc(hidden)] pub fn take_queued_quit() -> Option<After> {
        let mut q = QUEUED_QUIT.get();
        let taken = q.take_if_ready(false);
        QUEUED_QUIT.set(q);
        taken
    }

    #[doc(hidden)] pub fn queue_deferred_quit(after: After) {
        let mut q = QUEUED_QUIT.get();
        q.record(after);
        QUEUED_QUIT.set(q);
    }

    #[doc(hidden)] pub fn reset_thread_state() {
        ANY_BLOCKING.set(false);
        DEFERRED_QUIT_ACTIVE.set(false);
        QUEUED_QUIT.set(QuitDefer::None);
    }

    /// Returns `true` when the caller should skip exiting right now because a Wayland window holds
    /// a blocking `flash(true)` wait and the quit has been queued for `Windows::cleanup`.
    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
    #[doc(hidden)] pub fn is_session_end_reason() -> bool {
        crate::quit::quit_request_asking()
            .map(|(reason, _, _)| reason)
            .or_else(crate::quit::quit_reason)
            .is_some_and(crate::QuitReason::is_session_end)
    }

    /// Queues `after` and returns `true` if programmatic quit must defer for an active Wayland
    /// `flash(true)` wait on the current event loop.
    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
    #[doc(hidden)] pub fn try_defer_quit(
        wayland: bool,
        caller_gpu_loss_failed: bool,
        loop_exiting: bool,
        display_error: bool,
        after: After,
    ) -> bool {
        if !should_defer_programmatic_quit(
            wayland,
            any_blocking(),
            caller_gpu_loss_failed,
            loop_exiting,
            crate::quit::quitting(),
            crate::quit::cleanup::is_active(),
            is_session_end_reason(),
            display_error,
        ) {
            return false;
        }
        queue_deferred_quit(after);
        true
    }
}

#[cfg(any(
    all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")),
    all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
))]
#[doc(hidden)] pub use ui_thread::{
    any_blocking, has_deferred_quit, has_queued_quit, reset_thread_state, set_any_blocking,
    set_deferred_quit_active, take_queued_quit,
};
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub use ui_thread::{is_session_end_reason, try_defer_quit};
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[doc(hidden)] pub use ui_thread::queue_deferred_quit;

/// Reports whether winit's shared Wayland display connection already recorded a fatal error.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub fn has_display_error(event_loop: &winit::event_loop::ActiveEventLoop) -> bool {
    winit::raw_window_handle::HasDisplayHandle::display_handle(event_loop)
        .ok()
        .and_then(|display| crate::platform::wayland::teardown::display_error(display.as_raw()))
        .is_some()
}
