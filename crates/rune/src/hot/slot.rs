//! Type-safe schema-checked view/handler table slot (`HotViewSlot`) for `cdylib` hot reload.
//!
//! - Same 64-bit `schema_hash`: swaps the view/handler table atomically in-place (`0 ms` state
//!   migration, keeping window, GPU device, scroll offsets, and springs alive) and calls
//!   [`Hub::patched`] to invalidate memos and wake the window.
//! - Changed `schema_hash`: runs `dev_state` `save -> init -> restore` in-memory without tearing
//!   down the window or GPU device, then calls [`Hub::patched`].

use crate::app::dev_state::DevState;

use super::Hub;
use super::library::{HotLibrary, HotLibraryError, KEEP_GENERATIONS, take_staged_cdylib};

/// View and lifecycle hook table exported by a hot-reloadable `cdylib` generation.
pub struct HotViewTable<S> {
    /// 64-bit hash of the app's state schema `S`. Matching hashes swap in-place with zero state
    /// migration; changed hashes trigger `dev_state` save/restore in-memory.
    pub schema_hash: u64,
    /// Monotonic reload generation counter.
    pub generation: u64,
    /// Root view builder.
    pub view: fn(&S, &mut crate::Cx<S>) -> crate::El,
    /// Optional per-frame poll hook.
    pub poll: Option<fn(&mut S, &mut crate::Tx)>,
    /// Optional keyboard event hook.
    pub on_key: Option<fn(&mut S, crate::KeyEvent, &mut crate::Tx) -> bool>,
    /// Optional state initializer invoked before `dev_state` restore when `schema_hash` changes.
    pub init: Option<fn() -> S>,
}

impl<S> Clone for HotViewTable<S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S> Copy for HotViewTable<S> {}

impl<S> HotViewTable<S> {
    /// Creates a new view table with the given schema hash, generation, and root `view` function.
    pub const fn new(
        schema_hash: u64,
        generation: u64,
        view: fn(&S, &mut crate::Cx<S>) -> crate::El,
    ) -> Self {
        Self {
            schema_hash,
            generation,
            view,
            poll: None,
            on_key: None,
            init: None,
        }
    }

    pub const fn with_poll(mut self, poll: fn(&mut S, &mut crate::Tx)) -> Self {
        self.poll = Some(poll);
        self
    }

    pub const fn with_on_key(
        mut self,
        on_key: fn(&mut S, crate::KeyEvent, &mut crate::Tx) -> bool,
    ) -> Self {
        self.on_key = Some(on_key);
        self
    }

    pub const fn with_init(mut self, init: fn() -> S) -> Self {
        self.init = Some(init);
        self
    }
}

/// Result of swapping a new [`HotViewTable`] into a [`HotViewSlot`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotSwapOutcome {
    /// `schema_hash` matched: swapped the view/handler table atomically in-place (`0 ms` state
    /// migration) and triggered [`Hub::patched`] to invalidate memos and redraw.
    InPlace { generation: u64, schema_hash: u64 },
    /// `schema_hash` changed: ran `dev_state` save -> swap/init -> restore in-memory without
    /// tearing down the window or GPU device, then triggered [`Hub::patched`].
    MigratedState {
        generation: u64,
        previous_schema: u64,
        new_schema: u64,
        saved_bytes: usize,
    },
    /// `schema_hash` changed, but no `dev_state` hooks were attached; swapped table (running
    /// `init` if present) and triggered [`Hub::patched`].
    SchemaChangedNoMigration {
        generation: u64,
        previous_schema: u64,
        new_schema: u64,
    },
}

/// Type-safe hot-reload slot holding the active [`HotViewTable`], its backing [`HotLibrary`]
/// generation, optional `dev_state` migration hooks, and the [`Hub`] to wake on swap.
pub struct HotViewSlot<S> {
    table: HotViewTable<S>,
    active_library: Option<HotLibrary>,
    retained_libraries: Vec<HotLibrary>,
    dev_state: Option<DevState<S>>,
    hub: &'static Hub,
}

impl<S> HotViewSlot<S> {
    /// Creates a slot wired to the process-wide hot-reload [`Hub`].
    pub fn new(initial: HotViewTable<S>) -> Self {
        Self::with_hub(initial, super::hub())
    }

    /// Creates a slot wired to an explicit [`Hub`] (used by tests to isolate wake notifications).
    pub(crate) fn with_hub(initial: HotViewTable<S>, hub: &'static Hub) -> Self {
        Self {
            table: initial,
            active_library: None,
            retained_libraries: Vec::new(),
            dev_state: None,
            hub,
        }
    }

    /// Attaches in-memory `dev_state` save/restore callbacks used when a reloaded library changes
    /// its `schema_hash`.
    pub fn with_dev_state(
        mut self,
        save: impl Fn(&S) -> Vec<u8> + 'static,
        restore: impl Fn(&mut S, Vec<u8>) + 'static,
    ) -> Self {
        self.dev_state = Some(DevState::new(save, restore));
        self
    }

