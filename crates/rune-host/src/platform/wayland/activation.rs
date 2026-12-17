//! Pure state machine and protocol request-order seam for non-blocking Wayland
//! `xdg_activation_v1` window self-activation.
//!
//! When an already-shown Wayland window receives `open()` or `focus()` without an explicit
//! activation token (for example, from a key press or click in another window of the same app),
//! Rune requests an `xdg_activation_token_v1` non-blockingly using the latest per-seat input
//! serial and requesting `wl_surface`, then calls `xdg_activation_v1.activate` once `done`
//! arrives. When no input serial is available, `xdg_activation_v1` is absent, or the request
//! fails or times out, it falls back to `request_user_attention(Informational)`.

use std::time::Duration;

use crate::machine::{Attempt, Effects, Seq};
use crate::time::Instant;

/// Fallback timeout for an in-flight `xdg_activation_token_v1` request when a compositor
/// advertises `xdg_activation_v1` but never sends `xdg_activation_token_v1.done`.
#[doc(hidden)] pub const TOKEN_TIMEOUT: Duration = Duration::from_secs(2);

/// Triggering user input captured on Wayland for requesting an `xdg_activation_token_v1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct InputContext {
    /// `wl_seat` global name that produced `serial`.
    pub seat: u32,
    /// Input serial from the triggering pointer button, key event, or touch down.
    pub serial: u32,
    /// Protocol ID of the source `wl_surface` where the input occurred (for example, the
    /// focused window of the same app), if known.
    pub source_surface: Option<u32>,
}

/// Lifecycle state of one Wayland window's non-blocking self-activation request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum State {
    /// No `xdg_activation_token_v1` request is currently in flight.
    #[default]
    Idle,
    /// One `xdg_activation_token_v1` request (`attempt`) has been committed on the Wayland wire
    /// and is waiting for `done` until `deadline`.
    Pending { attempt: Attempt, deadline: Instant },
}

impl State {
    /// True while an `xdg_activation_token_v1` request is awaiting compositor `done`.
    #[doc(hidden)] pub fn is_pending(self) -> bool {
        matches!(self, Self::Pending { .. })
    }

    /// The timeout deadline while a token request is in flight, or `None` while idle.
    #[doc(hidden)] pub fn deadline(self) -> Option<Instant> {
        match self {
            Self::Pending { deadline, .. } => Some(deadline),
            Self::Idle => None,
        }
    }

    /// The active attempt while a token request is in flight, or `None` while idle.
    #[doc(hidden)] pub fn attempt(self) -> Option<Attempt> {
        match self {
            Self::Pending { attempt, .. } => Some(attempt),
            Self::Idle => None,
        }
    }
}

/// Inputs driving [`step`] for one Wayland window's activation.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Event {
    /// Caller asked to open/activate or focus this window.
    Activate {
        /// Explicit token forwarded from outside (startup env, notification, shortcut, or
        /// `WindowHandle::activate`), if any.
        token: Option<String>,
        /// Latest captured Wayland input serial and source surface, if any.
        input: Option<InputContext>,
        /// Whether `xdg_activation_v1` is bound and healthy for this window.
        can_request_token: bool,
        now: Instant,
    },
    /// Compositor answered `xdg_activation_token_v1.done { token }` for `attempt`.
    TokenDone { attempt: Attempt, token: String },
    /// Token request for `attempt` failed to commit/flush, its seat vanished, or the Wayland
    /// connection hit a fatal error.
    TokenFailed { attempt: Attempt },
    /// Event-loop turn reached `now`.
    Tick { now: Instant },
    /// Window is closing, hiding, releasing, or entering terminal GPU loss.
    Cancel,
}

/// Side effects emitted by [`step`] in execution order.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Effect {
    /// Destroy the `xdg_activation_token_v1` proxy belonging to `attempt`, if still live.
    DestroyToken { attempt: Attempt },
    /// Commit a new non-blocking `xdg_activation_token_v1` request tagged with `attempt`.
    RequestToken {
        attempt: Attempt,
        input: InputContext,
    },
    /// Call `xdg_activation_v1.activate(token, target_surface)`.
    Activate { token: String },
    /// Fall back to `window.request_user_attention(Some(UserAttentionType::Informational))`.
    RequestAttention,
}

