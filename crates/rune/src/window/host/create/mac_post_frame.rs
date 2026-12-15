//! Deferred post-flush Turn-0 chores for a macOS window.
//!
//! Right after `first_frame_after_create` flushes Frame 0 to Core Animation, running
//! `DisplayLink::new`, Window-menu listing, `menus.drain()`, and deferred accessibility adapter
//! creation synchronously would hold the main thread before returning to `[NSApp run]`.
//! [`MacPostFrameChores`] defers those chores to the very first `Host::about_to_wait_in_turn`
//! (reconciling live window visibility via `self.life.shown()`) so `CFRunLoop` catches the first
//! vblank promptly without losing menus, pacing, or accessibility. Lightweight drag-and-drop
//! registration (`drop::install`, < 0.1 ms) remains synchronous after flush so early drags are
//! never missed, and `Windows::resume_hosts` still calls `native_menu::bar_ready()` at the end of
//! `Resumed` (after Frame 0 flushes, also covering windowless launches).

use crate::machine::Effects;

/// Explicit state machine tracking post-flush Turn-0 setup chores for a macOS window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::window) enum MacPostFrameChores {
    /// No post-flush chores are owed (initial state, already completed, or cancelled).
    #[default]
    Done,
    /// Post-flush chores are owed on the very first `Host::about_to_wait_in_turn`.
    Pending,
}

/// Events driving [`MacPostFrameChores`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) enum MacPostFrameEvent {
    /// `first_frame_after_create` finished Frame 0 flush and armed post-frame chores.
    Schedule,
    /// `Host::about_to_wait_in_turn` reached its post-frame chore turn.
    AboutToWait,
    /// The window closed or finished before `AboutToWait` ran; drop any owed chores.
    Cancel,
}

/// Side effects emitted by [`step_mac_post_frame_chores`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) enum MacPostFrameEffect {
    /// Run `native_menu::bar_ready` + live-visible `list_window`, `menus.drain()`,
    /// `DisplayLink::new`, and deferred accessibility adapter installation.
    RunChores,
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
        (_, E::Schedule) => {
            *state = S::Pending;
            Effects::none()
        }
        (S::Pending, E::AboutToWait) => {
            *state = S::Done;
            Effects::one(F::RunChores)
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