    pub fn schema_hash(&self) -> u64 {
        self.table.schema_hash
    }

    pub fn generation(&self) -> u64 {
        self.table.generation
    }

    pub fn table(&self) -> &HotViewTable<S> {
        &self.table
    }

    pub fn view(&self, state: &S, cx: &mut crate::Cx<S>) -> crate::El {
        (self.table.view)(state, cx)
    }

    pub fn poll(&self, state: &mut S, tx: &mut crate::Tx) {
        if let Some(poll) = self.table.poll {
            poll(state, tx);
        }
    }

    pub fn on_key(&self, state: &mut S, event: crate::KeyEvent, tx: &mut crate::Tx) -> bool {
        self.table
            .on_key
            .is_some_and(|on_key| on_key(state, event, tx))
    }

    fn rotate_library(&mut self, next: Option<HotLibrary>) {
        if let Some(lib) = next {
            if let Some(previous) = self.active_library.replace(lib) {
                self.retained_libraries.push(previous);
                while self.retained_libraries.len() > KEEP_GENERATIONS {
                    self.retained_libraries.remove(0);
                }
            }
        }
    }

    /// Swaps in `next` using the slot's attached `dev_state` hooks (if any).
    pub fn swap(
        &mut self,
        next: HotViewTable<S>,
        library: Option<HotLibrary>,
        state: &mut S,
    ) -> HotSwapOutcome {
        let dev_state = self.dev_state.take();
        let outcome = self.swap_with_dev_state(next, library, state, dev_state.as_ref());
        self.dev_state = dev_state;
        outcome
    }

    /// Swaps in `next` with explicit `dev_state` migration hooks:
    /// - Matching `schema_hash`: swaps in-place (`0 ms` migration) and calls `hub.patched()`.
    /// - Changed `schema_hash`: runs `dev_state` save -> swap/init -> restore in-memory and calls
    ///   `hub.patched()` without tearing down the window or GPU device.
    pub(crate) fn swap_with_dev_state(
        &mut self,
        next: HotViewTable<S>,
        library: Option<HotLibrary>,
        state: &mut S,
        dev_state: Option<&DevState<S>>,
    ) -> HotSwapOutcome {
        let previous_schema = self.table.schema_hash;
        let generation = next.generation;
        let new_schema = next.schema_hash;

        let outcome = if new_schema == previous_schema {
            self.table = next;
            self.rotate_library(library);
            HotSwapOutcome::InPlace {
                generation,
                schema_hash: new_schema,
            }
        } else if let Some(ds) = dev_state {
            let init = next.init;
            self.table = next;
            self.rotate_library(library);
            let saved_bytes = ds.migrate_in_memory(state, |s| {
                if let Some(init_fn) = init {
                    *s = init_fn();
                }
            });
            HotSwapOutcome::MigratedState {
                generation,
                previous_schema,
                new_schema,
                saved_bytes,
            }
        } else {
            let init = next.init;
            self.table = next;
            self.rotate_library(library);
            if let Some(init_fn) = init {
                *state = init_fn();
            }
            HotSwapOutcome::SchemaChangedNoMigration {
                generation,
                previous_schema,
                new_schema,
            }
        };

        self.hub.patched();
        outcome
    }

    /// Loads `entry_symbol` (`fn() -> HotViewTable<S>`) from `library` and swaps it into `self`.
    ///
    /// # Safety
    /// The `cdylib` must export `entry_symbol` with signature `fn() -> HotViewTable<S>` compiled
    /// against the same `rune` ABI and toolchain as the host binary.
    #[allow(unsafe_code)]
    pub unsafe fn reload_library(
        &mut self,
        library: HotLibrary,
        entry_symbol: &str,
        state: &mut S,
    ) -> Result<HotSwapOutcome, HotLibraryError> {
        // SAFETY: caller upholds `entry_symbol` matches `fn() -> HotViewTable<S>` ABI.
        let entry: fn() -> HotViewTable<S> = unsafe { library.symbol(entry_symbol)? };
        let next = entry();
        Ok(self.swap(next, Some(library), state))
    }

    /// Polls for a newly staged `cdylib` announced by `rune dev --mode cdylib`, loads it, and
    /// swaps it into `self`. Returns `None` when no newer generation is pending.
    ///
    /// # Safety
    /// Same ABI invariant as [`HotViewSlot::reload_library`].
    #[allow(unsafe_code)]
    pub unsafe fn poll_staged(
        &mut self,
        entry_symbol: &str,
        state: &mut S,
    ) -> Option<Result<HotSwapOutcome, HotLibraryError>> {
        let staged = take_staged_cdylib()?;
        if staged.generation <= self.table.generation {
            return None;
        }
        let lib = match HotLibrary::load_direct(&staged.path, staged.generation) {
            Ok(lib) => lib,
            Err(err) => return Some(Err(err)),
        };
        // SAFETY: forwarded from caller's `poll_staged` contract.
        Some(unsafe { self.reload_library(lib, entry_symbol, state) })
    }
}