//! Compatibility shim re-exporting [`rune_shell::open_path`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_shell::open_path::*;
#[cfg(test)]
#[allow(unused_imports)]
use std::ffi::OsStr;
#[cfg(test)]
#[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))), test))]
#[allow(unused_imports)]
use std::ffi::OsString;
#[cfg(test)]
#[allow(unused_imports)]
use std::path::{Path, PathBuf};
#[cfg(test)]
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
#[allow(unused_imports)]
use freedesktop::{dispatch_native, dispatch_open_with_native};
#[cfg(test)]
#[cfg(target_os = "macos")]
#[allow(unused_imports)]
use macos::{dispatch_native, dispatch_open_with_native};
#[cfg(test)]
#[cfg(target_os = "windows")]
#[allow(unused_imports)]
use windows_shell::{dispatch_native, dispatch_open_with_native};
#[cfg(test)]
#[cfg(all(test, target_os = "macos"))]
#[allow(unused_imports)]
use macos::build_macos_file_url;
#[cfg(test)]
#[cfg(all(test, target_os = "windows"))]
#[allow(unused_imports)]
use windows_shell::build_shell_execute_info;
#[cfg(test)]
#[allow(unused_imports)]
use rune_el::open_path::check_for_platform;
#[cfg(test)]
#[allow(unused_imports)]
use rune_el::open_path::{
    OpenWithCall, QUICK_LOOK_SUPPORTED_PLATFORM, SUPPORTED_PLATFORM, check_quick_look_path,
    make_open_with_request, make_request, make_trash_paths, open_with_callback,
    validate_open_with_request,
};
#[cfg(test)]
#[path = "open_path_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "quick_look_tests.rs"]
mod quick_look_tests;
