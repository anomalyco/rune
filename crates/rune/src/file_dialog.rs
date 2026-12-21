//! Compatibility shim re-exporting [`rune_shell::file_dialog`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_shell::file_dialog::*;
#[cfg(test)]
#[cfg(any(target_os = "ios", target_os = "android", target_arch = "wasm32"))]
#[path = "file_dialog/photos_tests.rs"]
mod photos_tests;
