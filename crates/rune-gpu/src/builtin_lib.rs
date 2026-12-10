//! Explicit lifecycle state machine for the lazily loaded precompiled `builtin_native.metallib`.
//!
//! Keeps `MTLLibrary` load, concurrent-load deduplication, permanent failure latching, and
//! shader-trim release (`Loaded -> Cold`) in one pure transition function so callers always
//! perform Metal FFI and ObjC object drops outside the mutex.

/// Lifecycle state for a device's cached precompiled builtin shader library.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BuiltinLibState<L> {
    /// Not currently loaded (initial state, or released via `drop_builtin_shader_library`).
    Cold,
    /// Loaded and resident for precompiled function lookup.
    Loaded(L),
    /// Permanently failed to load on this device (avoids repeated failing loads).
    Failed,
}

impl<L> Default for BuiltinLibState<L> {
    #[inline]
    fn default() -> Self {
        Self::Cold
    }
}

/// Events driving [`BuiltinLibState`].
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BuiltinLibEvent<L> {
    /// An off-lock load completed with `Some(library)` on success or `None` on failure.
    LoadFinished(Option<L>),
    /// Trim or device disable requested releasing any cached library (`Loaded -> Cold`).
    Release,
}

/// Effects returned by [`step`] for the caller to run after releasing the mutex.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct BuiltinLibOutcome<L> {
    /// Library handle to use for the current lookup, if available.
    pub(crate) library: Option<L>,
    /// Displaced, redundant, or released library handle to drop outside the mutex
    /// (inside an autoreleasepool on Apple Metal).
    pub(crate) drop_outside_lock: Option<L>,
}

/// Pure transition function for [`BuiltinLibState`].
pub(crate) fn step<L: Clone>(
    state: &mut BuiltinLibState<L>,
    event: BuiltinLibEvent<L>,
) -> BuiltinLibOutcome<L> {
    match event {
        BuiltinLibEvent::LoadFinished(Some(loaded)) => match state {
            BuiltinLibState::Cold => {
                *state = BuiltinLibState::Loaded(loaded.clone());
                BuiltinLibOutcome { library: Some(loaded), drop_outside_lock: None }
            }
            BuiltinLibState::Loaded(existing) => {
                BuiltinLibOutcome { library: Some(existing.clone()), drop_outside_lock: Some(loaded) }
            }
            BuiltinLibState::Failed => {
                BuiltinLibOutcome { library: None, drop_outside_lock: Some(loaded) }
            }
        },
        BuiltinLibEvent::LoadFinished(None) => match state {
            BuiltinLibState::Cold => {
                *state = BuiltinLibState::Failed;
                BuiltinLibOutcome { library: None, drop_outside_lock: None }
            }
            BuiltinLibState::Loaded(existing) => {
                BuiltinLibOutcome { library: Some(existing.clone()), drop_outside_lock: None }
            }
            BuiltinLibState::Failed => {
                BuiltinLibOutcome { library: None, drop_outside_lock: None }
            }
        },
        BuiltinLibEvent::Release => match state {
            BuiltinLibState::Loaded(_) => {
                let BuiltinLibState::Loaded(old) =
                    std::mem::replace(state, BuiltinLibState::Cold)
                else {
                    unreachable!();
                };
                BuiltinLibOutcome { library: None, drop_outside_lock: Some(old) }
            }
            BuiltinLibState::Cold | BuiltinLibState::Failed => {
                BuiltinLibOutcome { library: None, drop_outside_lock: None }
            }
        },
    }
}

#[cfg(test)]
#[path = "builtin_lib_tests.rs"]
mod tests;
