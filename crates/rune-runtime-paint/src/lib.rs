//! Frame paint pass, `PaintKeep` reuse engine, layer/quad caches, vector/text/grid leaf painters,
//! retained-pose bridge, and headless snapshot/probe builders extracted from `rune-runtime`
//! (`W0-6c PR B1`).
//!
//! Compiles in parallel with `rune-runtime-a11y` and `rune-host` strictly on top of
//! `rune-runtime` core, populating `PAINT_HOOK`, `PAINT_SLOT_HOOK`, `RETAINED_PRESENT_HOOK`,
//! `VECTOR_PAINT_HOOK`, `VIDEO_PAINT_HOOK`, `ICON_PAINT_HOOK`, `SELECTION_PAINT_HOOK`,
//! `NATIVE_VIEW_CONTROL`, `EDIT_PAINT_HOOK`, and `GRID_PAINT_HOOK` via lazy `fn()` bootstraps
//! installed by [`register_paint_hooks`].

#![forbid(unsafe_code)]
#![allow(private_interfaces, private_bounds)]

// Ignore closed-pipe stderr errors (EPIPE / ERROR_NO_DATA) so runtime diagnostics never panic.
#[allow(unused_macros)]
macro_rules! eprintln {
    ($($arg:tt)*) => { ::rune_core::eprintln_lossy!($($arg)*) };
}

#[doc(hidden)]
#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_runtime::*;

mod hooks_bootstrap;
pub mod runtime;
mod slot_bootstrap;

/// Extension traits exposing paint methods on `RuntimeCore`, `PaintState`, and erased
/// `*Slot` wrappers without introducing `E0116` inherent `impl` blocks on foreign types.
#[doc(hidden)]
#[allow(unused_imports)]
pub use runtime::paint::paint_ext;

/// Registers lazy paint hook bootstraps in `rune-runtime`, publishing all companion sub-table
/// bootstraps strictly before the primary `PAINT_HOOK` bootstrap. Idempotent; stores only static
/// `fn()` pointers into `OnceLock` slots so it is safe to invoke from pre-main native
/// constructors.
#[doc(hidden)]
pub fn register_paint_hooks() {
    hooks_bootstrap::register();
}
