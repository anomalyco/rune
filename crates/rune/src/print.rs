//! Compatibility shim re-exporting [`rune_shell::print`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_shell::print::*;
#[cfg(test)]
#[allow(unused_imports)]
use std::fmt;
#[cfg(test)]
#[allow(unused_imports)]
use crate::Pixels;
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
#[cfg(target_arch = "wasm32")]
#[allow(unused_imports)]
use web::live as system;
#[cfg(test)]
#[path = "print/tests.rs"]
mod tests;
