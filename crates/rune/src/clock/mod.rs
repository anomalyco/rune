//! Compatibility shim re-exporting [`rune_host::clock`] and mounting retained
//! host-integrated unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_host::clock::*;
#[cfg(test)]
#[path = "tests.rs"]
#[allow(unsafe_code)]
mod tests;
