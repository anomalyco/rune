//! Pure process-level policy deciding whether the self-updater may start.
//!
//! Suppresses background self-updating in headless runs and isolated scratch-root (`RUNE_DIRS_ROOT`)
//! or windowed harness sessions unless the caller explicitly opts in.

#![forbid(unsafe_code)]

/// Process-level inputs deciding whether the self-updater may start and run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StartInputs {
    /// True when the application is running headless.
    pub headless: bool,
    /// True when `RUNE_DIRS_ROOT` redirects all app folders into an isolated scratch root.
    pub rooted: bool,
    /// True when `--harness-writes` is present in argv (honoured only under `rooted`).
    pub harness_writes: bool,
    /// True when the run explicitly opts in to running the updater under a scratch root or
    /// harness window (e.g. a debug-only custom feed override or an explicit harness allow flag).
    pub opt_in: bool,
}

/// Why the self-updater is enabled or suppressed for this process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Normal user run (neither headless nor rooted): updater runs unchanged.
    Normal,
    /// Headless run: updater never starts, even if an opt-in env var is set.
    Headless,
    /// Windowed harness run (`--harness-writes` + `RUNE_DIRS_ROOT`) without explicit opt-in.
    HarnessWindowSuppressed,
    /// Isolated scratch-root run (`RUNE_DIRS_ROOT` without `--harness-writes`) without opt-in.
    ScratchRootSuppressed,
    /// Scratch-root or harness-window run that explicitly opted in to running the updater.
    OptedIn,
}

impl Decision {
    /// True when the updater service may start, check, download, install, or show dialogs.
    pub const fn allowed(self) -> bool {
        matches!(self, Self::Normal | Self::OptedIn)
    }
}

/// Pure decision function for whether the self-updater may run in this process.
pub const fn decide(input: StartInputs) -> Decision {
    if input.headless {
        return Decision::Headless;
    }
    if !input.rooted {
        return Decision::Normal;
    }
    if input.opt_in {
        return Decision::OptedIn;
    }
    if input.harness_writes {
        return Decision::HarnessWindowSuppressed;
    }
    Decision::ScratchRootSuppressed
}

fn non_empty(v: Option<&str>) -> Option<&str> {
    v.map(str::trim).filter(|s| !s.is_empty())
}

/// Pure helper evaluating whether environment overrides explicitly opt in to running the updater
/// inside a scratch-root or harness window.
///
/// - `allow_harness_updates == Some("1")` opts in on any build (debug or signed release), without
///   altering feed URLs or signature verification.
/// - `update_feed` (and legacy `release_url` when `accepts_legacy_release_url` is true) opt in
///   only on debug builds (`debug_assertions == true`).
pub fn opt_in_active(
    debug_assertions: bool,
    accepts_legacy_release_url: bool,
    update_feed: Option<&str>,
    release_url: Option<&str>,
    allow_harness_updates: Option<&str>,
) -> bool {
    if non_empty(allow_harness_updates) == Some("1") {
        return true;
    }
    if !debug_assertions {
        return false;
    }
    non_empty(update_feed).is_some()
        || (accepts_legacy_release_url && non_empty(release_url).is_some())
}

/// Win32 `ERROR_SUCCESS` (`0`): `GetCurrentPackageFullName` succeeded with package identity.
pub const WIN32_ERROR_SUCCESS: u32 = 0;
/// Win32 `ERROR_INSUFFICIENT_BUFFER` (`122`): `GetCurrentPackageFullName` reported a packaged
/// process whose full name exceeds the caller's zero-length probe buffer.
pub const WIN32_ERROR_INSUFFICIENT_BUFFER: u32 = 122;
/// Win32 `APPMODEL_ERROR_NO_PACKAGE` (`15700`): `GetCurrentPackageFullName` reported that the
/// current process has no MSIX/AppX package identity.
pub const APPMODEL_ERROR_NO_PACKAGE: u32 = 15_700;

/// Classifies a Win32 return code from `GetCurrentPackageFullName(&mut 0, null)` as externally
/// managed (`true`) or a normal unpackaged install (`false`).
///
/// - `APPMODEL_ERROR_NO_PACKAGE` (`15700`) returns `false` (unpackaged).
/// - `ERROR_SUCCESS` (`0`) and `ERROR_INSUFFICIENT_BUFFER` (`122`) return `true` (MSIX/AppX).
/// - Any other error code fails safe and returns `true` so self-update stays dormant when package
///   identity cannot be ruled out.
pub const fn is_windows_package_managed_status(code: u32) -> bool {
    code != APPMODEL_ERROR_NO_PACKAGE
}
