//! Wayland `zwp_idle_inhibitor_v1` lifecycle state machine for a layer surface.
//!
//! Guarantees that a surface holds at most one inhibitor at a time, creates none without an
//! advertised manager or after the surface has ended, keeps an existing inhibitor across manager
//! withdrawal until released or ended, and destroys every created inhibitor at most once.

use crate::machine::Effects;

/// Lifecycle state of a single layer surface's `zwp_idle_inhibitor_v1`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum State {
    /// The surface is live and holds no inhibitor.
    #[default]
    Idle,
    /// The surface is live and holds one `zwp_idle_inhibitor_v1`.
    Inhibiting,
    /// The surface is closing, closed, lost its output, failed its connection, or dropping.
    /// No inhibitor is held and none will be created.
    Ended,
}

impl State {
    /// True while the surface holds a live `zwp_idle_inhibitor_v1`.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn is_inhibiting(self) -> bool {
        matches!(self, Self::Inhibiting)
    }

    /// True once the surface has ended and may no longer create an inhibitor.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn is_ended(self) -> bool {
        matches!(self, Self::Ended)
    }
}

/// Input to the per-surface idle-inhibit state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Event {
    /// Caller asked to inhibit idle (`inhibit = true`) or stop inhibiting (`inhibit = false`).
    /// `manager_available` is whether the compositor currently advertises
    /// `zwp_idle_inhibit_manager_v1`.
    Set { inhibit: bool, manager_available: bool },
    /// Surface is closing, closed, lost its output, failed its connection, or dropping.
    End,
}

/// Protocol request to perform on the Wayland queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Effect {
    /// Call `zwp_idle_inhibit_manager_v1.create_inhibitor(surface)`.
    Create,
    /// Call `zwp_idle_inhibitor_v1.destroy()` on the held inhibitor.
    Destroy,
}

/// Advances `state` on `event` and returns the protocol effect to send, if any.
#[doc(hidden)] pub fn step(state: &mut State, event: Event) -> Effects<Effect> {
    match (*state, event) {
        (State::Idle, Event::Set { inhibit: true, manager_available: true }) => {
            *state = State::Inhibiting;
            Effects::one(Effect::Create)
        }
        (State::Idle, Event::Set { .. }) => Effects::none(),
        (State::Inhibiting, Event::Set { inhibit: false, .. }) => {
            *state = State::Idle;
            Effects::one(Effect::Destroy)
        }
        (State::Inhibiting, Event::Set { inhibit: true, .. }) => Effects::none(),
        (State::Idle, Event::End) => {
            *state = State::Ended;
            Effects::none()
        }
        (State::Inhibiting, Event::End) => {
            *state = State::Ended;
            Effects::one(Effect::Destroy)
        }
        (State::Ended, _) => Effects::none(),
    }
}
