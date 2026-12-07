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

use std::time::Duration;

use crate::machine::{Attempt, Effects, Seq};
use crate::time::Instant;

use super::activation::StartFlush;

/// Upper-bound fallback when `now.checked_add(wait)` overflows (for example `Duration::MAX`).
const MAX_FALLBACK_WAIT: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// Normalizes an `App::flash_wait` / `WindowSpec::flash_wait` duration so `Some(Duration::ZERO)`
/// behaves identically to `None` (no wait).
#[cfg(test)]
pub(crate) const fn normalize_wait(wait: Option<Duration>) -> Option<Duration> {
    match wait {
        Some(d) if !d.is_zero() => Some(d),
        _ => None,
    }
}

/// Computes a monotonic deadline without panicking or wrapping on extreme durations such as
/// `Duration::MAX`.
#[cfg_attr(
    not(any(
        test,
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
pub(crate) fn compute_deadline(now: Instant, wait: Duration) -> Instant {
    now.checked_add(wait)
        .or_else(|| now.checked_add(MAX_FALLBACK_WAIT))
        .unwrap_or(now)
}

/// Whether an earlier `flash(true)` wait expired without compositor confirmation on this window.
#[cfg_attr(
    not(any(
        test,
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Latch {
    /// No unrecovered timeout: an in-flight `flash(true)` defers programmatic close/quit until
    /// `wl_callback.done` or its deadline.
    #[default]
    Ready,
    /// An earlier wait expired: later `flash(true)` calls still issue non-blocking requests so a
    /// reply can clear the latch, but programmatic closes and quits proceed immediately.
    TimedOut,
}

/// Explicit phase of one Wayland window's `flash(true)` `xdg_activation_v1` + `wl_display.sync`
/// confirmation roundtrip.
#[cfg_attr(
    not(any(
        test,
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum State {
    /// No flash request is in flight and the window is ready to wait on the next `flash(true)`.
    #[default]
    Idle,
    /// No flash request is in flight; a previous wait expired without compositor confirmation.
    IdleTimedOut,
    /// Non-blocking `wl_display.get_registry` + `wl_display.sync` discovery is in flight before
    /// `xdg_activation_v1` can be bound; shares `deadline` with token + activation sync.
    AwaitingRegistry { attempt: Attempt, deadline: Instant, latch: Latch },
    /// `xdg_activation_token_v1` was committed (`set_surface` + `commit`, no input serial);
    /// waiting for `xdg_activation_token_v1.done` until `deadline`.
    AwaitingToken { attempt: Attempt, deadline: Instant, latch: Latch },
    /// `xdg_activation_v1.activate` and `wl_display.sync` were sent; waiting for
    /// `wl_callback.done` until `deadline` (same deadline started at `flash(true)`).
    AwaitingSync { attempt: Attempt, deadline: Instant, latch: Latch },
}

#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
impl State {
    pub(crate) const fn idle_for(latch: Latch) -> Self {
        match latch {
            Latch::Ready => Self::Idle,
            Latch::TimedOut => Self::IdleTimedOut,
        }
    }

    /// True while registry discovery, token, or activation sync is still pending.
    pub(crate) const fn is_pending(self) -> bool {
        matches!(
            self,
            Self::AwaitingRegistry { .. } | Self::AwaitingToken { .. } | Self::AwaitingSync { .. }
        )
    }

    /// True when programmatic close/quit should defer waiting for this window's flash confirmation.
    pub(crate) const fn blocks_close(self) -> bool {
        matches!(
            self,
            Self::AwaitingRegistry { latch: Latch::Ready, .. }
                | Self::AwaitingToken { latch: Latch::Ready, .. }
                | Self::AwaitingSync { latch: Latch::Ready, .. }
        )
    }

    /// True when the per-window timeout latch is currently active.
    #[cfg(test)]
    pub(crate) const fn is_timed_out(self) -> bool {
        matches!(self.latch(), Latch::TimedOut)
    }

    /// Current timeout latch state.
    pub(crate) const fn latch(self) -> Latch {
        match self {
            Self::Idle => Latch::Ready,
            Self::IdleTimedOut => Latch::TimedOut,
            Self::AwaitingRegistry { latch, .. }
            | Self::AwaitingToken { latch, .. }
            | Self::AwaitingSync { latch, .. } => latch,
        }
    }

    /// Timeout deadline while a request is in flight, or `None` while idle.
    pub(crate) const fn deadline(self) -> Option<Instant> {
        match self {
            Self::AwaitingRegistry { deadline, .. }
            | Self::AwaitingToken { deadline, .. }
            | Self::AwaitingSync { deadline, .. } => Some(deadline),
            Self::Idle | Self::IdleTimedOut => None,
        }
    }

    /// Active attempt identifier while a request is in flight, or `None` while idle.
    pub(crate) const fn attempt(self) -> Option<Attempt> {
        match self {
            Self::AwaitingRegistry { attempt, .. }
            | Self::AwaitingToken { attempt, .. }
            | Self::AwaitingSync { attempt, .. } => Some(attempt),
            Self::Idle | Self::IdleTimedOut => None,
        }
    }
}

/// Inputs driving [`step`] for one Wayland window's `flash(true)` confirmation.
#[cfg_attr(
    not(any(
        test,
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    /// Caller issued `WindowHandle::flash(true)` with a configured `wait` bound.
    Start { can_request: bool, wait: Duration, now: Instant },
    /// Caller issued `WindowHandle::flash(true)` while `ActivatorSlot` is `Unbound` or `Binding`.
    StartWhileBinding { wait: Duration, now: Instant },
    /// Initial `wl_display.get_registry` + `wl_display.sync` roundtrip completed at `now`.
    RegistryDone { supported: bool, now: Instant },
    /// Compositor answered `xdg_activation_token_v1.done { token }` for `attempt`.
    TokenDone { attempt: Attempt, token: String },
    /// Compositor answered `wl_callback.done` for `wl_display.sync` sent after `activate`.
    SyncDone { attempt: Attempt },
    /// Wire send/flush hit a fatal Wayland error or `xdg_activation_v1` was removed.
    Failed { attempt: Attempt },
    /// Event-loop turn reached `now`.
    Tick { now: Instant },
    /// `flash(false)`, user close, `WindowEvent::Destroyed`, `QuitReason::SessionEnd`, fatal
    /// display error, terminal GPU loss, hide, release, or teardown.
    Cancel,
    /// The window transitioned from unopened/hidden to shown, clearing any timeout latch.
    Shown,
}

/// Side effects emitted by [`step`] in strict execution order.
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    /// Start non-blocking `wl_display.get_registry` + `wl_display.sync` discovery.
    BeginRegistry { attempt: Attempt },
    /// Destroy pending registry-discovery `wl_callback` (if unanswered) and `wl_registry` proxies.
    DestroyRegistry { attempt: Attempt },
    /// Destroy the `xdg_activation_token_v1` proxy belonging to `attempt`, if still live.
    DestroyToken { attempt: Attempt },
    /// Commit a new `xdg_activation_token_v1` (`set_surface` + `commit`, no serial/app_id).
    RequestToken { attempt: Attempt },
    /// Call `xdg_activation_v1.activate(token, surface)` followed by `wl_display.sync`.
    ActivateAndSync { attempt: Attempt, token: String },
    /// Drop the client handle to the answered `wl_callback` (already destroyed by `done`).
    ClearSync { attempt: Attempt },
    /// Locally destroy an unanswered `wl_callback` proxy via `backend().destroy_object`.
    DestroySync { attempt: Attempt },
}

#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
fn cancel_effect(state: State) -> Option<Effect> {
    match state {
        State::AwaitingRegistry { attempt, .. } => Some(Effect::DestroyRegistry { attempt }),
        State::AwaitingToken { attempt, .. } => Some(Effect::DestroyToken { attempt }),
        State::AwaitingSync { attempt, .. } => Some(Effect::DestroySync { attempt }),
        State::Idle | State::IdleTimedOut => None,
    }
}

/// Advances one Wayland window's `flash(true)` confirmation state machine.
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) fn step(seq: &mut Seq, state: &mut State, event: Event) -> Effects<Effect> {
    match (*state, event) {
        (cur, Event::Start { can_request, wait, now }) => {
            let latch = cur.latch();
            let mut out = Effects::none();
            if let Some(cleanup) = cancel_effect(cur) {
                out.push(cleanup);
            }
            if !can_request || wait.is_zero() {
                *state = State::idle_for(latch);
                return out;
            }
            let attempt = seq.next();
            *state = State::AwaitingToken { attempt, deadline: compute_deadline(now, wait), latch };
            out.push(Effect::RequestToken { attempt });
            out
        }
        (cur, Event::StartWhileBinding { wait, now }) => {
            let latch = cur.latch();
            if wait.is_zero() {
                *state = State::idle_for(latch);
                return cancel_effect(cur).map_or_else(Effects::none, Effects::one);
            }
            let attempt = seq.next();
            let deadline = compute_deadline(now, wait);
            if matches!(cur, State::AwaitingRegistry { .. }) {
                // Reuse the already-in-flight `wl_registry` + `wl_display.sync`.
                *state = State::AwaitingRegistry { attempt, deadline, latch };
                return Effects::none();
            }
            let mut out = Effects::none();
            if let Some(cleanup) = cancel_effect(cur) {
                out.push(cleanup);
            }
            *state = State::AwaitingRegistry { attempt, deadline, latch };
            out.push(Effect::BeginRegistry { attempt });
            out
        }
        (
            State::AwaitingRegistry { attempt, deadline, latch },
            Event::RegistryDone { supported, now },
        ) => {
            if !supported {
                *state = State::idle_for(latch);
                Effects::one(Effect::DestroyRegistry { attempt })
            } else if now >= deadline {
                // Registry is now bound; time out the flash without sending a doomed token request.
                *state = State::IdleTimedOut;
                Effects::none()
            } else {
                *state = State::AwaitingToken { attempt, deadline, latch };
                Effects::one(Effect::RequestToken { attempt })
            }
        }
        (
            State::AwaitingToken { attempt: cur, deadline, latch },
            Event::TokenDone { attempt, token },
        ) if cur == attempt => {
            if token.is_empty() {
                *state = State::Idle;
                Effects::one(Effect::DestroyToken { attempt })
            } else {
                *state = State::AwaitingSync { attempt, deadline, latch };
                Effects::two(
                    Effect::DestroyToken { attempt },
                    Effect::ActivateAndSync { attempt, token },
                )
            }
        }
        (State::AwaitingSync { attempt: cur, .. }, Event::SyncDone { attempt }) if cur == attempt => {
            *state = State::Idle;
            Effects::one(Effect::ClearSync { attempt })
        }
        (State::AwaitingRegistry { attempt: cur, latch, .. }, Event::Failed { attempt })
            if cur == attempt =>
        {
            *state = State::idle_for(latch);
            Effects::one(Effect::DestroyRegistry { attempt })
        }
        (State::AwaitingToken { attempt: cur, latch, .. }, Event::Failed { attempt })
            if cur == attempt =>
        {
            *state = State::idle_for(latch);
            Effects::one(Effect::DestroyToken { attempt })
        }
        (State::AwaitingSync { attempt: cur, latch, .. }, Event::Failed { attempt })
            if cur == attempt =>
        {
            *state = State::idle_for(latch);
            Effects::one(Effect::DestroySync { attempt })
        }
        (State::AwaitingRegistry { attempt, deadline, .. }, Event::Tick { now })
            if now >= deadline =>
        {
            *state = State::IdleTimedOut;
            Effects::one(Effect::DestroyRegistry { attempt })
        }
        (State::AwaitingToken { attempt, deadline, .. }, Event::Tick { now })
            if now >= deadline =>
        {
            *state = State::IdleTimedOut;
            Effects::one(Effect::DestroyToken { attempt })
        }
        (State::AwaitingSync { attempt, deadline, .. }, Event::Tick { now }) if now >= deadline => {
            *state = State::IdleTimedOut;
            Effects::one(Effect::DestroySync { attempt })
        }
        (cur, Event::Cancel) => {
            let latch = cur.latch();
            *state = State::idle_for(latch);
            cancel_effect(cur).map_or_else(Effects::none, Effects::one)
        }
        (State::IdleTimedOut, Event::Shown) => {
            *state = State::Idle;
            Effects::none()
        }
        (State::AwaitingRegistry { attempt, deadline, latch: Latch::TimedOut }, Event::Shown) => {
            *state = State::AwaitingRegistry { attempt, deadline, latch: Latch::Ready };
            Effects::none()
        }
        (State::AwaitingToken { attempt, deadline, latch: Latch::TimedOut }, Event::Shown) => {
            *state = State::AwaitingToken { attempt, deadline, latch: Latch::Ready };
            Effects::none()
        }
        (State::AwaitingSync { attempt, deadline, latch: Latch::TimedOut }, Event::Shown) => {
            *state = State::AwaitingSync { attempt, deadline, latch: Latch::Ready };
            Effects::none()
        }
        (
            State::Idle
            | State::IdleTimedOut
            | State::AwaitingRegistry { .. }
            | State::AwaitingToken { .. }
            | State::AwaitingSync { .. },
            Event::RegistryDone { .. }
            | Event::TokenDone { .. }
            | Event::SyncDone { .. }
            | Event::Failed { .. }
            | Event::Tick { .. }
            | Event::Shown,
        ) => Effects::none(),
    }
}

/// Wire seam for sending `wl_display.get_registry` followed by `wl_display.sync` and a
/// non-blocking flush so request order and fatal-flush teardown are tested deterministically.
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) trait RegistryWire {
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
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) fn begin_registry_discovery(wire: &mut impl RegistryWire) -> bool {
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
        test,
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
pub(crate) trait SyncWire {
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
        test,
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
pub(crate) fn activate_and_sync(wire: &mut impl SyncWire, token: String) -> bool {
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
        test,
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CloseDefer {
    #[default]
    None,
    Pending,
}

#[cfg_attr(
    not(any(
        test,
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
impl CloseDefer {
    pub(crate) const fn is_pending(self) -> bool {
        matches!(self, Self::Pending)
    }

    pub(crate) fn mark_pending(&mut self) {
        *self = Self::Pending;
    }

    #[cfg(test)]
    pub(crate) fn take(&mut self) -> bool {
        matches!(std::mem::replace(self, Self::None), Self::Pending)
    }

    #[cfg_attr(
        not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))),
        allow(dead_code)
    )]
    pub(crate) fn clear(&mut self) {
        *self = Self::None;
    }
}

/// App-wide deferred programmatic quit/relaunch (`AppHandle::quit`, `Tx::quit`,
/// `AppHandle::relaunch`, `Tx::relaunch`) waiting on one or more windows' Wayland `flash(true)`
/// confirmations.
#[cfg_attr(
    not(any(
        test,
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum QuitDefer {
    #[default]
    None,
    Pending(crate::quit::After),
}

#[cfg_attr(
    not(any(
        test,
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
impl QuitDefer {
    pub(crate) const fn is_pending(self) -> bool {
        matches!(self, Self::Pending(_))
    }

    /// Records a programmatic quit/relaunch, letting `After::Relaunch` win over `After::Exit`.
    pub(crate) fn record(&mut self, after: crate::quit::After) {
        *self = match *self {
            Self::None => Self::Pending(after),
            Self::Pending(prev) => Self::Pending(prev.max(after)),
        };
    }

    /// Takes the deferred quit once no window holds a blocking Wayland `flash(true)` wait.
    pub(crate) fn take_if_ready(&mut self, any_blocking: bool) -> Option<crate::quit::After> {
        if any_blocking {
            return None;
        }
        match std::mem::replace(self, Self::None) {
            Self::None => None,
            Self::Pending(after) => Some(after),
        }
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::None;
    }
}

/// How `Windows` asks each host to reconcile its Wayland `flash(true)` wait during cleanup or quit.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FlashReconcile {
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
        test,
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DeferFacts {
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
        test,
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
pub(crate) const fn should_defer_programmatic_close(f: DeferFacts) -> bool {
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
        test,
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
#[allow(clippy::too_many_arguments)]
pub(crate) const fn should_defer_programmatic_quit(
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
    all(test, not(target_arch = "wasm32")),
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

    pub(crate) fn any_blocking() -> bool {
        ANY_BLOCKING.get()
    }

    pub(crate) fn set_any_blocking(blocking: bool) {
        ANY_BLOCKING.set(blocking);
    }

    pub(crate) fn has_deferred_quit() -> bool {
        DEFERRED_QUIT_ACTIVE.get() || QUEUED_QUIT.get().is_pending()
    }

    pub(crate) fn set_deferred_quit_active(active: bool) {
        DEFERRED_QUIT_ACTIVE.set(active);
    }

    pub(crate) fn has_queued_quit() -> bool {
        QUEUED_QUIT.get().is_pending()
    }

    pub(crate) fn take_queued_quit() -> Option<After> {
        let mut q = QUEUED_QUIT.get();
        let taken = q.take_if_ready(false);
        QUEUED_QUIT.set(q);
        taken
    }

    pub(crate) fn queue_deferred_quit(after: After) {
        let mut q = QUEUED_QUIT.get();
        q.record(after);
        QUEUED_QUIT.set(q);
    }

    pub(crate) fn reset_thread_state() {
        ANY_BLOCKING.set(false);
        DEFERRED_QUIT_ACTIVE.set(false);
        QUEUED_QUIT.set(QuitDefer::None);
    }

    /// Returns `true` when the caller should skip exiting right now because a Wayland window holds
    /// a blocking `flash(true)` wait and the quit has been queued for `Windows::cleanup`.
    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
    pub(crate) fn is_session_end_reason() -> bool {
        crate::quit::quit_request_asking_reason()
            .or_else(crate::quit::quit_reason)
            .is_some_and(crate::QuitReason::is_session_end)
    }

    /// Queues `after` and returns `true` if programmatic quit must defer for an active Wayland
    /// `flash(true)` wait on the current event loop.
    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
    pub(crate) fn try_defer_quit(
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
    all(test, not(target_arch = "wasm32")),
    all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
))]
pub(crate) use ui_thread::{
    any_blocking, has_deferred_quit, has_queued_quit, reset_thread_state, set_any_blocking,
    set_deferred_quit_active, take_queued_quit,
};
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) use ui_thread::{is_session_end_reason, try_defer_quit};
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) use ui_thread::queue_deferred_quit;

/// Reports whether winit's shared Wayland display connection already recorded a fatal error.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) fn has_display_error(event_loop: &winit::event_loop::ActiveEventLoop) -> bool {
    winit::raw_window_handle::HasDisplayHandle::display_handle(event_loop)
        .ok()
        .and_then(|display| crate::platform::layer_shell::display_error(display.as_raw()))
        .is_some()
}

#[cfg(test)]
#[path = "flash_tests.rs"]
mod tests;