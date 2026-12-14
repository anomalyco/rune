#![cfg(all(feature = "hot", not(target_arch = "wasm32")))]
//! Versioned `#[repr(C)]` ABI-checked and panic-contained view/handler slot (`HotViewSlot`) for
//! `cdylib` hot reload.
//!
//! Safety invariants:
//! - Before resolving or invoking any Rust-ABI view/handler entry point, `HotViewSlot` reads and
//!   validates an `extern "C"` `#[repr(C)]` [`HotAbiDescriptor`] (`abi_version`, `rustc_abi_hash`,
//!   `schema_hash`).
//! - When `schema_hash` changes (incompatible `S` layout), `HotViewSlot` NEVER attempts to
//!   construct a new `S'` into the host's `S`; it returns [`ReloadOutcome::RestartRequired`] so
//!   the host persists `DevState` and restarts cleanly.
//! - Swaps and callback invocations are wrapped in `std::panic::catch_unwind`; replacement tables
//!   are committed strictly AFTER validation and entry execution succeed.
//! - Every loaded [`HotLibrary`] is pinned for the process lifetime so closures, vtables, and
//!   `&'static str`s returned by previous generations can never dangle.

use std::panic::{AssertUnwindSafe, catch_unwind};

use super::Hub;
use super::library::{HotLibrary, HotLibraryError, take_staged_cdylib};

/// Current ABI version for the `#[repr(C)]` [`HotAbiDescriptor`].
pub const HOT_ABI_VERSION: u32 = 1;

/// C-ABI descriptor exported by a hot-reloadable `cdylib` under [`super::HOT_DESCRIPTOR_SYMBOL`]
/// and validated strictly before any Rust-ABI symbol is resolved or called.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotAbiDescriptor {
    /// Descriptor layout / protocol version; must equal [`HOT_ABI_VERSION`].
    pub abi_version: u32,
    /// Reserved padding (must be `0`).
    pub reserved: u32,
    /// Toolchain / crate ABI fingerprint shared by host and `cdylib`.
    pub rustc_abi_hash: u64,
    /// 64-bit hash of the app's state schema `S`.
    pub schema_hash: u64,
    /// Monotonic reload generation counter.
    pub generation: u64,
}

impl HotAbiDescriptor {
    /// Constructs a descriptor stamped with [`HOT_ABI_VERSION`].
    pub const fn new(rustc_abi_hash: u64, schema_hash: u64, generation: u64) -> Self {
        Self {
            abi_version: HOT_ABI_VERSION,
            reserved: 0,
            rustc_abi_hash,
            schema_hash,
            generation,
        }
    }

    /// Validates `abi_version`, `reserved`, and `rustc_abi_hash` against the running host.
    pub const fn validate(&self, expected_rustc_abi_hash: u64) -> Result<(), HotAbiMismatch> {
        if self.abi_version != HOT_ABI_VERSION || self.reserved != 0 {
            return Err(HotAbiMismatch::UnsupportedAbiVersion {
                expected: HOT_ABI_VERSION,
                found: self.abi_version,
            });
        }
        if self.rustc_abi_hash != expected_rustc_abi_hash {
            return Err(HotAbiMismatch::RustcAbiMismatch {
                expected: expected_rustc_abi_hash,
                found: self.rustc_abi_hash,
            });
        }
        Ok(())
    }
}

/// Reason a candidate `cdylib` failed [`HotAbiDescriptor`] validation before any Rust symbol ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotAbiMismatch {
    UnsupportedAbiVersion { expected: u32, found: u32 },
    RustcAbiMismatch { expected: u64, found: u64 },
}

/// View and lifecycle hook table exported by a hot-reloadable `cdylib` generation.
pub struct HotViewTable<S> {
    /// 64-bit hash of the app's state schema `S`. Must match [`HotAbiDescriptor::schema_hash`].
    pub schema_hash: u64,
    /// Monotonic reload generation counter.
    pub generation: u64,
    /// Root view builder.
    pub view: fn(&S, &mut crate::Cx<S>) -> crate::El,
    /// Optional per-frame poll hook.
    pub poll: Option<fn(&mut S, &mut crate::Tx)>,
    /// Optional keyboard event hook.
    pub on_key: Option<fn(&mut S, crate::KeyEvent, &mut crate::Tx) -> bool>,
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
}

/// Result of validating and applying a hot-reloaded view/handler table in [`HotViewSlot`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReloadOutcome {
    /// `abi_version`, `rustc_abi_hash`, and `schema_hash` all matched: committed the new
    /// view/handler table atomically in-place (`0 ms` state migration) and triggered
    /// [`Hub::patched`] to clear memos and schedule an immediate redraw.
    InPlace { generation: u64, schema_hash: u64 },
    /// State schema hash changed (`previous_schema != new_schema`): the active table was left
    /// untouched without calling into the new `cdylib`'s Rust entry points. The host should
    /// persist `DevState` and restart cleanly into the new binary/layout.
    RestartRequired {
        generation: u64,
        previous_schema: u64,
        new_schema: u64,
    },
    /// `abi_version` or `rustc_abi_hash` mismatched: the candidate library was rejected before
    /// any Rust-ABI symbol was resolved or called.
    AbiMismatch {
        generation: u64,
        mismatch: HotAbiMismatch,
    },
    /// The descriptor query or table entry panicked; the panic was contained and the previous
    /// active table remains intact.
    Panicked { generation: u64 },
}

