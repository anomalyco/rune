//! Public process-wide RAII sleep-inhibition API ([`KeepAwakeGuard`]).

use std::fmt;

#[cfg(all(target_os = "linux", feature = "dbus"))]
use super::linux;
#[cfg(target_os = "macos")]
use super::macos;
#[cfg(target_os = "windows")]
use super::win32;

/// Which level of idle sleep a [`KeepAwakeGuard`] prevents while held.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KeepAwakeScope {
    /// Prevent idle **system** sleep while allowing the display to dim, turn off, and lock
    /// normally.
    ///
    /// Suitable for builds, downloads, indexing, local servers, and background agent runs. Holds
    /// remain active even when all windows are hidden, minimized, or closed.
    ///
    /// - **macOS:** IOKit `kIOPMAssertionTypePreventUserIdleSystemSleep`
    ///   (`"PreventUserIdleSystemSleep"`).
    /// - **Windows:** `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)` (without
    ///   `ES_DISPLAY_REQUIRED`) on a dedicated process-wide worker thread so guards can be
    ///   acquired and dropped from any thread.
    /// - **Linux (`dbus` feature):** `systemd-logind` `org.freedesktop.login1.Manager.Inhibit`
    ///   with `what = "sleep"` and `mode = "block"`, falling back to the XDG desktop portal
    ///   `org.freedesktop.portal.Inhibit` (`suspend` flag, `4`) in sandboxes or on non-systemd
    ///   systems.
    /// - **Android, iOS, web (`wasm32`), and Linux without `dbus`:** unsupported; returns
    ///   [`KeepAwakeError::Unsupported`].
    System,
    /// Prevent idle **display** (and system) sleep.
    ///
    /// Shares independent reference counts with [`Self::System`] and with window-scoped
    /// [`App::keep_awake`](crate::App::keep_awake): dropping the last `Display` hold while a
    /// `System` hold remains downgrades cleanly to system-only inhibition without dropping
    /// system sleep protection.
    ///
    /// - **macOS:** IOKit `kIOPMAssertionTypePreventUserIdleDisplaySleep`
    ///   (`"PreventUserIdleDisplaySleep"`).
    /// - **Windows:** `SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED)`
    ///   on the shared worker thread.
    /// - **Linux (`dbus` feature):** D-Bus `org.freedesktop.ScreenSaver.Inhibit`, falling back
    ///   to `org.freedesktop.portal.Inhibit` (`suspend | idle` flags, `12`). For Wayland
    ///   surface-bound `zwp_idle_inhibit_manager_v1` display inhibition while a window is shown,
    ///   use [`App::keep_awake`](crate::App::keep_awake).
    /// - **Android, iOS, web (`wasm32`), and Linux without `dbus`:** unsupported; returns
    ///   [`KeepAwakeError::Unsupported`].
    Display,
}

/// Error returned when a [`KeepAwakeGuard`] cannot be acquired.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum KeepAwakeError {
    /// The current platform (or crate feature set) does not provide a standalone sleep inhibitor
    /// for the requested [`KeepAwakeScope`].
    Unsupported(String),
    /// The platform power manager rejected the hold or its worker could not be started.
    Failed(String),
}

impl fmt::Display for KeepAwakeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(why) => write!(f, "keep_awake unsupported: {why}"),
            Self::Failed(why) => write!(f, "keep_awake failed: {why}"),
        }
    }
}

impl std::error::Error for KeepAwakeError {}

/// Returns whether [`KeepAwakeGuard::acquire`] has a compiled platform backend for `scope` on
/// the current target and feature set.
///
/// Returns `true` on macOS, Windows, and Linux with the `dbus` feature enabled; returns `false`
/// on Android, iOS, web (`wasm32`), Linux without `dbus`, and other targets without a standalone
/// sleep-inhibition backend.
///
/// Even when this returns `true`, acquiring or maintaining a hold on Linux depends on
/// `org.freedesktop.login1`, `org.freedesktop.ScreenSaver`, or `org.freedesktop.portal.Inhibit`
/// being reachable at runtime (those fail soft on the background D-Bus worker without blocking
/// the caller).
pub const fn keep_awake_supported(scope: KeepAwakeScope) -> bool {
    let _ = scope;
    cfg!(any(
        target_os = "macos",
        target_os = "windows",
        all(target_os = "linux", feature = "dbus"),
    ))
}

#[derive(Default)]
#[allow(dead_code)] // Variants hold RAII platform guards for their Drop impls.
#[doc(hidden)] pub enum GuardInner {
    #[default]
    Released,
    #[cfg(target_os = "macos")]
    Mac(macos::MacGuard),
    #[cfg(target_os = "windows")]
    Win32(win32::Win32Guard),
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    Linux(linux::LinuxGuard),
}

