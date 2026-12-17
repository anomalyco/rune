//! Compatibility shim re-exporting [`rune_shell::message_dialog`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_shell::message_dialog::*;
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
#[path = "message_dialog/tests.rs"]
#[allow(unsafe_code)]
mod tests;
