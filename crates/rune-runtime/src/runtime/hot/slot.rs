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
use super::library::{
    CDYLIB_CONTROL_ENV, HOT_DESCRIPTOR_SYMBOL, HOT_VIEW_SYMBOL, HotLibrary, HotLibraryError,
    StagedCdylib, send_restart_required, take_staged_cdylib,
};

/// Current ABI version for the `#[repr(C)]` [`HotAbiDescriptor`] and [`HotViewTable`] layout.
pub const HOT_ABI_VERSION: u32 = 2;

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

const fn fnv_bytes(mut hash: u64, bytes: &[u8]) -> u64 {
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u64;
        hash = hash.wrapping_mul(FNV_PRIME);
        i += 1;
    }
    hash
}

const fn fnv_u64(hash: u64, value: u64) -> u64 {
    fnv_bytes(hash, &value.to_le_bytes())
}

/// Computes a deterministic 64-bit ABI hash combining `rune` crate identity,
/// [`HOT_ABI_VERSION`], core hot-boundary type layouts, target platform/build flags, and
/// `rustc_tag` (for example `RUNE_DYLIB_RUSTC_TAG` stamped by `rune dev --cdylib`).
pub const fn dylib_abi_hash(rustc_tag: &str) -> u64 {
    let mut h = FNV_OFFSET;
    h = fnv_bytes(h, b"rune-dylib-abi");
    h = fnv_u64(h, HOT_ABI_VERSION as u64);
    h = fnv_bytes(h, env!("CARGO_PKG_NAME").as_bytes());
    h = fnv_bytes(h, env!("CARGO_PKG_VERSION").as_bytes());
    h = fnv_u64(h, std::mem::size_of::<HotAbiDescriptor>() as u64);
    h = fnv_u64(h, std::mem::align_of::<HotAbiDescriptor>() as u64);
    h = fnv_u64(h, std::mem::size_of::<HotViewTable<()>>() as u64);
    h = fnv_u64(h, std::mem::size_of::<crate::El>() as u64);
    h = fnv_u64(h, std::mem::size_of::<crate::Tx>() as u64);
    h = fnv_u64(h, std::mem::size_of::<usize>() as u64);
    let target_bits: u64 = (cfg!(target_os = "windows") as u64)
        | ((cfg!(target_os = "macos") as u64) << 1)
        | ((cfg!(target_os = "linux") as u64) << 2)
        | ((cfg!(target_arch = "x86_64") as u64) << 3)
        | ((cfg!(target_arch = "aarch64") as u64) << 4)
        | ((cfg!(target_env = "msvc") as u64) << 5)
        | ((cfg!(target_env = "gnu") as u64) << 6)
        | ((cfg!(target_env = "musl") as u64) << 7)
        | ((cfg!(debug_assertions) as u64) << 8);
    h = fnv_u64(h, target_bits);
    h = fnv_bytes(h, rustc_tag.as_bytes());
    if h == 0 { 1 } else { h }
}

/// Non-empty compile-time compiler, target, and profile fingerprint emitted by
/// `crates/rune-preview/build.rs` (enabled with `rune-preview/hot` via `rune/hot`).
///
/// `OPT_LEVEL` and `DEBUG` reflect `rune-preview`'s profile settings (mirrored with `rune` in the
/// workspace `Cargo.toml`); downstream callers with custom per-package `opt-level` or `debug`
/// overrides on `rune` should set `RUNE_DYLIB_RUSTC_TAG` or mirror the override on `rune-preview`.
pub const RUNE_DYLIB_ABI_FINGERPRINT: &str = rune_preview::RUNE_DYLIB_ABI_FINGERPRINT;

