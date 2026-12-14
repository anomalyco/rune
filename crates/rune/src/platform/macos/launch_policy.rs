//! Pure macOS launch-policy decisions: `.app` bundle detection from an executable path,
//! whether the app activates at launch (`LaunchActivation`), whether `launch::begin` runs its
//! pre-`NSApplication.shared` parallel warm-up path, and whether the first window initializes
//! inside `applicationWillFinishLaunching:` instead of waiting for
//! `applicationDidFinishLaunching:`.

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
/// (spawning background CoreGraphics/AppKit/CoreText threads).
///
/// Plain main-thread launch is the default for **both** bundled `.app` apps and bare
/// executables: calling `CGMainDisplayID` (opening SkyLight's WindowServer connection before
/// AppKit registers with Launch Services), `+[NSImage imageWithSystemSymbolName:]` (touching
/// AppKit off the main thread before `NSApplication.shared`), and `CTFontCreateUIFontForLanguage`
/// concurrently with `NSApplication.sharedApplication` can permanently break Dock communication
/// on macOS 27 — losing custom Dock icons on bare executables and leaving bundled `.app` apps
/// permanently flagged "Application Not Responding / Force Quit" with missing
/// `applicationDockMenu:` items even across `killall Dock`.
///
/// - `plain_env` (`RUNE_LAUNCH_PLAIN` set) always forces the plain main-thread path.
/// - `parallel_env` (`RUNE_LAUNCH_PARALLEL` set) explicitly opts bundled `.app` launches
///   back into parallel warm-up for benchmarking or bisection; bare executables always stay on
///   the plain path.
pub(crate) fn should_parallel_launch(is_bundled: bool, plain_env: bool, parallel_env: bool) -> bool {
    !plain_env && parallel_env && is_bundled
}

/// Like [`should_parallel_launch`], additionally requiring `warm_launch` (a regular,
/// non-windowless app opening a window at startup) so windowless or accessory launches never
/// spawn the SF Symbols / CoreText / CoreGraphics warm-up threads even when
/// `RUNE_LAUNCH_PARALLEL` is set.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn should_parallel_launch_for(
    is_bundled: bool,
    plain_env: bool,
    parallel_env: bool,
    warm_launch: bool,
) -> bool {
    warm_launch && should_parallel_launch(is_bundled, plain_env, parallel_env)
}

/// Whether `launch::begin` should promote the main thread and task to foreground scheduling
/// (`TASK_FOREGROUND_APPLICATION` + `QOS_CLASS_USER_INTERACTIVE`) synchronously before
/// `NSApplication.shared`.
///
/// Runs for every activating non-accessory launch (both bundled `.app` and unbundled binaries)
/// even when [`should_parallel_launch`] is `false`: promoting the task role and main-thread QoS
/// on the main thread makes zero off-thread AppKit or SkyLight calls, keeping `main()`, storage
/// startup, GPU prewarm, and early `NSApplication.shared` off Apple Silicon efficiency cores
/// (`TASK_DEFAULT_APPLICATION`). `launch::settle` demotes the role back 1 second later if the
/// app stayed inactive (`open -g`, `open -j`, or focus taken elsewhere).
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) const fn should_promote_foreground(_is_bundled: bool, takes_activation: bool) -> bool {
    takes_activation
}

/// Pure policy decision for [`should_init_before_finish_launching`].
///
/// - Accessory apps (`accessory == true`) never initialize before `finishLaunching`.
/// - `after_launch_env` (`RUNE_WINDOW_AFTER_LAUNCH` set) always keeps post-launch init.
/// - Unbundled executables (`is_bundled == false`) initialize inside
///   `applicationWillFinishLaunching:` by default (winit promotes the process to
///   `NSApplicationActivationPolicy::Regular` before dispatching `Init` + `Resumed`, while
///   activation still waits for `applicationDidFinishLaunching:`), overlapping window creation
///   and Frame 0 with `-[NSApplication finishLaunching]`.
/// - Bundled `.app` apps (`is_bundled == true`) keep post-launch `applicationDidFinishLaunching:`
///   ordering by default so Launch Services and Dock handoff finish on macOS 27 before delegate
///   hooks (`applicationDockMenu:`, `applicationShouldHandleReopen:`,
///   `applicationShouldTerminate:`) and the first window initialize; `before_launch_env`
///   (`RUNE_WINDOW_BEFORE_LAUNCH` set) explicitly opts bundled `.app` launches back into
///   `applicationWillFinishLaunching:` for benchmarking or bisection.
pub(crate) const fn should_init_before_finish_launching_for(
    is_bundled: bool,
    accessory: bool,
    after_launch_env: bool,
    before_launch_env: bool,
) -> bool {
    !accessory && !after_launch_env && (!is_bundled || before_launch_env)
}

/// Whether the macOS event loop should dispatch `NewEvents(Init)` and `Resumed` inside
/// `applicationWillFinishLaunching:` instead of `applicationDidFinishLaunching:`.
pub(crate) fn should_init_before_finish_launching(
    accessory: bool,
    after_launch_env: bool,
    before_launch_env: bool,
) -> bool {
    let is_bundled = std::env::current_exe().ok().is_some_and(|exe| bundle_of(&exe).is_some());
    should_init_before_finish_launching_for(
        is_bundled,
        accessory,
        after_launch_env,
        before_launch_env,
    )
}

/// macOS launch-activation settings derived before constructing winit's `EventLoop`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LaunchActivation {
    /// Whether the app stays inactive at launch (no foreground scheduling role elevation and
    /// `with_activate_ignoring_other_apps(false)` so AppKit does not activate the app or
    /// steal focus from the frontmost application).
    pub(crate) inactive: bool,
    /// Whether to configure `ActivationPolicy::Accessory` and suppress winit's default menu
    /// bar (omitting the Dock icon and app menu). Only set for `App::accessory()` /
    /// `RunOptions { accessory: true }`; `App::open_inactive()` and `RUNE_OPEN_INACTIVE`
    /// preserve the regular Dock icon and default menu bar.
    pub(crate) accessory_policy: bool,
    /// Whether to configure `ActivationPolicy::Prohibited` (`--inspect-background`) so neither
    /// launch nor in-app window focus calls can activate the app or steal foreground focus.
    pub(crate) prohibited_policy: bool,
}

impl LaunchActivation {
    /// Resolves macOS launch activation from `App::accessory()`, `App::open_inactive()`, and
    /// the `RUNE_OPEN_INACTIVE` environment override.
    pub(crate) const fn resolve(
        accessory: bool,
        open_inactive: bool,
        open_inactive_env: bool,
    ) -> Self {
        Self {
            inactive: accessory || open_inactive || open_inactive_env,
            accessory_policy: accessory,
            prohibited_policy: false,
        }
    }

    /// Applies opt-in `--inspect-background` activation lock (`ActivationPolicy::Prohibited`).
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub(crate) const fn with_inspect_background(self, background: bool) -> Self {
        if background {
            Self {
                inactive: true,
                accessory_policy: false,
                prohibited_policy: true,
            }
        } else {
            self
        }
    }

    /// Whether the app takes foreground activation at launch (`launch::begin`).
    pub(crate) const fn takes_activation(self) -> bool {
        !self.inactive
    }

    /// Value to pass to winit's `EventLoopBuilderExtMacOS::with_activate_ignoring_other_apps`.
    pub(crate) const fn activate_ignoring_other_apps(self) -> bool {
        !self.inactive
    }
}

#[cfg(test)]
#[path = "launch_policy_tests.rs"]
mod tests;
