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
//! macOS shows the badge on the Dock icon, for the app as a whole: the sum of its windows'
//! counts (`NSDockTile.badgeLabel`); the Dock has no progress bar, so progress shows nothing there.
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
#[cfg(any(test, all(target_os = "linux", feature = "dbus")))]
mod peer;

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
/// updates (`application://<desktop-id>.desktop`). Accepts bare IDs or names ending in `.desktop`.
/// Passing an empty or whitespace-only string clears the override so windows fall back to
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

/// Dispatches `WindowHandle::set_taskbar` to the active desktop platform backend.
#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
pub(crate) fn apply_to_window(window: &winit::window::Window, state: Taskbar) {
    #[cfg(target_os = "windows")]
    crate::platform::win32::taskbar::set(window, state);
    #[cfg(target_os = "macos")]
    crate::platform::macos::dock_badge(window, state.count());
    #[cfg(target_os = "linux")]
    linux::set(u64::from(window.id()), state);
}
