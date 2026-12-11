//! What a window's taskbar button says about the work behind it: a progress state and a count
//! badge, set with [`crate::WindowHandle::set_taskbar`], and a bounded flash for something that
//! needs the person ([`crate::WindowHandle::flash`]).
//!
//! Windows draws both on the window's taskbar button (`ITaskbarList3`): the progress bar under it,
//! and the badge as an overlay icon over its corner. Explorer animates an indeterminate bar
//! itself, so a window showing work wakes no more than one showing nothing. Nothing is made
//! until the first call that shows something: a window that never sets a state never starts
//! the taskbar's COM object. Explorer restarting gives every window a new button; each gets
//! its state again.
//!
//! macOS shows the badge on the Dock icon, for the app as a whole: by default the saturating sum
//! of its windows' counts (`NSDockTile.badgeLabel`), or an app-wide override set via
//! [`set_app_badge`] that persists across window open and close (including after the last window
//! closes); the Dock has no progress bar, so progress shows nothing there.
//!
//! Linux emits `com.canonical.Unity.LauncherEntry` `Update(app_uri, properties)` signals on the
//! session D-Bus (when the `dbus` feature is enabled), supported by GNOME Dash-to-Dock / Ubuntu
//! Dock, KDE Plasma Task Manager, Cinnamon, and Plank. Counts are summed per resolved
//! `application://<desktop-id>.desktop` URI, progress selects the highest active priority
//! (`None < Busy < Paused < Error`, with `Error` also setting `urgent = true`), closing a window
//! subtracts its contribution, and closing the last window publishes cleared visibility flags.
//! Call [`set_linux_desktop_id`] to override the desktop entry ID when it differs from
//! [`crate::set_app_id`], and [`set_linux_multiprocess_aggregation`] to opt into queued-name
//! cross-process aggregation across separate processes sharing one `.desktop` entry. Without the
//! `dbus` feature, a desktop ID, or a reachable session bus, Linux calls degrade safely to a no-op.

#[cfg(all(target_os = "linux", feature = "dbus"))]
mod dbus;
#[cfg(any(test, target_os = "linux"))]
pub(crate) mod linux;
#[cfg(any(test, target_os = "macos"))]
pub(crate) mod macos;
#[cfg(any(test, all(target_os = "linux", feature = "dbus")))]
mod peer;
#[cfg(any(test, target_arch = "wasm32"))]
pub(crate) mod web;

/// The bar under a window's taskbar button.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TaskbarProgress {
    /// No bar.
    #[default]
    None,
    /// Work runs with no known end: Windows' indeterminate bar.
    Busy,
    /// Work waits on the person: a full amber bar.
    Paused,
    /// Work failed: a full red bar.
    Error,
}

/// A window's taskbar state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Taskbar {
    pub(crate) progress: TaskbarProgress,
    /// The count shown, 0 for none, and what a screen reader says for it.
    pub(crate) badge: (u32, String),
}

impl Taskbar {
    pub fn new() -> Self { Self::default() }

    pub fn progress(mut self, progress: TaskbarProgress) -> Self {
        self.progress = progress;
        self
    }

    /// A count over the button's corner (above 9 it reads "9+"); 0 shows none. `description` is
    /// what the taskbar tells a screen reader, such as "2 sessions need you".
    pub fn badge(mut self, count: u32, description: impl Into<String>) -> Self {
        self.badge = (count, if count == 0 { String::new() } else { description.into() });
        self
    }

    pub fn count(&self) -> u32 { self.badge.0 }
    pub fn shown_progress(&self) -> TaskbarProgress { self.progress }
}

/// Overrides the process-wide Linux `.desktop` entry ID used for `com.canonical.Unity.LauncherEntry`
/// updates (`application://<desktop-id>.desktop`). Accepts bare IDs or `.desktop` filenames (a
/// single trailing `.desktop` suffix is stripped, so IDs that themselves end in `.desktop` — such
/// as `ai.opencode.desktop` for `ai.opencode.desktop.desktop` — should pass the full filename
/// `"ai.opencode.desktop.desktop"` here, or rely on [`crate::set_app_id`] which preserves the full
/// app ID). Passing an empty or whitespace-only string clears the override so windows fall back to
/// [`crate::set_app_id`]. Explicit per-window overrides (`App::app_id` / `WindowSpec::app_id`) take
/// precedence over this value.
///
/// No-op on non-Linux platforms or when Rune is built without the `dbus` feature.
pub fn set_linux_desktop_id(id: impl Into<String>) {
    let id = id.into();
    #[cfg(target_os = "linux")]
    linux::set_desktop_id(&id);
    #[cfg(not(target_os = "linux"))]
    let _ = id;
}

