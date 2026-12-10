//! Explicit lifecycle state machine for the lazily spawned `"rune-metal-pace"` completion thread.
//!
//! Coordinates lazy thread spawning, 15-second idle exit (`Running -> Stopped`), and device-drop
//! shutdown (`Close`) without encoding liveness in loose booleans or `Option`s.

/// Lifecycle state of the per-device off-thread Metal pace waiter thread.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PaceThreadState<W> {
    /// No pace waiter thread is running; the next `arm_pace_wake` spawns one lazily.
    Stopped,
    /// A live pace waiter thread is serving `W`.
    Running(W),
}

impl<W> Default for PaceThreadState<W> {
    #[inline]
    fn default() -> Self {
        Self::Stopped
    }
}

impl<W> PaceThreadState<W> {
    /// Borrows the active waiter when a pace thread is running.
    #[inline]
    pub(crate) fn running(&self) -> Option<&W> {
        match self {
            Self::Stopped => None,
            Self::Running(waiter) => Some(waiter),
        }
    }

    /// Returns `true` when running and `pred` matches the active waiter.
    #[inline]
    pub(crate) fn is_running_with(&self, pred: impl FnOnce(&W) -> bool) -> bool {
        match self {
            Self::Stopped => false,
            Self::Running(waiter) => pred(waiter),
        }
    }
}

/// Events driving [`PaceThreadState`].
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PaceThreadEvent<W> {
    /// A new pace waiter thread was spawned for `W`.
    Spawned(W),
    /// The active pace waiter remained empty past its idle timeout and is exiting.
    IdleTimeout,
    /// The owning device is shutting down and closing any active waiter thread.
    Close,
}

/// Pure transition function for [`PaceThreadState`]. Returns any displaced or closed waiter
/// handle for the caller to close outside `Shared::state`.
pub(crate) fn step<W>(state: &mut PaceThreadState<W>, event: PaceThreadEvent<W>) -> Option<W> {
    match event {
        PaceThreadEvent::Spawned(waiter) => {
            match std::mem::replace(state, PaceThreadState::Running(waiter)) {
                PaceThreadState::Running(old) => Some(old),
                PaceThreadState::Stopped => None,
            }
        }
        PaceThreadEvent::IdleTimeout => match std::mem::replace(state, PaceThreadState::Stopped) {
            PaceThreadState::Running(old) => Some(old),
            PaceThreadState::Stopped => None,
        },
        PaceThreadEvent::Close => match std::mem::replace(state, PaceThreadState::Stopped) {
            PaceThreadState::Running(old) => Some(old),
            PaceThreadState::Stopped => None,
        },
    }
}

#[cfg(test)]
#[path = "pace_state_tests.rs"]
mod tests;