/// Deterministic ABI fingerprint stamped into `rune` so host binaries and hot-reloaded `cdylib`
/// modules automatically verify exact shared `dylib` and `rustc` identity before calling any
/// Rust-ABI entry point.
pub const RUNE_DYLIB_ABI_HASH: u64 = dylib_abi_hash(RUNE_DYLIB_ABI_FINGERPRINT);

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
    /// Sentinel returned by [`Self::export`] if descriptor construction panics inside a `cdylib`,
    /// preventing an unwind from crossing the `extern "C"` boundary and aborting the host process.
    pub const PANICKED_SENTINEL: Self = Self {
        abi_version: 0,
        reserved: u32::MAX,
        rustc_abi_hash: 0,
        schema_hash: 0,
        generation: 0,
    };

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

    /// Returns `true` when this descriptor is [`Self::PANICKED_SENTINEL`].
    pub const fn is_panicked_sentinel(&self) -> bool {
        self.abi_version == 0 && self.reserved == u32::MAX
    }

    /// Panic-contained wrapper for `extern "C"` descriptor exports in hot-reloaded `cdylib` crates.
    ///
    /// Catches any panic before it can cross `extern "C"` (which would otherwise abort the host
    /// process) and returns [`Self::PANICKED_SENTINEL`] instead.
    pub fn export(build: impl FnOnce() -> Self) -> Self {
        catch_unwind(AssertUnwindSafe(build)).unwrap_or(Self::PANICKED_SENTINEL)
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
    /// Optional per-frame poll hook; return `true` only when visible state changed.
    pub poll: Option<fn(&mut S, f64, &mut crate::Tx) -> bool>,
    /// Optional keyboard event hook.
    pub on_key: Option<fn(&mut S, crate::KeyEvent, &mut crate::Tx) -> bool>,
    /// Optional hot-reload setup hook re-run before committing a patched view.
    pub setup: Option<fn(&mut S, crate::Waker)>,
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
            setup: None,
        }
    }

    /// Panic-contained helper for `cdylib` table exports: returns `None` instead of unwinding
    /// across FFI or dynamic-library boundaries when table construction panics.
    pub fn export(build: impl FnOnce() -> Self) -> Option<Self> {
        catch_unwind(AssertUnwindSafe(build)).ok()
    }

    pub const fn with_poll(mut self, poll: fn(&mut S, f64, &mut crate::Tx) -> bool) -> Self {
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

    pub const fn with_setup(mut self, setup: fn(&mut S, crate::Waker)) -> Self {
        self.setup = Some(setup);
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
    descriptor_symbol: &'static str,
    entry_symbol: &'static str,
    setup_waker: Option<crate::Waker>,
    pinned_libraries: Vec<HotLibrary>,
    hub: &'static Hub,
    #[cfg(any(test, feature = "test-helpers"))]
    pending_test_swap: Option<(
        HotAbiDescriptor,
        Box<dyn FnOnce() -> HotViewTable<S> + Send>,
    )>,
}

impl<S> HotViewSlot<S> {
    /// Creates a slot wired to the process-wide hot-reload [`Hub`].
    pub fn new(rustc_abi_hash: u64, initial: HotViewTable<S>) -> Self {
        Self::with_hub(rustc_abi_hash, initial, super::hub())
    }

    /// Creates a slot wired to an explicit [`Hub`] (used by tests to isolate wake notifications).
    #[doc(hidden)] pub fn with_hub(
        rustc_abi_hash: u64,
        initial: HotViewTable<S>,
        hub: &'static Hub,
    ) -> Self {
        Self {
            rustc_abi_hash,
            table: initial,
            fallback: initial,
            descriptor_symbol: HOT_DESCRIPTOR_SYMBOL,
            entry_symbol: HOT_VIEW_SYMBOL,
            setup_waker: None,
            pinned_libraries: Vec::new(),
            hub,
            #[cfg(any(test, feature = "test-helpers"))]
            pending_test_swap: None,
        }
    }

    /// Overrides the exported `cdylib` descriptor and table entry symbol names resolved by
    /// [`Self::poll_staged_in_frame`].
    ///
    /// # Safety
    /// - `descriptor_symbol` must name a panic-contained `extern "C" fn() -> HotAbiDescriptor`
    ///   symbol exported by staged `cdylib` modules (for example built via
    ///   [`HotAbiDescriptor::export`]).
    /// - `entry_symbol` must name a `fn() -> HotViewTable<S>` symbol compiled with the matching
    ///   state type `S`, Rust toolchain, and `rune` crate ABI whenever the descriptor validates.
    #[allow(unsafe_code)]
    pub const unsafe fn with_symbols(
        mut self,
        descriptor_symbol: &'static str,
        entry_symbol: &'static str,
    ) -> Self {
        self.descriptor_symbol = descriptor_symbol;
        self.entry_symbol = entry_symbol;
        self
    }

    /// Supplies the [`crate::Waker`] passed to [`HotViewTable::setup`] when re-run on hot reload.
    pub fn with_setup_waker(mut self, waker: crate::Waker) -> Self {
        self.setup_waker = Some(waker);
        self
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

    pub fn fallback_table(&self) -> &HotViewTable<S> {
        &self.fallback
    }

    pub fn has_poll(&self) -> bool {
        self.table.poll.is_some()
    }

    pub fn has_on_key(&self) -> bool {
        self.table.on_key.is_some()
    }

    pub fn has_setup(&self) -> bool {
        self.table.setup.is_some()
    }

    #[doc(hidden)] pub fn setup_waker(&self) -> Option<crate::Waker> {
        self.setup_waker.clone()
    }

    pub fn pinned_library_count(&self) -> usize {
        self.pinned_libraries.len()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn stage_test_swap(
        &mut self,
        descriptor: HotAbiDescriptor,
        build_table: impl FnOnce() -> HotViewTable<S> + Send + 'static,
    ) {
        self.pending_test_swap = Some((descriptor, Box::new(build_table)));
    }

    /// Runs the active view builder inside `catch_unwind`; if a hot-reloaded view panics, logs
    /// and falls back cleanly to the startup view table.
    pub fn view(&self, state: &S, cx: &mut crate::Cx<S>) -> crate::El {
        call_view_with_fallback(&mut |use_fb: bool| {
            if use_fb { (self.fallback.view)(state, cx) } else { (self.table.view)(state, cx) }
        })
    }

    /// Runs the active poll hook inside `catch_unwind`; returns `true` only when the hook reports
    /// a visible state change. If a hot-reloaded poll hook panics, logs and falls back cleanly to
    /// the startup poll hook (when distinct).
    pub fn poll(&self, state: &mut S, clock: f64, tx: &mut crate::Tx) -> bool {
        let Some(poll) = self.table.poll else { return false };
        let fb = (self.table.generation != self.fallback.generation).then_some(self.fallback.poll).flatten();
        call_hook_with_fallback("poll", fb.is_some(), false, &mut |use_fb: bool| {
            if use_fb { fb.is_some_and(|f| f(state, clock, tx)) } else { poll(state, clock, tx) }
        })
    }

    /// Runs the active key hook inside `catch_unwind`; if a hot-reloaded key hook panics, logs
    /// and falls back cleanly to the startup key hook (when distinct).
    pub fn on_key(&self, state: &mut S, event: crate::KeyEvent, tx: &mut crate::Tx) -> bool {
        let Some(on_key) = self.table.on_key else { return false };
        let fb = (self.table.generation != self.fallback.generation).then_some(self.fallback.on_key).flatten();
        let mut event = Some(event);
        call_hook_with_fallback("on_key", fb.is_some(), false, &mut |use_fb: bool| {
            if use_fb {
                fb.zip(event.take()).is_some_and(|(f, ev)| f(state, ev, tx))
            } else {
                event.as_ref().is_some_and(|ev| on_key(state, ev.clone(), tx))
            }
        })
    }

    /// Runs the active setup hook inside `catch_unwind`; if a hot-reloaded setup hook panics, logs
    /// and falls back cleanly to the startup setup hook (when distinct).
    pub fn setup(&self, state: &mut S, waker: crate::Waker) {
        let Some(setup) = self.table.setup else { return };
        let fb = (self.table.generation != self.fallback.generation).then_some(self.fallback.setup).flatten();
        let mut waker = Some(waker);
        call_hook_with_fallback("setup", fb.is_some(), true, &mut |use_fb: bool| {
            if use_fb {
                if let (Some(f), Some(w)) = (fb, waker.take()) { f(state, w); }
            } else if let Some(w) = waker.as_ref() {
                setup(state, w.clone());
            }
            false
        });
    }

    #[inline]
    fn try_swap_inner(
        &mut self,
        descriptor: HotAbiDescriptor,
        build_table: impl FnOnce() -> HotViewTable<S>,
        notify_hub: bool,
    ) -> ReloadOutcome {
        let mut build_table = Some(build_table);
        let mut next = None;
        let res = validate_and_build_swap(self.rustc_abi_hash, self.table.schema_hash, descriptor, &mut || {
            let table = build_table.take()?();
            next = Some(table);
            Some((table.generation, table.schema_hash))
        });
        match (res, next) {
            (Ok((generation, schema_hash)), Some(table)) => {
                self.table = table;
                if notify_hub { self.hub.patched(); }
                ReloadOutcome::InPlace { generation, schema_hash }
            }
            (Err(outcome), _) => outcome,
            (Ok((generation, _)), None) => ReloadOutcome::Panicked { generation },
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
        self.try_swap_inner(descriptor, build_table, true)
    }

    /// Same transactional validation and swap as [`Self::try_swap`], but commits `self.table = next`
    /// **without** calling `hub.patched()` a second time. Used inside a frame that was already
    /// woken by a staged `cdylib` reload so the swap, `setup`, memo invalidation, and view commit
    /// complete in a single frame.
    pub fn try_swap_in_frame(
        &mut self,
        descriptor: HotAbiDescriptor,
        build_table: impl FnOnce() -> HotViewTable<S>,
    ) -> ReloadOutcome {
        self.try_swap_inner(descriptor, build_table, false)
    }

    #[allow(unsafe_code)]
    unsafe fn reload_library_inner(
        &mut self,
        library: HotLibrary,
        descriptor_symbol: &str,
        entry_symbol: &str,
        notify_hub: bool,
    ) -> Result<ReloadOutcome, HotLibraryError> {
        let (generation, pinned) = pin_library(&mut self.pinned_libraries, library);
        // SAFETY: caller upholds `descriptor_symbol` has `extern "C" fn() -> HotAbiDescriptor` ABI
        // and contains panics before crossing `extern "C"` (for example via
        // `HotAbiDescriptor::export`).
        let descriptor_fn: extern "C" fn() -> HotAbiDescriptor =
            unsafe { pinned.symbol(descriptor_symbol)? };
        let descriptor = match call_and_validate_descriptor(
            descriptor_fn,
            self.rustc_abi_hash,
            self.table.schema_hash,
            generation,
        ) {
            Ok(descriptor) => descriptor,
            Err(outcome) => return Ok(outcome),
        };
        // SAFETY: `abi_version`, `rustc_abi_hash`, and `schema_hash` all matched above; caller
        // upholds `entry_symbol` exports `fn() -> HotViewTable<S>` with matching Rust ABI.
        let entry: fn() -> HotViewTable<S> = unsafe { pinned.symbol(entry_symbol)? };
        Ok(self.try_swap_inner(descriptor, entry, notify_hub))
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
        // SAFETY: forwarded from `reload_library`'s caller contract.
        unsafe { self.reload_library_inner(library, descriptor_symbol, entry_symbol, true) }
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
        let staged = take_newer_staged(self.table.generation)?;
        // SAFETY: forwarded from `poll_staged`'s caller contract.
        let lib = match unsafe { HotLibrary::load_direct(&staged.path, staged.generation) } {
            Ok(lib) => lib,
            Err(err) => return Some(Err(err)),
        };
        // SAFETY: forwarded from `poll_staged`'s caller contract.
        Some(finish_staged_outcome(unsafe { self.reload_library(lib, descriptor_symbol, entry_symbol) }))
    }

    /// Polls for a newly staged `cdylib` announced by `rune dev --cdylib`, loads it, and commits
    /// `self.table = next` **without** calling [`Hub::patched`] a second time.
    ///
    /// Invoked automatically at the start of `RuntimeCore::frame_step` when a hot-reload wake is
    /// already being processed, so swap, `setup`, memo invalidation, and view commit land in one
    /// frame. When [`ReloadOutcome::RestartRequired`] is returned, sends
    /// `RESTART_REQUIRED <generation>\n` back over the `RUNE_HOT_CDYLIB_CONTROL` stream so
    /// `rune dev --cdylib` persists `DevState` and restarts cleanly.
    ///
    /// # Safety
    /// Same safety invariants as [`HotLibrary::load_direct`] and [`HotViewSlot::reload_library`].
    #[allow(unsafe_code)]
    pub unsafe fn poll_staged_in_frame(
        &mut self,
    ) -> Option<Result<ReloadOutcome, HotLibraryError>> {
        #[cfg(any(test, feature = "test-helpers"))]
        if let Some((descriptor, build)) = self.pending_test_swap.take() {
            return Some(finish_staged_outcome(Ok(self.try_swap_in_frame(descriptor, build))));
        }
        let staged = take_newer_staged(self.table.generation)?;
        // SAFETY: forwarded from `poll_staged_in_frame`'s caller contract.
        let lib = match unsafe { HotLibrary::load_direct(&staged.path, staged.generation) } {
            Ok(lib) => lib,
            Err(err) => return Some(Err(err)),
        };
        // SAFETY: forwarded from `poll_staged_in_frame`'s caller contract.
        Some(finish_staged_outcome(unsafe {
            self.reload_library_inner(lib, self.descriptor_symbol, self.entry_symbol, false)
        }))
    }
}

#[inline(never)]
fn call_view_with_fallback(run: &mut dyn FnMut(bool) -> crate::El) -> crate::El {
    match catch_unwind(AssertUnwindSafe(|| run(false))) {
        Ok(el) => el,
        Err(_) => {
            eprintln!("rune-hot: reloaded cdylib view panicked; falling back to startup view");
            run(true)
        }
    }
}

#[inline(never)]
fn call_hook_with_fallback(
    name: &str,
    has_fallback: bool,
    drop_payload_first: bool,
    run: &mut dyn FnMut(bool) -> bool,
) -> bool {
    match catch_unwind(AssertUnwindSafe(|| run(false))) {
        Ok(result) => result,
        Err(payload) => {
            let _payload = if drop_payload_first { drop(payload); None } else { Some(payload) };
            eprintln!("rune-hot: reloaded cdylib {name} panicked; falling back to startup {name}");
            has_fallback && catch_unwind(AssertUnwindSafe(|| run(true))).unwrap_or(false)
        }
    }
}

#[inline(never)]
fn validate_descriptor(
    descriptor: HotAbiDescriptor,
    expected_rustc_abi_hash: u64,
    previous_schema: u64,
    panic_generation: u64,
) -> Result<(), ReloadOutcome> {
    if descriptor.is_panicked_sentinel() {
        return Err(ReloadOutcome::Panicked { generation: panic_generation });
    }
    if let Err(mismatch) = descriptor.validate(expected_rustc_abi_hash) {
        return Err(ReloadOutcome::AbiMismatch { generation: descriptor.generation, mismatch });
    }
    if descriptor.schema_hash != previous_schema {
        return Err(ReloadOutcome::RestartRequired {
            generation: descriptor.generation,
            previous_schema,
            new_schema: descriptor.schema_hash,
        });
    }
    Ok(())
}

#[inline(never)]
fn validate_and_build_swap(
    rustc_abi_hash: u64,
    previous_schema: u64,
    descriptor: HotAbiDescriptor,
    build: &mut dyn FnMut() -> Option<(u64, u64)>,
) -> Result<(u64, u64), ReloadOutcome> {
    validate_descriptor(descriptor, rustc_abi_hash, previous_schema, descriptor.generation)?;
    let Ok(Some((generation, schema_hash))) = catch_unwind(AssertUnwindSafe(build)) else {
        return Err(ReloadOutcome::Panicked { generation: descriptor.generation });
    };
    // Belt-and-suspenders check: never publish a table whose schema hash disagrees with the
    // validated descriptor or the host's live state schema.
    if schema_hash != previous_schema {
        return Err(ReloadOutcome::RestartRequired { generation, previous_schema, new_schema: schema_hash });
    }
    Ok((generation, schema_hash))
}

#[inline(never)]
fn pin_library(pinned_libraries: &mut Vec<HotLibrary>, library: HotLibrary) -> (u64, &HotLibrary) {
    let generation = library.generation();
    // Pin the module handle immediately so even early returns or panics can never `dlclose`
    // or `FreeLibrary` code that may have run initializers or returned static references.
    pinned_libraries.push(library);
    (generation, pinned_libraries.last().expect("just pushed pinned HotLibrary"))
}

#[inline(never)]
fn call_and_validate_descriptor(
    descriptor_fn: extern "C" fn() -> HotAbiDescriptor,
    expected_rustc_abi_hash: u64,
    previous_schema: u64,
    generation: u64,
) -> Result<HotAbiDescriptor, ReloadOutcome> {
    let Ok(descriptor) = catch_unwind(AssertUnwindSafe(|| descriptor_fn())) else {
        return Err(ReloadOutcome::Panicked { generation });
    };
    validate_descriptor(descriptor, expected_rustc_abi_hash, previous_schema, generation)?;
    Ok(descriptor)
}

#[inline(never)]
fn take_newer_staged(current_generation: u64) -> Option<StagedCdylib> {
    take_staged_cdylib().filter(|staged| staged.generation > current_generation)
}

#[inline(never)]
fn finish_staged_outcome(
    result: Result<ReloadOutcome, HotLibraryError>,
) -> Result<ReloadOutcome, HotLibraryError> {
    if let Ok(ReloadOutcome::RestartRequired { generation, .. }) = result {
        notify_restart_required(generation);
    }
    result
}

fn notify_restart_required(generation: u64) {
    if !send_restart_required(generation) {
        eprintln!(
            "rune-hot: failed to notify {CDYLIB_CONTROL_ENV} of RESTART_REQUIRED {generation}; manual restart may be required"
        );
    }
}

impl<S: 'static> crate::runtime::Runtime<S> {
    /// Attaches a [`HotViewSlot`] to this runtime so `view`, `poll`, `on_key`, and `setup`
    /// dispatch through the hot-reloaded table and auto-swap in a single frame on `cdylib`
    /// reloads.
    ///
    /// # Safety
    /// Attaching a [`HotViewSlot`] authorizes `RuntimeCore::frame_step` to automatically call
    /// [`HotViewSlot::poll_staged_in_frame`] whenever `RUNE_HOT_CDYLIB_CONTROL` announces a
    /// reload. The caller must ensure that any staged `cdylib` loaded from `RUNE_HOT_CDYLIB_DIR`
    /// is a trusted native module for this host architecture whose descriptor and entry symbols
    /// uphold the safety contracts of [`HotLibrary::load_direct`] and
    /// [`HotViewSlot::reload_library`].
    #[allow(unsafe_code)]
    pub unsafe fn set_hot_view_slot(&mut self, slot: HotViewSlot<S>) {
        self.hooks.hot_slot = Some(slot);
    }

    /// Returns a shared reference to the attached [`HotViewSlot`], if any.
    pub fn hot_view_slot(&self) -> Option<&HotViewSlot<S>> {
        self.hooks.hot_slot.as_ref()
    }

    /// Returns a mutable reference to the attached [`HotViewSlot`], if any.
    pub fn hot_view_slot_mut(&mut self) -> Option<&mut HotViewSlot<S>> {
        self.hooks.hot_slot.as_mut()
    }
}
