//! Deferred post-flush Turn-0 chores for a macOS window.
//!
//! Right after `first_frame_after_create` flushes Frame 0 to Core Animation, running
//! `native_menu::bar_ready`, `menus.drain()`, `DisplayLink::new`, deferred accessibility adapter
//! creation, and drag-and-drop registration synchronously would hold the main thread for several
//! milliseconds before returning to `[NSApp run]`. [`MacPostFrameChores`] defers those chores to
//! the very first `Host::about_to_wait_in_turn` so `CFRunLoop` catches the first vblank promptly
//! without losing menus, pacing, accessibility, or drop support.

use crate::machine::Effects;

/// Explicit state machine tracking post-flush Turn-0 setup chores for a macOS window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::window) enum MacPostFrameChores {
    /// No post-flush chores are owed (initial state, already completed, or cancelled).
    #[default]
    Done,
    /// Post-flush chores are owed on the very first `Host::about_to_wait_in_turn`.
    Pending {
        /// Whether the created window opened visible (and should be listed in the Window menu).
        visible: bool,
    },
}

/// Events driving [`MacPostFrameChores`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) enum MacPostFrameEvent {
    /// `first_frame_after_create` finished Frame 0 flush and armed post-frame chores.
    Schedule { visible: bool },
    /// `Host::about_to_wait_in_turn` reached its post-frame chore turn.
    AboutToWait,
    /// The window closed or finished before `AboutToWait` ran; drop any owed chores.
    Cancel,
}

/// Side effects emitted by [`step_mac_post_frame_chores`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) enum MacPostFrameEffect {
    /// Run `native_menu::bar_ready` + `list_window` (when `visible`), `menus.drain()`,
    /// `DisplayLink::new`, and `finish_macos_post_frame_setup` (`a11y_adapter` + `drop::install`).
    RunChores { visible: bool },
}

/// Advances [`MacPostFrameChores`] on `event` and returns any side effects for the caller to run.
pub(in crate::window) fn step_mac_post_frame_chores(
    state: &mut MacPostFrameChores,
    event: MacPostFrameEvent,
) -> Effects<MacPostFrameEffect> {
    use MacPostFrameChores as S;
    use MacPostFrameEffect as F;
    use MacPostFrameEvent as E;
    match (*state, event) {
        (_, E::Schedule { visible }) => {
            *state = S::Pending { visible };
            Effects::none()
        }
        (S::Pending { visible }, E::AboutToWait) => {
            *state = S::Done;
            Effects::one(F::RunChores { visible })
        }
        (S::Done, E::AboutToWait) => Effects::none(),
        (_, E::Cancel) => {
            *state = S::Done;
            Effects::none()
        }
    }
}

#[cfg(test)]
#[path = "mac_post_frame_tests.rs"]
mod tests;
