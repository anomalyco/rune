//! Pure macOS launch-policy decisions: `.app` bundle detection from an executable path and
//! whether `launch::begin` runs its pre-`NSApplication.shared` parallel warm-up path.

use std::path::{Path, PathBuf};

/// The `.app` bundle an executable at `<bundle>.app/Contents/MacOS/<exe>` belongs to.
///
/// Matches macOS's standard application bundle layout (case-insensitive `.app` extension for
/// APFS/HFS+ volumes, preserving non-ASCII and symlinked paths as reported by
/// `std::env::current_exe`).
pub(crate) fn bundle_of(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent().filter(|p| p.file_name().is_some_and(|n| n == "MacOS"))?;
    let bundle = macos.parent().filter(|p| p.file_name().is_some_and(|n| n == "Contents"))?.parent()?;
    bundle
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("app"))
        .then(|| bundle.to_path_buf())
}

/// Whether `launch::begin` should run its pre-`NSApplication.shared` parallel launch work
/// (raising the task role and spawning background CoreGraphics/AppKit/CoreText threads).
///
/// - `plain_env` (`RUNE_LAUNCH_PLAIN` set) always selects the plain main-thread path.
/// - Bundled `.app` launches (`is_bundled == true`) keep the fast parallel launch path
///   whether or not `has_app_icon` is set (Launch Services already registered the bundle and
///   its Dock tile before `main`).
/// - Bare executables (`is_bundled == false`, such as `target/debug/<exe>`) always take the
///   plain main-thread path regardless of `has_app_icon`: on macOS 27, racing
///   `NSApplication.shared` on a non-bundled process can permanently break Dock icon
///   registration even for `set_app_icon` calls made after launch.
pub(crate) fn should_parallel_launch(is_bundled: bool, has_app_icon: bool, plain_env: bool) -> bool {
    let _ = has_app_icon;
    !plain_env && is_bundled
}

#[cfg(test)]
#[path = "launch_policy_tests.rs"]
mod tests;
