//! Compatibility shim re-exporting [`rune_shell::handoff`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_shell::handoff::*;
#[cfg(test)]
#[allow(unused_imports)]
use std::path::Path;
#[cfg(test)]
#[path = "tests.rs"]
#[allow(unsafe_code)]
mod tests;
