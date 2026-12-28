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
#[doc(hidden)] pub fn bundle_of(exe: &Path) -> Option<PathBuf> {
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
#[doc(hidden)] pub fn should_parallel_launch(is_bundled: bool, plain_env: bool, parallel_env: bool) -> bool {
    !plain_env && parallel_env && is_bundled
}

/// Like [`should_parallel_launch`], additionally requiring `warm_launch` (a regular,
/// non-windowless app opening a window at startup) so windowless or accessory launches never
/// spawn the SF Symbols / CoreText / CoreGraphics warm-up threads even when
/// `RUNE_LAUNCH_PARALLEL` is set.
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn should_parallel_launch_for(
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
/// (`TASK_DEFAULT_APPLICATION`). `launch::settle` keeps the foreground role across active continuous frames,
/// scrolling, `after_presented` chains, and `RUNE_PERF=1` probes, and demotes back once inactive
/// at idle rest (`open -g`, `open -j`, or after motion stops).
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const fn should_promote_foreground(_is_bundled: bool, takes_activation: bool) -> bool {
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
#[doc(hidden)] pub const fn should_init_before_finish_launching_for(
    is_bundled: bool,
    accessory: bool,
    after_launch_env: bool,
    before_launch_env: bool,
) -> bool {
    !accessory && !after_launch_env && (!is_bundled || before_launch_env)
}

/// Whether the macOS event loop should dispatch `NewEvents(Init)` and `Resumed` inside
/// `applicationWillFinishLaunching:` instead of `applicationDidFinishLaunching:`.
#[doc(hidden)] pub fn should_init_before_finish_launching(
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
#[doc(hidden)] pub struct LaunchActivation {
    /// Whether the app stays inactive at launch (no foreground scheduling role elevation and
    /// `with_activate_ignoring_other_apps(false)` so AppKit does not activate the app or
    /// steal focus from the frontmost application).
    #[doc(hidden)] pub inactive: bool,
    /// Whether to configure `ActivationPolicy::Accessory` and suppress winit's default menu
    /// bar (omitting the Dock icon and app menu). Only set for `App::accessory()` /
    /// `RunOptions { accessory: true }`; `App::open_inactive()` and `RUNE_OPEN_INACTIVE`
    /// preserve the regular Dock icon and default menu bar.
    #[doc(hidden)] pub accessory_policy: bool,
    /// Whether to configure `ActivationPolicy::Prohibited` (`--inspect-background`) so neither
    /// launch nor in-app window focus calls can activate the app or steal foreground focus.
    #[doc(hidden)] pub prohibited_policy: bool,
}

impl LaunchActivation {
    /// Resolves macOS launch activation from `App::accessory()`, `App::open_inactive()`, and
    /// the `RUNE_OPEN_INACTIVE` environment override.
    #[doc(hidden)] pub const fn resolve(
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
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub const fn with_inspect_background(self, background: bool) -> Self {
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

    /// Starts an incoming live-handover replacement inactive and with
    /// `ActivationPolicy::Accessory` so no second Dock icon appears before Frame 1 is drawn.
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub const fn with_handover_incoming(self, incoming: bool) -> Self {
        if incoming && !self.prohibited_policy {
            Self {
                inactive: true,
                accessory_policy: true,
                prohibited_policy: false,
            }
        } else {
            self
        }
    }

    /// Whether the app takes foreground activation at launch (`launch::begin`).
    #[doc(hidden)] pub const fn takes_activation(self) -> bool {
        !self.inactive
    }

    /// Value to pass to winit's `EventLoopBuilderExtMacOS::with_activate_ignoring_other_apps`.
    #[doc(hidden)] pub const fn activate_ignoring_other_apps(self) -> bool {
        !self.inactive
    }
}

/// Snapshot of live process activity used to decide whether an inactive macOS process should keep
/// its launch foreground scheduling role (`TASK_FOREGROUND_APPLICATION` +
/// `QOS_CLASS_USER_INTERACTIVE`) across active motion instead of demoting onto efficiency cores.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct LaunchActivity {
    /// At least one window is currently active (`!host.idle`, scrolling, or pending
    /// `after_presented`) on either GPU or CPU rendering paths.
    #[doc(hidden)] pub has_active_windows: bool,
    /// Process was launched with `RUNE_PERF=1` performance measurement enabled.
    #[doc(hidden)] pub perf_probe: bool,
}

impl LaunchActivity {
    /// Whether the process currently has active continuous presentation or benchmark work that
    /// must remain on Apple Silicon performance cores even while unfocused.
    #[inline]
    #[doc(hidden)] pub const fn keeps_foreground_qos(self) -> bool {
        self.has_active_windows || self.perf_probe
    }
}

/// Whether `RUNE_PERF` requests keeping performance-core QoS active (`RUNE_PERF=1`).
#[inline]
#[doc(hidden)] pub fn perf_probe_enabled(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| v.trim() == "1")
}

