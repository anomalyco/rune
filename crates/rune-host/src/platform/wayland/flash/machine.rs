//! Compositor confirmation transitions for a single Wayland flash request.

use std::time::Duration;

use crate::machine::{Attempt, Effects, Seq};
use crate::time::Instant;

use super::compute_deadline;

/// Whether an earlier `flash(true)` wait expired without compositor confirmation on this window.
#[cfg_attr(
    not(any(
        test, feature = "test-hooks",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum Latch {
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
        test, feature = "test-hooks",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum State {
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
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
impl State {
    #[doc(hidden)] pub const fn idle_for(latch: Latch) -> Self {
        match latch {
            Latch::Ready => Self::Idle,
            Latch::TimedOut => Self::IdleTimedOut,
        }
    }

    /// True while registry discovery, token, or activation sync is still pending.
    #[doc(hidden)] pub const fn is_pending(self) -> bool {
        matches!(
            self,
            Self::AwaitingRegistry { .. } | Self::AwaitingToken { .. } | Self::AwaitingSync { .. }
        )
    }

    /// True when programmatic close/quit should defer waiting for this window's flash confirmation.
    #[doc(hidden)] pub const fn blocks_close(self) -> bool {
        matches!(
            self,
            Self::AwaitingRegistry { latch: Latch::Ready, .. }
                | Self::AwaitingToken { latch: Latch::Ready, .. }
                | Self::AwaitingSync { latch: Latch::Ready, .. }
        )
    }

    /// True when the per-window timeout latch is currently active.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub const fn is_timed_out(self) -> bool {
        matches!(self.latch(), Latch::TimedOut)
    }

    /// Current timeout latch state.
    #[doc(hidden)] pub const fn latch(self) -> Latch {
        match self {
            Self::Idle => Latch::Ready,
            Self::IdleTimedOut => Latch::TimedOut,
            Self::AwaitingRegistry { latch, .. }
            | Self::AwaitingToken { latch, .. }
            | Self::AwaitingSync { latch, .. } => latch,
        }
    }

    /// Timeout deadline while a request is in flight, or `None` while idle.
    #[doc(hidden)] pub const fn deadline(self) -> Option<Instant> {
        match self {
            Self::AwaitingRegistry { deadline, .. }
            | Self::AwaitingToken { deadline, .. }
            | Self::AwaitingSync { deadline, .. } => Some(deadline),
            Self::Idle | Self::IdleTimedOut => None,
        }
    }

    /// Active attempt identifier while a request is in flight, or `None` while idle.
    #[doc(hidden)] pub const fn attempt(self) -> Option<Attempt> {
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
        test, feature = "test-hooks",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Event {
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
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Effect {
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
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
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
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[doc(hidden)] pub fn step(seq: &mut Seq, state: &mut State, event: Event) -> Effects<Effect> {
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
