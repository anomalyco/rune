//! Compatibility shim re-exporting [`rune_shell::drag_out`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_shell::drag_out::*;
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use std::sync::Arc;
#[cfg(test)]
#[path = "tests.rs"]
mod tests;
