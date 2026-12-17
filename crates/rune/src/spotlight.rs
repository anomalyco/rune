//! Compatibility shim re-exporting [`rune_shell::spotlight`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_shell::spotlight::*;
#[cfg(test)]
#[allow(unused_imports)]
use std::time::{SystemTime, UNIX_EPOCH};
#[cfg(test)]
#[path = "spotlight/tests.rs"]
#[allow(unsafe_code)]
mod tests;