/// Type-safe, panic-contained hot-reload slot holding the active [`HotViewTable`], its startup
/// fallback table, lifetime-pinned [`HotLibrary`] handles, and the [`Hub`] to wake on swap.
pub struct HotViewSlot<S> {
    rustc_abi_hash: u64,
    table: HotViewTable<S>,
    fallback: HotViewTable<S>,
    pinned_libraries: Vec<HotLibrary>,
    hub: &'static Hub,
}

impl<S> HotViewSlot<S> {
    /// Creates a slot wired to the process-wide hot-reload [`Hub`].
    pub fn new(rustc_abi_hash: u64, initial: HotViewTable<S>) -> Self {
        Self::with_hub(rustc_abi_hash, initial, super::hub())
    }

    /// Creates a slot wired to an explicit [`Hub`] (used by tests to isolate wake notifications).
    pub(crate) fn with_hub(
        rustc_abi_hash: u64,
        initial: HotViewTable<S>,
        hub: &'static Hub,
    ) -> Self {
        Self {
            rustc_abi_hash,
            table: initial,
            fallback: initial,
            pinned_libraries: Vec::new(),
            hub,
        }
    }

    pub fn rustc_abi_hash(&self) -> u64 {
        self.rustc_abi_hash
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

    pub fn pinned_library_count(&self) -> usize {
        self.pinned_libraries.len()
    }

    /// Runs the active view builder inside `catch_unwind`; if a hot-reloaded view panics, logs
    /// and falls back cleanly to the startup view table.
    pub fn view(&self, state: &S, cx: &mut crate::Cx<S>) -> crate::El {
        let active = self.table.view;
        match catch_unwind(AssertUnwindSafe(|| active(state, &mut *cx))) {
            Ok(el) => el,
            Err(_) => {
                eprintln!("rune-hot: reloaded cdylib view panicked; falling back to startup view");
                (self.fallback.view)(state, cx)
            }
        }
    }

    /// Runs the active poll hook inside `catch_unwind`; if a hot-reloaded poll hook panics, logs
    /// and falls back cleanly to the startup poll hook (when distinct).
    pub fn poll(&self, state: &mut S, tx: &mut crate::Tx) {
        let Some(poll) = self.table.poll else {
            return;
        };
        if catch_unwind(AssertUnwindSafe(|| poll(&mut *state, &mut *tx))).is_err() {
            eprintln!("rune-hot: reloaded cdylib poll panicked; falling back to startup poll");
            if self.table.generation != self.fallback.generation
                && let Some(fallback_poll) = self.fallback.poll
            {
                let _ = catch_unwind(AssertUnwindSafe(|| fallback_poll(&mut *state, &mut *tx)));
            }
        }
    }

    /// Runs the active key hook inside `catch_unwind`; if a hot-reloaded key hook panics, logs
    /// and falls back cleanly to the startup key hook (when distinct).
    pub fn on_key(&self, state: &mut S, event: crate::KeyEvent, tx: &mut crate::Tx) -> bool {
        let Some(on_key) = self.table.on_key else {
            return false;
        };
        let attempt_event = event.clone();
        match catch_unwind(AssertUnwindSafe(|| on_key(&mut *state, attempt_event, &mut *tx))) {
            Ok(handled) => handled,
            Err(_) => {
                eprintln!(
                    "rune-hot: reloaded cdylib on_key panicked; falling back to startup on_key"
                );
                if self.table.generation != self.fallback.generation
                    && let Some(fallback_key) = self.fallback.on_key
                {
                    catch_unwind(AssertUnwindSafe(|| fallback_key(&mut *state, event, &mut *tx)))
                        .unwrap_or(false)
                } else {
                    false
                }
            }
        }
    }

    /// Transactionally validates `descriptor`, builds the candidate [`HotViewTable`] inside
    /// `catch_unwind`, and commits it strictly AFTER validation succeeds.
    ///
    /// - Matching `abi_version`, `rustc_abi_hash`, and `schema_hash` -> commits new table and
    ///   calls `hub.patched()`, returning [`ReloadOutcome::InPlace`].
    /// - Mismatched `abi_version` or `rustc_abi_hash` -> leaves active table untouched and
    ///   returns [`ReloadOutcome::AbiMismatch`] without calling `build_table`.
    /// - Changed `schema_hash` -> leaves active table untouched and returns
    ///   [`ReloadOutcome::RestartRequired`] without calling `build_table`.
    /// - Panic inside `build_table` -> leaves active table untouched and returns
    ///   [`ReloadOutcome::Panicked`].
    pub fn try_swap(
        &mut self,
        descriptor: HotAbiDescriptor,
        build_table: impl FnOnce() -> HotViewTable<S>,
    ) -> ReloadOutcome {
        if let Err(mismatch) = descriptor.validate(self.rustc_abi_hash) {
            return ReloadOutcome::AbiMismatch {
                generation: descriptor.generation,
                mismatch,
            };
        }

        let previous_schema = self.table.schema_hash;
        if descriptor.schema_hash != previous_schema {
            return ReloadOutcome::RestartRequired {
                generation: descriptor.generation,
                previous_schema,
                new_schema: descriptor.schema_hash,
            };
        }

        let Ok(next) = catch_unwind(AssertUnwindSafe(build_table)) else {
            return ReloadOutcome::Panicked {
                generation: descriptor.generation,
            };
        };

        // Belt-and-suspenders check: never publish a table whose schema hash disagrees with the
        // validated descriptor or the host's live state schema.
        if next.schema_hash != previous_schema {
            return ReloadOutcome::RestartRequired {
                generation: next.generation,
                previous_schema,
                new_schema: next.schema_hash,
            };
        }

        self.table = next;
        self.hub.patched();
        ReloadOutcome::InPlace {
            generation: next.generation,
            schema_hash: next.schema_hash,
        }
    }

    /// Pins `library` for the process lifetime, validates its `extern "C"` `#[repr(C)]`
    /// [`HotAbiDescriptor`] at `descriptor_symbol` FIRST, and only if ABI and `schema_hash` match
    /// resolves and invokes `entry_symbol` (`fn() -> HotViewTable<S>`) inside `catch_unwind`.
    ///
    /// # Safety
    /// - `descriptor_symbol` must export `extern "C" fn() -> HotAbiDescriptor` with matching C
    ///   ABI layout.
    /// - When the descriptor validates (`abi_version`, `rustc_abi_hash`, and `schema_hash` match),
    ///   `entry_symbol` must export `fn() -> HotViewTable<S>` compiled with the matching Rust
    ///   toolchain and `rune` crate ABI.
    #[allow(unsafe_code)]
    pub unsafe fn reload_library(
        &mut self,
        library: HotLibrary,
        descriptor_symbol: &str,
        entry_symbol: &str,
    ) -> Result<ReloadOutcome, HotLibraryError> {
        let generation = library.generation();
        // Pin the module handle immediately so even early returns or panics can never `dlclose`
        // or `FreeLibrary` code that may have run initializers or returned static references.
        self.pinned_libraries.push(library);
        let pinned = self
            .pinned_libraries
            .last()
            .expect("just pushed pinned HotLibrary");

        // SAFETY: caller upholds `descriptor_symbol` has `extern "C" fn() -> HotAbiDescriptor` ABI.
        let descriptor_fn: extern "C" fn() -> HotAbiDescriptor =
            unsafe { pinned.symbol(descriptor_symbol)? };
        let Ok(descriptor) = catch_unwind(AssertUnwindSafe(|| descriptor_fn())) else {
            return Ok(ReloadOutcome::Panicked { generation });
        };

        if let Err(mismatch) = descriptor.validate(self.rustc_abi_hash) {
            return Ok(ReloadOutcome::AbiMismatch {
                generation: descriptor.generation,
                mismatch,
            });
        }
        let previous_schema = self.table.schema_hash;
        if descriptor.schema_hash != previous_schema {
            return Ok(ReloadOutcome::RestartRequired {
                generation: descriptor.generation,
                previous_schema,
                new_schema: descriptor.schema_hash,
            });
        }

        // SAFETY: `abi_version`, `rustc_abi_hash`, and `schema_hash` all matched above; caller
        // upholds `entry_symbol` exports `fn() -> HotViewTable<S>` with matching Rust ABI.
        let entry: fn() -> HotViewTable<S> = unsafe { pinned.symbol(entry_symbol)? };
        Ok(self.try_swap(descriptor, entry))
    }

    /// Polls for a newly staged `cdylib` announced by `rune dev --cdylib`, loads it, and applies
    /// [`HotViewSlot::reload_library`]. Returns `None` when no newer generation is pending.
    ///
    /// # Safety
    /// Same safety invariants as [`HotLibrary::load_direct`] and [`HotViewSlot::reload_library`].
    #[allow(unsafe_code)]
    pub unsafe fn poll_staged(
        &mut self,
        descriptor_symbol: &str,
        entry_symbol: &str,
    ) -> Option<Result<ReloadOutcome, HotLibraryError>> {
        let staged = take_staged_cdylib()?;
        if staged.generation <= self.table.generation {
            return None;
        }
        // SAFETY: forwarded from `poll_staged`'s caller contract.
        let lib = match unsafe { HotLibrary::load_direct(&staged.path, staged.generation) } {
            Ok(lib) => lib,
            Err(err) => return Some(Err(err)),
        };
        // SAFETY: forwarded from `poll_staged`'s caller contract.
        Some(unsafe { self.reload_library(lib, descriptor_symbol, entry_symbol) })
    }
}