//! Compatibility shim re-exporting [`rune_shell::share`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_shell::share::*;
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use crate::runtime::Waker;
#[cfg(test)]
#[path = "share/tests.rs"]
mod tests;
