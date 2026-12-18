//! Platform backends for moving local files and folders to the OS Trash or Recycle Bin.

#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ),
    test,
    feature = "test-hooks",
))]
use std::path::Path;
use std::path::PathBuf;

#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ),
    test,
    feature = "test-hooks",
))]
use rune_el::open_path::TrashFailure;
pub(crate) use rune_el::open_path::{TrashError, TrashReply, make_trash_paths};

#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android"))
))]
#[doc(hidden)]
pub mod freedesktop;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub mod windows;

#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android"))
))]
pub(crate) use freedesktop::{dispatch_native, trash_paths_sync};
#[cfg(target_os = "macos")]
pub(crate) use macos::{dispatch_native, trash_paths_sync};
#[cfg(target_os = "windows")]
pub(crate) use windows::{dispatch_native, trash_paths_sync};

#[cfg(not(any(
    target_os = "macos",
    target_os = "windows",
    all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ),
)))]
pub(crate) fn trash_paths_sync(_paths: Vec<PathBuf>) -> Result<(), TrashError> {
    Err(TrashError::Unsupported)
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "windows",
    all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ),
)))]
pub(crate) fn dispatch_native(_paths: Vec<PathBuf>, reply: TrashReply) -> Result<(), TrashError> {
    reply.disarm();
    Err(TrashError::Unsupported)
}

/// Validates and dispatches a standalone trash call through `run`, skipping execution when
/// `is_headless` is true.
#[doc(hidden)]
pub fn dispatch_trash_for_platform(
    next_path: &mut dyn FnMut() -> Option<PathBuf>,
    supported: bool,
    is_headless: bool,
    run: impl FnOnce(Vec<PathBuf>) -> Result<(), TrashError>,
) -> Result<(), TrashError> {
    let paths = make_trash_paths(next_path, supported)?;
    if is_headless {
        return Ok(());
    }
    run(paths)
}

/// Runs `trash_one` on every path in `paths` without stopping at the first failure.
#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ),
    test,
    feature = "test-hooks",
))]
#[doc(hidden)]
pub fn run_batch(
    paths: Vec<PathBuf>,
    mut trash_one: impl FnMut(&Path) -> Result<(), String>,
) -> Result<(), TrashError> {
    let mut succeeded = Vec::new();
    let mut failed = Vec::new();
    for path in paths {
        match trash_one(&path) {
            Ok(()) => succeeded.push(path),
            Err(reason) => failed.push(TrashFailure { path, reason }),
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(TrashError::Batch { succeeded, failed })
    }
}

/// Formats a FreeDesktop Trash v1.0 `.trashinfo` file body using percent-encoded raw path bytes
/// and local wall-clock time (or an explicit UTC offset in seconds for deterministic tests).
#[cfg(any(
    all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ),
    test,
    feature = "test-hooks",
))]
#[doc(hidden)]
pub fn format_trashinfo(path_bytes: &[u8], epoch_ms: i64, offset_secs: Option<i32>) -> String {
    let encoded = super::percent_encode_path_bytes(path_bytes);
    let lt = match offset_secs {
        Some(off) => rune_core::LocalTime::at_offset(epoch_ms, off),
        None => rune_core::LocalTime::at(epoch_ms),
    };
    format!(
        "[Trash Info]\nPath={encoded}\nDeletionDate={:04}-{:02}-{:02}T{:02}:{:02}:{:02}\n",
        lt.year, lt.month, lt.day, lt.hour, lt.minute, lt.second
    )
}
