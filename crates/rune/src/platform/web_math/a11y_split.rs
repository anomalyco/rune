//! Pure state machine governing lazy loading of the browser `rune-a11y-mirror` split chunk.
#![forbid(unsafe_code)]

use crate::machine::Effects;

/// Logical WebAssembly chunk name emitted into `.rune_split_points` for the web a11y DOM mirror.
pub(crate) const CHUNK_NAME: &str = "rune-a11y-mirror";

/// Lifecycle state of the shared `rune-a11y-mirror` split chunk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum State {
    /// No load has started yet.
    #[default]
    Idle,
    /// A chunk fetch/instantiation is currently in flight.
    Loading,
    /// The chunk is loaded and `register_mirror_hooks` has populated the `HookSlot`.
    Ready,
    /// The most recent load failed; `retryable` marks transient failures that consumer demand may
    /// retry.
    Failed { retryable: bool },
}

/// Input events fed into [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    /// A bridge wants the mirror chunk loaded; `retry` is `true` for explicit consumer demand.
    Request { retry: bool },
    /// The in-flight chunk load succeeded and registered the mirror hooks.
    Loaded,
    /// The in-flight chunk load failed.
    Failed { retryable: bool },
    /// Browser shell shutdown or fatal panic teardown.
    Shutdown,
}

/// Side effects requested by [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    /// Record the requesting bridge so it flushes once the chunk finishes loading.
    EnqueueWaiter,
    /// Spawn the single in-flight async chunk load.
    StartLoad,
    /// Drain recorded waiters and flush any pending mirror updates.
    FlushWaiters,
    /// Drop recorded waiters without flushing.
    ClearWaiters,
}

/// Advances the `rune-a11y-mirror` chunk loader state machine.
pub(crate) fn step(state: &mut State, event: Event) -> Effects<Effect> {
    match (*state, event) {
        (State::Idle, Event::Request { .. }) => {
            *state = State::Loading;
            Effects::two(Effect::EnqueueWaiter, Effect::StartLoad)
        }
        (State::Loading, Event::Request { .. }) => Effects::one(Effect::EnqueueWaiter),
        (State::Ready, Event::Request { .. }) => Effects::none(),
        (State::Failed { retryable: true }, Event::Request { retry: true }) => {
            *state = State::Loading;
            Effects::two(Effect::EnqueueWaiter, Effect::StartLoad)
        }
        (State::Failed { .. }, Event::Request { .. }) => Effects::none(),
        (State::Loading, Event::Loaded) => {
            *state = State::Ready;
            Effects::one(Effect::FlushWaiters)
        }
        (_, Event::Loaded) => {
            *state = State::Ready;
            Effects::one(Effect::ClearWaiters)
        }
        (State::Loading, Event::Failed { retryable }) => {
            *state = State::Failed { retryable };
            Effects::one(Effect::ClearWaiters)
        }
        (_, Event::Failed { .. }) => Effects::none(),
        (State::Ready, Event::Shutdown) => Effects::one(Effect::ClearWaiters),
        (_, Event::Shutdown) => {
            *state = State::Idle;
            Effects::one(Effect::ClearWaiters)
        }
    }
}

/// Whether a deferred mirror flush (while the hook slot is still empty) should start loading the
/// `rune-a11y-mirror` chunk immediately instead of waiting for `runepresent`.
#[inline]
pub(crate) const fn should_request_on_deferred_flush(
    presented: bool,
    demanded: bool,
    document: bool,
) -> bool {
    presented || demanded || document
}

#[cfg(test)]
#[path = "a11y_split_tests.rs"]
mod tests;
