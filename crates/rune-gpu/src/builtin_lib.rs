//! Explicit lifecycle state machine for the lazily loaded precompiled `builtin_native.metallib`.
//!
//! Keeps `MTLLibrary` load, concurrent-load deduplication, generation-guarded in-flight load
//! invalidation, permanent failure/disable latching, and rest-time release (`Loaded -> Cold`) in
//! one pure transition function so callers always perform Metal FFI and ObjC drops outside locks.

#![cfg_attr(not(test), allow(dead_code))]
/// Lifecycle phase for a device's cached precompiled builtin shader library.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BuiltinLibPhase<L> {
    /// Not currently loaded (initial state, or released via `drop_builtin_shader_library`).
    Cold,
    /// Loaded and resident for precompiled function lookup.
    Loaded(L),
    /// Permanently failed or disabled on this device (avoids repeated failing loads).
    Failed,
}

/// Generation-guarded state for a device's cached precompiled builtin shader library.
///
/// Every `Release` or `Disable` bumps `generation` so a slow off-lock load started at an earlier
/// generation cannot overwrite `Cold` or `Failed` with a stale `Loaded` library.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct BuiltinLibState<L> {
    phase: BuiltinLibPhase<L>,
    generation: u64,
}

impl<L> Default for BuiltinLibState<L> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl<L> BuiltinLibState<L> {
    #[inline]
    pub(crate) const fn new() -> Self {
        Self::with_generation(0)
    }

    #[inline]
    pub(crate) const fn with_generation(generation: u64) -> Self {
        Self {
            phase: BuiltinLibPhase::Cold,
            generation,
        }
    }

    #[inline]
    pub(crate) const fn failed_with_generation(generation: u64) -> Self {
        Self {
            phase: BuiltinLibPhase::Failed,
            generation,
        }
    }

    #[inline]
    pub(crate) fn phase(&self) -> &BuiltinLibPhase<L> {
        &self.phase
    }

    #[inline]
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }
}

/// Events driving [`BuiltinLibState`].
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BuiltinLibEvent<L> {
    /// An off-lock load started at `load_gen` completed with `Some(library)` or `None`.
    LoadFinished { load_gen: u64, loaded: Option<L> },
    /// Idle rest/park requested releasing any cached library (`Loaded -> Cold`) and invalidating
    /// any in-flight load started before this release.
    Release,
    /// Device permanently disabled precompiled builtins (`* -> Failed`), releasing any cached
    /// library and invalidating any in-flight load.
    Disable,
}

/// Effects returned by [`step`] for the caller to run after releasing the mutex.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct BuiltinLibOutcome<L> {
    /// Library handle to use for the current lookup, if available.
    pub(crate) library: Option<L>,
    /// Displaced, stale, redundant, or released library handle to drop outside the mutex
    /// (inside an autoreleasepool on Apple Metal).
    pub(crate) drop_outside_lock: Option<L>,
}

/// Pure transition function for [`BuiltinLibState`].
pub(crate) fn step<L: Clone>(
    state: &mut BuiltinLibState<L>,
    event: BuiltinLibEvent<L>,
) -> BuiltinLibOutcome<L> {
    match event {
        BuiltinLibEvent::LoadFinished { load_gen, loaded } if load_gen != state.generation => {
            let library = match &state.phase {
                BuiltinLibPhase::Loaded(existing) => Some(existing.clone()),
                BuiltinLibPhase::Cold | BuiltinLibPhase::Failed => None,
            };
            BuiltinLibOutcome {
                library,
                drop_outside_lock: loaded,
            }
        }
        BuiltinLibEvent::LoadFinished {
            loaded: Some(loaded),
            ..
        } => match &state.phase {
            BuiltinLibPhase::Cold => {
                state.phase = BuiltinLibPhase::Loaded(loaded.clone());
                BuiltinLibOutcome {
                    library: Some(loaded),
                    drop_outside_lock: None,
                }
            }
            BuiltinLibPhase::Loaded(existing) => BuiltinLibOutcome {
                library: Some(existing.clone()),
                drop_outside_lock: Some(loaded),
            },
            BuiltinLibPhase::Failed => BuiltinLibOutcome {
                library: None,
                drop_outside_lock: Some(loaded),
            },
        },
        BuiltinLibEvent::LoadFinished { loaded: None, .. } => match &state.phase {
            BuiltinLibPhase::Cold => {
                state.phase = BuiltinLibPhase::Failed;
                BuiltinLibOutcome {
                    library: None,
                    drop_outside_lock: None,
                }
            }
            BuiltinLibPhase::Loaded(existing) => BuiltinLibOutcome {
                library: Some(existing.clone()),
                drop_outside_lock: None,
            },
            BuiltinLibPhase::Failed => BuiltinLibOutcome {
                library: None,
                drop_outside_lock: None,
            },
        },
        BuiltinLibEvent::Release => {
            state.generation = state.generation.wrapping_add(1);
            match &state.phase {
                BuiltinLibPhase::Loaded(_) => {
                    let BuiltinLibPhase::Loaded(old) =
                        std::mem::replace(&mut state.phase, BuiltinLibPhase::Cold)
                    else {
                        unreachable!();
                    };
                    BuiltinLibOutcome {
                        library: None,
                        drop_outside_lock: Some(old),
                    }
                }
                BuiltinLibPhase::Cold | BuiltinLibPhase::Failed => BuiltinLibOutcome {
                    library: None,
                    drop_outside_lock: None,
                },
            }
        }
        BuiltinLibEvent::Disable => {
            state.generation = state.generation.wrapping_add(1);
            let old = match std::mem::replace(&mut state.phase, BuiltinLibPhase::Failed) {
                BuiltinLibPhase::Loaded(old) => Some(old),
                BuiltinLibPhase::Cold | BuiltinLibPhase::Failed => None,
            };
            BuiltinLibOutcome {
                library: None,
                drop_outside_lock: old,
            }
        }
    }
}