/// Explicit lifecycle state for macOS launch foreground scheduling promotion
/// (`TASK_FOREGROUND_APPLICATION` + `QOS_CLASS_USER_INTERACTIVE`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum LaunchRoleState {
    /// Launch did not raise task role or main-thread QoS.
    #[default]
    Unraised,
    /// Launch promoted foreground scheduling and is waiting for AppKit to finish launching.
    Raised,
    /// One-shot post-launch grace check (`1 s`) has been armed; suppresses duplicate timers.
    Checking,
    /// App stayed inactive after launch, but at least one active window or `RUNE_PERF=1`
    /// deferred demotion until idle rest (`GiveBackUnused` / `GiveBackAll` / `Unseen` with no
    /// remaining active windows).
    DeferredUntilRest,
    /// App became active (`NSRunningApplication::isActive()`): AppKit owns the foreground role.
    KeptForeground,
    /// Prior task role (`TASK_DEFAULT_APPLICATION`) and main-thread QoS were restored once
    /// inactive and idle.
    Demoted,
}

impl LaunchRoleState {
    /// Whether launch-promoted scheduling still awaits a post-launch or idle-rest decision.
    #[inline]
    #[doc(hidden)] pub const fn is_pending(self) -> bool {
        matches!(self, Self::Raised | Self::Checking | Self::DeferredUntilRest)
    }
}

/// Events driving [`LaunchRoleState`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum LaunchRoleEvent {
    /// `promote_foreground()` raised Mach task role and/or main-thread QoS.
    Promoted,
    /// Event-loop turn observed `!launching()` (AppKit finished launching).
    LaunchFinished,
    /// One-shot post-launch grace check (`1 s` after `LaunchFinished`), revalidated on the main
    /// thread with current AppKit activation and per-window activity.
    PostLaunchCheck {
        is_active: bool,
        activity: LaunchActivity,
    },
    /// A window entered idle or unseen rest (`GiveBackUnused`, `GiveBackAll`, or `RestEvent::Unseen`),
    /// revalidated on the main thread after removing that window from the active set.
    IdleRest {
        is_active: bool,
        activity: LaunchActivity,
    },
}

/// Side effect returned by [`step_launch_role`] for `platform::macos::launch` to execute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum LaunchRoleEffect {
    /// Arm the one-shot post-launch grace check (`1 s` after AppKit finishes launching).
    ArmPostLaunchCheck,
    /// Restore prior Mach task role (`TASK_DEFAULT_APPLICATION`) and main-thread QoS on the main
    /// thread.
    Demote,
}

/// Pure transition function for [`LaunchRoleState`].
///
/// - Never demotes an active app (`is_active == true` transitions to [`LaunchRoleState::KeptForeground`]).
/// - Never demotes an inactive app while any window is active or `RUNE_PERF=1` is set
///   (`PostLaunchCheck` transitions to [`LaunchRoleState::DeferredUntilRest`]).
/// - Demotes cleanly once inactive with no active windows remaining: either at `PostLaunchCheck`
///   (for static/windowless inactive launches or windows that already closed before the 1 s grace)
///   or on `IdleRest` once the last active window rests or goes unseen.
#[doc(hidden)] pub fn step_launch_role(
    state: &mut LaunchRoleState,
    event: LaunchRoleEvent,
) -> crate::machine::Effects<LaunchRoleEffect> {
    use crate::machine::Effects;
    use LaunchRoleEffect as Eff;
    use LaunchRoleEvent as Ev;
    use LaunchRoleState as St;

    match (*state, event) {
        (St::Unraised, Ev::Promoted) => {
            *state = St::Raised;
            Effects::none()
        }
        (St::Raised, Ev::LaunchFinished) => {
            *state = St::Checking;
            Effects::one(Eff::ArmPostLaunchCheck)
        }
        (St::Checking, Ev::PostLaunchCheck { is_active: true, .. })
        | (St::DeferredUntilRest, Ev::IdleRest { is_active: true, .. }) => {
            *state = St::KeptForeground;
            Effects::none()
        }
        (St::Checking, Ev::PostLaunchCheck { is_active: false, activity }) => {
            if activity.keeps_foreground_qos() {
                *state = St::DeferredUntilRest;
                Effects::none()
            } else {
                *state = St::Demoted;
                Effects::one(Eff::Demote)
            }
        }
        (St::DeferredUntilRest, Ev::IdleRest { is_active: false, activity }) => {
            if activity.keeps_foreground_qos() {
                Effects::none()
            } else {
                *state = St::Demoted;
                Effects::one(Eff::Demote)
            }
        }
        // Ignore stale, duplicate, or pre-grace idle notifications (`Raised`/`Checking` wait for
        // `PostLaunchCheck` so AppKit finishes launch activation before any demotion).
        _ => Effects::none(),
    }
}