/// Thread-safe (`Send + Sync`) RAII lease that inhibits idle system or display sleep until
/// [`release`](Self::release) is called or the guard is dropped.
///
/// Unlike [`App::keep_awake`](crate::App::keep_awake) (which is per-window, display-level, and
/// released whenever the window hides), `KeepAwakeGuard` can be acquired from any thread with or
/// without a running [`App`](crate::App) and stays engaged while windows are minimized, hidden,
/// or closed.
///
/// Multiple `System` and `Display` guards may overlap concurrently with independent reference
/// counts. Releasing the last `Display` hold while a `System` hold is still alive downgrades
/// cleanly to system-only inhibition. All holds release automatically if the process exits.
///
/// ```no_run
/// use rune::KeepAwakeGuard;
///
/// let _guard = KeepAwakeGuard::system("Compiling workspace")?;
/// // The computer stays awake while the display may dim, turn off, and lock normally.
/// # Ok::<(), rune::KeepAwakeError>(())
/// ```
#[must_use = "dropping KeepAwakeGuard immediately releases the sleep-inhibition hold"]
pub struct KeepAwakeGuard {
    scope: KeepAwakeScope,
    active: bool,
    inner: GuardInner,
}

impl fmt::Debug for KeepAwakeGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeepAwakeGuard")
            .field("scope", &self.scope)
            .field("active", &self.active)
            .finish()
    }
}

impl KeepAwakeGuard {
    /// Acquires a sleep-inhibition lease for `scope` with a human-readable `reason` shown by OS
    /// power diagnostics (for example `pmset -g assertions` on macOS or `systemd-inhibit --list`
    /// on Linux). Empty reasons fall back to a short default label.
    pub fn acquire(scope: KeepAwakeScope, reason: impl AsRef<str>) -> Result<Self, KeepAwakeError> {
        let inner = acquire_inner(scope, reason.as_ref())?;
        Ok(Self { scope, active: true, inner })
    }

    /// Acquires a system-only sleep-inhibition lease ([`KeepAwakeScope::System`]), allowing the
    /// display to dim, turn off, and lock normally.
    pub fn system(reason: impl AsRef<str>) -> Result<Self, KeepAwakeError> {
        Self::acquire(KeepAwakeScope::System, reason)
    }

    /// Acquires a display (and system) sleep-inhibition lease ([`KeepAwakeScope::Display`]).
    pub fn display(reason: impl AsRef<str>) -> Result<Self, KeepAwakeError> {
        Self::acquire(KeepAwakeScope::Display, reason)
    }

    /// Returns the inhibition scope requested when this guard was created.
    pub const fn scope(&self) -> KeepAwakeScope {
        self.scope
    }

    /// Returns `true` while this guard has not yet been released via [`Self::release`].
    pub const fn is_active(&self) -> bool {
        self.active
    }

    /// Releases this guard's hold immediately. Idempotent: calling more than once is a no-op.
    pub fn release(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        self.inner = GuardInner::Released;
    }
}

impl Drop for KeepAwakeGuard {
    fn drop(&mut self) {
        self.release();
    }
}

#[allow(clippy::needless_return)]
fn acquire_inner(scope: KeepAwakeScope, reason: &str) -> Result<GuardInner, KeepAwakeError> {
    #[cfg(target_os = "macos")]
    {
        return macos::MacGuard::acquire_scope(scope, reason)
            .map(GuardInner::Mac)
            .map_err(KeepAwakeError::Failed);
    }
    #[cfg(target_os = "windows")]
    {
        let _ = reason;
        return win32::Win32Guard::acquire_scope(scope)
            .map(GuardInner::Win32)
            .map_err(|err| KeepAwakeError::Failed(err.to_owned()));
    }
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    {
        let app = crate::app::app_id().unwrap_or("rune");
        return linux::LinuxGuard::acquire_scope(scope, app, reason)
            .map(GuardInner::Linux)
            .map_err(|err| KeepAwakeError::Failed(err.to_owned()));
    }
    #[cfg(all(target_os = "linux", not(feature = "dbus")))]
    {
        let _ = (scope, reason);
        return Err(KeepAwakeError::Unsupported(
            "Linux sleep inhibition requires the `dbus` crate feature".to_owned(),
        ));
    }
    #[cfg(target_os = "android")]
    {
        let _ = (scope, reason);
        return Err(KeepAwakeError::Unsupported(
            "Android does not provide a standalone system-only sleep inhibitor without WAKE_LOCK service setup".to_owned(),
        ));
    }
    #[cfg(target_os = "ios")]
    {
        let _ = (scope, reason);
        return Err(KeepAwakeError::Unsupported(
            "iOS does not support standalone system-only sleep inhibition outside background execution modes".to_owned(),
        ));
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (scope, reason);
        return Err(KeepAwakeError::Unsupported(
            "web browsers do not expose a system-only sleep inhibitor; use App::keep_awake for Screen Wake Lock".to_owned(),
        ));
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "windows",
        target_os = "linux",
        target_os = "android",
        target_os = "ios",
        target_arch = "wasm32",
    )))]
    {
        let _ = (scope, reason);
        Err(KeepAwakeError::Unsupported(
            "standalone sleep inhibition is not supported on this platform".to_owned(),
        ))
    }
}