/// Enables (`true`) or disables (`false`, the default) cross-process D-Bus badge aggregation on
/// Linux for separate processes sharing one `.desktop` entry.
///
/// When enabled, processes queue for a deterministic session-bus coordinator name scoped to the
/// normalized desktop ID. The primary owner aggregates its local windows with remote peers'
/// reported counts, progress, and urgency, and publishes the combined `LauncherEntry.Update`
/// signal. If the owner exits or crashes, D-Bus promotes the next queued process automatically and
/// surviving peers re-report their contributions.
///
/// No-op on non-Linux platforms or when Rune is built without the `dbus` feature.
pub fn set_linux_multiprocess_aggregation(enabled: bool) {
    #[cfg(target_os = "linux")]
    linux::set_multiprocess_aggregation(enabled);
    #[cfg(not(target_os = "linux"))]
    let _ = enabled;
}

/// Errors returned by [`set_app_badge`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AppBadgeError {
    /// The current platform or browser does not support an app-wide badge.
    Unsupported,
    /// [`set_app_badge`] was called off the macOS main thread.
    NotMainThread,
    /// AppKit's shared `NSApplication` instance has not been initialized yet.
    NoApplication,
}

impl std::fmt::Display for AppBadgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported => f.write_str("app-wide badge is unsupported on this platform"),
            Self::NotMainThread => f.write_str("set_app_badge must be called on the main thread"),
            Self::NoApplication => f.write_str("NSApplication has not been initialized yet"),
        }
    }
}

impl std::error::Error for AppBadgeError {}

/// Sets or clears an app-wide icon badge without requiring a window handle.
///
/// - **macOS:** sets or clears an app-wide Dock badge override on the main thread:
///   - `Some(n)` with `n > 0` displays `n` on the Dock icon and overrides per-window counts from
///     [`crate::WindowHandle::set_taskbar`], persisting as windows open or close (including after
///     the last window closes while the app keeps running).
///   - `Some(0)` hides the Dock badge even while windows report non-zero taskbar counts.
///   - `None` clears the app-wide override and immediately restores the live per-window aggregate.
///   Requires the main thread ([`AppBadgeError::NotMainThread`]) and an already initialized
///   `NSApplication` ([`AppBadgeError::NoApplication`]); it never creates a plain `NSApplication`
///   ahead of Rune's event loop.
/// - **Web (`wasm32`):** calls the browser Badging API (`navigator.setAppBadge(n)` for `Some(n)`
///   with `n > 0`, `navigator.clearAppBadge()` for `None` and `Some(0)`), returning
///   [`AppBadgeError::Unsupported`] when the browser does not expose the Badging API.
/// - **Elsewhere:** returns [`AppBadgeError::Unsupported`].
#[cfg_attr(not(any(target_os = "macos", target_arch = "wasm32")), allow(unused_variables))]
pub fn set_app_badge(count: Option<u32>) -> Result<(), AppBadgeError> {
    #[cfg(target_os = "macos")]
    {
        macos::set_app_badge(count)
    }
    #[cfg(target_arch = "wasm32")]
    {
        web::set_app_badge(count)
    }
    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    {
        Err(AppBadgeError::Unsupported)
    }
}

/// Dispatches `WindowHandle::set_taskbar` to the active desktop platform backend.
#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
pub(crate) fn apply_to_window(window: &winit::window::Window, state: Taskbar) {
    #[cfg(target_os = "windows")]
    crate::platform::win32::taskbar::set(window, state);
    #[cfg(target_os = "macos")]
    macos::set_window_count(u64::from(window.id()), state.count());
    #[cfg(target_os = "linux")]
    linux::set(u64::from(window.id()), state);
}

/// Removes a closed or released window's badge contribution from the platform taskbar/Dock
/// aggregator.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn remove_window(window: &winit::window::Window) {
    #[cfg(target_os = "macos")]
    macos::remove_window(u64::from(window.id()));
    #[cfg(target_os = "linux")]
    linux::remove(u64::from(window.id()));
}