/// Advances one Wayland window's activation state machine.
#[doc(hidden)] pub fn step(seq: &mut Seq, state: &mut State, event: Event) -> Effects<Effect> {
    match (*state, event) {
        (
            cur,
            Event::Activate {
                token,
                input,
                can_request_token,
                now,
            },
        ) => {
            let mut out = Effects::none();
            if let State::Pending { attempt, .. } = cur {
                out.push(Effect::DestroyToken { attempt });
            }
            *state = State::Idle;
            match (token, input) {
                (Some(token), _) => out.push(activate_effect(token)),
                (None, Some(input)) if can_request_token => {
                    let attempt = seq.next();
                    let deadline = now + TOKEN_TIMEOUT;
                    *state = State::Pending { attempt, deadline };
                    out.push(Effect::RequestToken { attempt, input });
                }
                (None, _) => out.push(Effect::RequestAttention),
            }
            out
        }
        (cur, Event::TokenDone { attempt, token }) if cur.attempt() == Some(attempt) => {
            *state = State::Idle;
            Effects::two(Effect::DestroyToken { attempt }, activate_effect(token))
        }
        (cur, Event::TokenFailed { attempt }) if cur.attempt() == Some(attempt) => {
            *state = State::Idle;
            Effects::two(Effect::DestroyToken { attempt }, Effect::RequestAttention)
        }
        (State::Pending { attempt, deadline }, Event::Tick { now }) if now >= deadline => {
            *state = State::Idle;
            Effects::two(Effect::DestroyToken { attempt }, Effect::RequestAttention)
        }
        (State::Pending { attempt, .. }, Event::Cancel) => {
            *state = State::Idle;
            Effects::one(Effect::DestroyToken { attempt })
        }
        // Every `Activate` already matched above.
        (State::Idle, _)
        | (
            State::Pending { .. },
            Event::TokenDone { .. } | Event::TokenFailed { .. } | Event::Tick { .. },
        ) => Effects::none(),
    }
}

/// Activates with a non-empty `token`, else falls back to requesting user attention.
fn activate_effect(token: String) -> Effect {
    if token.is_empty() {
        Effect::RequestAttention
    } else {
        Effect::Activate { token }
    }
}

/// Result of flushing a newly committed `xdg_activation_token_v1` request without blocking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum StartFlush {
    /// Flushed to the socket (or temporarily `WouldBlock`, to retry on a later turn).
    Sent,
    /// Fatal protocol or socket error on the Wayland display connection.
    Fatal,
}

/// Wire seam for one non-blocking `xdg_activation_token_v1` request so protocol request order
/// (`get_activation_token`, `set_serial`, `set_surface`, optional `set_app_id`, `commit`,
/// non-blocking `flush_start`, and fatal-flush teardown) is verified on every host.
#[doc(hidden)] pub trait Wire {
    fn get_activation_token(&mut self);
    fn set_serial(&mut self, serial: u32);
    fn set_surface(&mut self);
    fn set_app_id(&mut self, app_id: &str);
    fn commit(&mut self);
    fn flush_start(&mut self) -> StartFlush;
    fn destroy_token(&mut self);
    fn drain_pending(&mut self);
    fn flush(&mut self);
}

/// Issues one `xdg_activation_token_v1` request in protocol order without blocking in a
/// roundtrip. Returns `true` when the request is in flight awaiting `done`, or `false` after
/// destroying the token proxy if the flush hit a fatal connection error.
#[doc(hidden)] pub fn begin_token_request(
    wire: &mut impl Wire,
    serial: Option<u32>,
    app_id: Option<&str>,
) -> bool {
    wire.get_activation_token();
    if let Some(serial) = serial {
        wire.set_serial(serial);
    }
    wire.set_surface();
    if let Some(app_id) = app_id.filter(|id| !id.is_empty()) {
        wire.set_app_id(app_id);
    }
    wire.commit();
    match wire.flush_start() {
        StartFlush::Sent => true,
        StartFlush::Fatal => {
            wire.drain_pending();
            wire.destroy_token();
            wire.drain_pending();
            wire.flush();
            false
        }
    }
}
