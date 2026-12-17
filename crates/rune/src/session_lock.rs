//! Compatibility shim re-exporting [`rune_shell::session_lock`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_shell::session_lock::*;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
#[allow(unused_imports)]
use std::collections::VecDeque;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
#[allow(unused_imports)]
use std::sync::Arc;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
#[allow(unused_imports)]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
#[allow(unused_imports)]
use std::sync::{Mutex, OnceLock};
#[cfg(test)]
#[path = "session_lock_tests.rs"]
mod tests;
