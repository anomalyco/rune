//! Compatibility shim re-exporting [`rune_host::haptics`] and mounting retained
//! host-integrated unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_host::haptics::*;
#[cfg(test)]
#[path = "haptics_tests.rs"]
mod tests;
