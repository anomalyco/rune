//! How far the compositor has got with the surface. Nothing can be drawn before its first
//! configure; the size it asks for and the buffer scale it prefers are each read once, by
//! `dispatch`, in whatever order they arrive. When `zwlr_layer_surface_v1.closed` arrives, the
//! surface sends a `wl_display.sync` roundtrip to distinguish an unplugged output (whose
//! `wl_registry.global_remove` arrives before the sync's `done`) from a compositor close on a
//! live output.

use super::scale::SurfaceScale;
use crate::machine::Effects;

/// Why a layer surface ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum CloseKind {
    /// The compositor closed the surface while its output stayed, or the display connection
    /// failed.
    Closed,
    /// The `wl_output` the surface belonged to was removed (`wl_registry.global_remove`).
    OutputGone,
}

/// What the compositor said about the surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Event {
    /// The compositor's size for the surface; 0 on a side means the size asked for.
    Configure { width: u32, height: u32 },
    /// The buffer scale it prefers (fractional when `wp_fractional_scale_v1` +
    /// `wp_viewporter` are active, otherwise whole integer).
    Scale(SurfaceScale),
    /// `zwlr_layer_surface_v1.closed` arrived; wait for `wl_display.sync` or
    /// `OutputRemoved` before deciding whether the output went.
    Closed,
    /// The `wl_display.sync` sent after `Closed` was answered (`wl_callback.done`).
    CloseSyncDone,
    /// `wl_registry.global_remove` removed the `wl_output` this surface belongs to.
    OutputRemoved,
    /// A fatal display connection error ended the surface immediately.
    ConnectionFailed,
}

/// Action the caller must perform on the Wayland connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Effect {
    /// Send a `wl_display.sync` callback to tell whether `global_remove` precedes its `done`.
    SendCloseSync,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum State {
    /// No configure yet, so there is no size to draw at. A preferred buffer scale may have
    /// arrived first; it is kept for the first read.
    Configuring { scale: Option<SurfaceScale> },
    /// Configured. `size` and `scale` are what the compositor said that `dispatch` hasn't
    /// read yet.
    Ready { size: Option<(u32, u32)>, scale: Option<SurfaceScale> },
    /// `zwlr_layer_surface_v1.closed` arrived; waiting for `CloseSyncDone` or
    /// `OutputRemoved`.
    Closing,
    /// Final: either the compositor closed the surface (or the display died), or its output
    /// went away.
    Ended(CloseKind),
}

impl Default for State {
    fn default() -> Self { State::Configuring { scale: None } }
}

/// Steps the surface readiness state machine on `event`.
#[doc(hidden)] pub fn step(state: &mut State, event: Event) -> Effects<Effect> {
    match (*state, event) {
        (State::Ended(_), _) => Effects::none(),
        (_, Event::OutputRemoved) => {
            *state = State::Ended(CloseKind::OutputGone);
            Effects::none()
        }
        (_, Event::ConnectionFailed) => {
            *state = State::Ended(CloseKind::Closed);
            Effects::none()
        }
        (State::Configuring { .. } | State::Ready { .. }, Event::Closed) => {
            *state = State::Closing;
            Effects::one(Effect::SendCloseSync)
        }
        (State::Closing, Event::CloseSyncDone) => {
            *state = State::Ended(CloseKind::Closed);
            Effects::none()
        }
        (State::Closing, Event::Closed | Event::Configure { .. } | Event::Scale(_))
        | (State::Configuring { .. } | State::Ready { .. }, Event::CloseSyncDone) => {
            Effects::none()
        }
        (State::Configuring { scale }, Event::Configure { width, height }) => {
            *state = State::Ready { size: Some((width, height)), scale };
            Effects::none()
        }
        (State::Ready { scale, .. }, Event::Configure { width, height }) => {
            *state = State::Ready { size: Some((width, height)), scale };
            Effects::none()
        }
        (State::Configuring { .. }, Event::Scale(scale)) => {
            *state = State::Configuring { scale: Some(scale) };
            Effects::none()
        }
        (State::Ready { size, .. }, Event::Scale(scale)) => {
            *state = State::Ready { size, scale: Some(scale) };
            Effects::none()
        }
    }
}

impl State {
    /// The compositor configured a size, or the surface has finished ending (not waiting on
    /// initial configure or a post-close sync).
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn configured(&self) -> bool {
        matches!(self, State::Ready { .. } | State::Ended(_))
    }

    /// The compositor has sent at least one `configure` and the surface is still open.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn is_ready(&self) -> bool {
        matches!(self, State::Ready { .. })
    }

    /// `zwlr_layer_surface_v1.closed` arrived and the surface is waiting for its sync answer
    /// or output removal.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn closing(&self) -> bool {
        matches!(self, State::Closing)
    }

    /// The surface has ended (closed by the compositor, display failure, or removed output).
    #[doc(hidden)] pub fn closed(&self) -> bool {
        matches!(self, State::Ended(_))
    }

    /// Why the surface ended, once it has reached `State::Ended`.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn close_kind(&self) -> Option<CloseKind> {
        match *self {
            State::Ended(kind) => Some(kind),
            State::Configuring { .. } | State::Ready { .. } | State::Closing => None,
        }
    }

    /// The size the compositor asked for that `dispatch` hasn't read yet.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn size(&self) -> Option<(u32, u32)> {
        match self {
            State::Ready { size, .. } => *size,
            State::Configuring { .. } | State::Closing | State::Ended(_) => None,
        }
    }

    /// Takes the newest size reported since the last read; readiness doesn't depend on it.
    #[doc(hidden)] pub fn take_size(&mut self) -> Option<(u32, u32)> {
        match self {
            State::Ready { size, .. } => size.take(),
            State::Configuring { .. } | State::Closing | State::Ended(_) => None,
        }
    }

    /// Takes the newest buffer scale reported since the last read.
    #[doc(hidden)] pub fn take_scale(&mut self) -> Option<SurfaceScale> {
        match self {
            State::Configuring { scale } | State::Ready { scale, .. } => scale.take(),
            State::Closing | State::Ended(_) => None,
        }
    }
}
