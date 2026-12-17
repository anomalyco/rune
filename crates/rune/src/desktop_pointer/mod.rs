//! Compatibility shim re-exporting [`rune_shell::desktop_pointer`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_shell::desktop_pointer::*;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
#[allow(unused_imports)]
use std::sync::Arc;
#[cfg(test)]
#[cfg(any(target_os = "macos", target_os = "windows", all(target_os = "linux", feature = "x11")))]
#[allow(unused_imports)]
use std::sync::OnceLock;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
#[allow(unused_imports)]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(test)]
#[allow(unused_imports)]
use crate::PointerButton;
#[cfg(test)]
#[cfg(any(test, target_os = "macos", target_os = "windows", all(target_os = "linux", feature = "x11")))]
#[allow(unused_imports)]
use hub::{DispatchMode, Hub, PointerBackend, SampleSink};
#[cfg(test)]
#[allow(unused_imports)]
use hub::{SampleRing, StampedEvent};
#[cfg(test)]
#[path = "tests.rs"]
mod tests;
