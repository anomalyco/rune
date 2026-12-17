//! Compatibility shim re-exporting [`rune_shell::login_item`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_shell::login_item::*;
#[cfg(test)]
#[allow(unused_imports)]
use std::collections::BTreeMap;
#[cfg(test)]
#[allow(unused_imports)]
use std::fmt;
#[cfg(test)]
#[allow(unused_imports)]
use std::sync::{Mutex, OnceLock};
#[cfg(test)]
#[cfg(target_os = "macos")]
#[allow(unused_imports)]
use macos::live as system;
#[cfg(test)]
#[cfg(target_os = "windows")]
#[allow(unused_imports)]
use windows::live as system;
#[cfg(test)]
#[cfg(target_os = "linux")]
#[allow(unused_imports)]
use linux::live as system;
#[cfg(test)]
#[path = "login_item/tests.rs"]
mod tests;
