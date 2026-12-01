//! Pure macOS launch-policy decisions: `.app` bundle detection from an executable path,
//! whether `launch::begin` runs its pre-`NSApplication.shared` parallel warm-up path, and
//! whether the first window initializes inside `applicationWillFinishLaunching:` instead of
//! waiting for `applicationDidFinishLaunching:`.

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

/// Whether `launch::begin` should run its pre-`NSApplication.shared` parallel warm-up path
/// (raising the task role and spawning background CoreGraphics/AppKit/CoreText threads).
///
/// Plain main-thread launch is the default for **both** bundled `.app` apps and bare
/// executables: calling `CGMainDisplayID` (opening SkyLight's WindowServer connection before
/// AppKit registers with Launch Services), `+[NSImage imageWithSystemSymbolName:]` (touching
/// AppKit off the main thread before `NSApplication.shared`), `CTFontCreateUIFontForLanguage`,
/// and `task_policy_set(TASK_FOREGROUND_APPLICATION)` concurrently with
/// `NSApplication.sharedApplication` can permanently break Dock communication on macOS 27 —
/// losing custom Dock icons on bare executables and leaving bundled `.app` apps permanently
/// flagged "Application Not Responding / Force Quit" with missing `applicationDockMenu:` items
/// even across `killall Dock`.
///
/// - `plain_env` (`RUNE_LAUNCH_PLAIN` set) always forces the plain main-thread path.
/// - `parallel_env` (`RUNE_LAUNCH_PARALLEL` set) explicitly opts bundled `.app` launches
///   back into parallel warm-up for benchmarking or bisection; bare executables always stay on
///   the plain path.
pub(crate) fn should_parallel_launch(is_bundled: bool, plain_env: bool, parallel_env: bool) -> bool {
    !plain_env && parallel_env && is_bundled
}

/// Whether the macOS event loop should dispatch `NewEvents(Init)` and `Resumed` inside
/// `applicationWillFinishLaunching:` instead of `applicationDidFinishLaunching:`.
///
/// Waiting for `applicationDidFinishLaunching:` is the default so the first window, Metal
/// surface, Core Animation flush, delegate hooks (`applicationDockMenu:`,
/// `applicationShouldHandleReopen:`, `applicationShouldTerminate:`), and winit's running
/// state all begin only after `-[NSApplication finishLaunching]` completes Launch Services and
/// Dock handoff.
///
/// - Accessory apps (`accessory == true`) never initialize before `finishLaunching`.
/// - `after_launch_env` (`RUNE_WINDOW_AFTER_LAUNCH` set) always keeps post-launch init.
/// - `before_launch_env` (`RUNE_WINDOW_BEFORE_LAUNCH` set) explicitly opts non-accessory
///   bundled launches back into `applicationWillFinishLaunching:` init for benchmarking or
///   bisection.
pub(crate) fn should_init_before_finish_launching(
    accessory: bool,
    after_launch_env: bool,
    before_launch_env: bool,
) -> bool {
    !accessory && !after_launch_env && before_launch_env
}

#[cfg(test)]
#[path = "launch_policy_tests.rs"]
mod tests;