/// Per-device cached precompiled Metal libraries: slot `0` is the core `builtin_native*.metallib`,
/// and slots `1..` correspond 1-to-1 to crate-local libraries registered via
/// [`crate::register_builtin_metal_library`].
///
/// Extra slots are created lazily on first lookup so core-only apps allocate zero `Vec` capacity.
/// `base_generation` advances on every `release_all` and `disable_all` so an in-flight load for a
/// previously unallocated slot cannot install a stale handle after a rest/park release.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct BuiltinLibSet<L> {
    core: BuiltinLibState<L>,
    extras: Vec<BuiltinLibState<L>>,
    base_generation: u64,
    disabled: bool,
}

impl<L> Default for BuiltinLibSet<L> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl<L> BuiltinLibSet<L> {
    #[inline]
    pub(crate) const fn new() -> Self {
        Self {
            core: BuiltinLibState::new(),
            extras: Vec::new(),
            base_generation: 0,
            disabled: false,
        }
    }

    #[inline]
    pub(crate) fn is_disabled(&self) -> bool {
        self.disabled
    }

    #[inline]
    pub(crate) fn base_generation(&self) -> u64 {
        self.base_generation
    }

    #[inline]
    pub(crate) fn slot(&self, slot: usize) -> Option<&BuiltinLibState<L>> {
        if slot == 0 {
            Some(&self.core)
        } else {
            self.extras.get(slot - 1)
        }
    }

    pub(crate) fn slot_mut(&mut self, slot: usize) -> &mut BuiltinLibState<L> {
        if slot == 0 {
            return &mut self.core;
        }
        let idx = slot - 1;
        if self.extras.len() <= idx {
            let gen_now = self.base_generation;
            let disabled = self.disabled;
            self.extras.resize_with(idx + 1, || {
                if disabled {
                    BuiltinLibState::failed_with_generation(gen_now)
                } else {
                    BuiltinLibState::with_generation(gen_now)
                }
            });
        }
        &mut self.extras[idx]
    }

    pub(crate) fn release_all(&mut self) -> Vec<L>
    where
        L: Clone,
    {
        self.base_generation = self.base_generation.wrapping_add(1);
        let mut dropped = Vec::new();
        if let Some(old) = step(&mut self.core, BuiltinLibEvent::Release).drop_outside_lock {
            dropped.push(old);
        }
        for extra in &mut self.extras {
            if let Some(old) = step(extra, BuiltinLibEvent::Release).drop_outside_lock {
                dropped.push(old);
            }
        }
        dropped
    }

    pub(crate) fn disable_all(&mut self) -> Vec<L>
    where
        L: Clone,
    {
        self.disabled = true;
        self.base_generation = self.base_generation.wrapping_add(1);
        let mut dropped = Vec::new();
        if let Some(old) = step(&mut self.core, BuiltinLibEvent::Disable).drop_outside_lock {
            dropped.push(old);
        }
        for extra in &mut self.extras {
            if let Some(old) = step(extra, BuiltinLibEvent::Disable).drop_outside_lock {
                dropped.push(old);
            }
        }
        dropped
    }
}

#[cfg(test)]
#[path = "builtin_lib_tests.rs"]
mod tests;
