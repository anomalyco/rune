//! Operations on a live tray icon.

use super::{Tray, TrayError, TrayEvent, TrayIcon, TrayItem, TraySpec, validate_icon};
#[cfg(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows"))]
use super::native;
#[cfg(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows"))]
use std::sync::Arc;

impl Tray {
    pub fn new(spec: TraySpec, on_event: impl Fn(TrayEvent) + Send + Sync + 'static) -> Result<Self, TrayError> {
        validate_icon(&spec.icon)?;
        #[cfg(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows"))]
        { native::Native::new(spec, Arc::new(on_event)).map(|native| Self { native }) }
        #[cfg(not(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows")))]
        { let _ = (spec, on_event); Err(TrayError::Unsupported) }
    }
    /// Takes the XDG activation token delivered with the currently running [`TrayEvent::Menu`]
    /// callback on Linux Wayland StatusNotifierItem hosts, if the host provided one.
    ///
    /// Call this synchronously inside the [`Tray::new`] callback while handling [`TrayEvent::Menu`]
    /// (no [`Tray`] handle is needed, so the token can be forwarded alongside the menu item id to
    /// another thread). Each token is returned at most once and is always consumed when the menu
    /// click fires, even if the callback does not read it, so a later [`TrayEvent::Activate`] never
    /// receives a stale token. Returns `None` outside a menu-click callback, when no token was
    /// provided, and on macOS, Windows, and other platforms.
    pub fn take_activation_token() -> Option<String> {
        #[cfg(all(target_os = "linux", feature = "dbus"))]
        { super::take_menu_activation_token() }
        #[cfg(not(all(target_os = "linux", feature = "dbus")))]
        { None }
    }
    pub fn set_menu(&self, menu: Vec<TrayItem>) {
        #[cfg(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows"))]
        self.native.set_menu(menu);
        #[cfg(not(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows")))]
        let _ = menu;
    }
    pub fn set_tooltip(&self, tooltip: impl Into<String>) {
        #[cfg(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows"))]
        self.native.set_tooltip(tooltip.into());
        #[cfg(not(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows")))]
        let _ = tooltip;
    }

    /// Updates the tray item's accessibility label without adding visible text beside the icon.
    ///
    /// Pass an empty string to clear it. Callable from any thread.
    ///
    /// - macOS: updates `NSStatusBarButton`'s `accessibilityLabel` (passing `None` when empty)
    ///   and keeps the icon image's `accessibilityDescription` in sync across future
    ///   [`Tray::set_icon`] calls.
    /// - Windows: used as the notification icon's tooltip text (which Narrator reads) while
    ///   [`Tray::set_tooltip`] is empty; a non-empty tooltip takes precedence.
    /// - Linux StatusNotifierItem and other platforms: no-op (hosts read `Title` and `ToolTip`).
    ///
    /// ```no_run
    /// use rune::{Tray, TrayIcon, TraySpec};
    ///
    /// let icon = TrayIcon::rgba(32, 32, vec![255; 32 * 32 * 4]).template(true);
    /// let tray = Tray::new(TraySpec::new("dev.rune.app", "App", icon), |_| {}).unwrap();
    /// tray.set_accessibility_label("Agent unavailable");
    /// ```
    pub fn set_accessibility_label(&self, label: impl Into<String>) {
        #[cfg(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows"))]
        self.native.set_accessibility_label(label.into());
        #[cfg(not(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows")))]
        let _ = label;
    }

    /// Replaces the tray icon while running, without recreating the tray item.
    ///
    /// Validates that `icon` holds `width × height × 4` RGBA bytes (and non-zero dimensions on
    /// macOS and Windows) before updating the platform backend.
    ///
    /// ```no_run
    /// use rune::{Tray, TrayIcon, TraySpec};
    ///
    /// let icon = TrayIcon::rgba(32, 32, vec![255; 32 * 32 * 4]);
    /// let tray = Tray::new(TraySpec::new("dev.rune.app", "App", icon), |_| {}).unwrap();
    /// let alert = TrayIcon::rgba(32, 32, vec![255, 64, 64, 255].repeat(32 * 32));
    /// tray.set_icon(alert).unwrap();
    /// ```
    pub fn set_icon(&self, icon: TrayIcon) -> Result<(), TrayError> {
        validate_icon(&icon)?;
        #[cfg(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows"))]
        { self.native.set_icon(icon) }
        #[cfg(not(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows")))]
        { let _ = icon; Ok(()) }
    }

    /// Updates the Freedesktop icon theme name (`IconName`) on Linux StatusNotifierItem hosts
    /// and emits `NewIcon`. Pass an empty string to fall back to the pixel icon set by
    /// [`TraySpec::new`] or [`Tray::set_icon`]. No-op on macOS, Windows, and other platforms.
    ///
    /// ```no_run
    /// use rune::{Tray, TrayIcon, TraySpec};
    ///
    /// let icon = TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4]);
    /// let tray = Tray::new(TraySpec::new("dev.rune.app", "App", icon), |_| {}).unwrap();
    /// tray.set_icon_name("network-transmit-receive-symbolic");
    /// ```
    pub fn set_icon_name(&self, name: impl Into<String>) {
        #[cfg(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows"))]
        self.native.set_icon_name(name.into());
        #[cfg(not(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows")))]
        let _ = name;
    }

    /// Updates the tray item's live title text.
    ///
    /// - macOS: sets the `NSStatusBarButton` title beside the icon using the menu-bar font with
    ///   monospaced digits; an empty string returns the button to icon-only.
    /// - Linux: updates the StatusNotifierItem `Title` property and emits `NewTitle`.
    /// - Windows and other platforms: no-op.
    ///
    /// ```no_run
    /// use rune::{Tray, TrayIcon, TraySpec};
    ///
    /// let icon = TrayIcon::rgba(32, 32, vec![255; 32 * 32 * 4]).template(true);
    /// let tray = Tray::new(TraySpec::new("dev.rune.app", "App", icon), |_| {}).unwrap();
    /// tray.set_title("42%");
    /// ```
    pub fn set_title(&self, title: impl Into<String>) {
        #[cfg(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows"))]
        self.native.set_title(title.into());
        #[cfg(not(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows")))]
        let _ = title;
    }

    /// Holds the tray item's pressed highlight, for apps that open their own popover window
    /// from [`TrayEvent::Activate`] and want the item to look active until it closes.
    ///
    /// - macOS: calls `NSStatusBarButton::highlight` on the main thread (dispatching to the main
    ///   queue off it) and sets it again after [`Tray::set_icon`], [`Tray::set_title`] and clicks
    ///   (primary clicks, context menus, and empty-menu right-clicks), which would otherwise clear
    ///   it. Called on the main thread, it also applies
    ///   the latest value once more on the next main-queue turn, so a call from the
    ///   [`TrayEvent::Activate`] callback outlasts the button's own unhighlight when its click
    ///   tracking ends.
    /// - Windows, Linux and other platforms: no-op.
    ///
    /// ```no_run
    /// use rune::{Tray, TrayIcon, TraySpec};
    ///
    /// let icon = TrayIcon::rgba(32, 32, vec![255; 32 * 32 * 4]).template(true);
    /// let tray = Tray::new(TraySpec::new("dev.rune.app", "App", icon), |_| {}).unwrap();
    /// tray.set_highlighted(true); // popover opened
    /// tray.set_highlighted(false); // popover closed
    /// ```
    pub fn set_highlighted(&self, highlighted: bool) {
        #[cfg(target_os = "macos")]
        self.native.set_highlighted(highlighted);
        #[cfg(not(target_os = "macos"))]
        let _ = highlighted;
    }

    /// Returns the tray icon's screen bounding rectangle as `[x, y, width, height]` in physical
    /// desktop pixels (top-left origin, matching [`AppHandle::set_position`](crate::AppHandle::set_position)
    /// and [`Display::position`](crate::Display::position)), or `None` when unavailable.
    ///
    /// - macOS: converts the `NSStatusBarButton` frame to physical desktop pixels on the main
    ///   thread (off the main thread, returns the last main-thread reading without blocking).
    /// - Windows: queries `Shell_NotifyIconGetRect`.
    /// - Linux StatusNotifierItem and other platforms: returns `None`.
    ///
    /// ```no_run
    /// use rune::{Tray, TrayIcon, TraySpec};
    ///
    /// let icon = TrayIcon::rgba(32, 32, vec![255; 32 * 32 * 4]);
    /// let tray = Tray::new(TraySpec::new("dev.rune.app", "App", icon), |_| {}).unwrap();
    /// if let Some([x, y, w, h]) = tray.rect() {
    ///     let _ = (x, y, w, h);
    /// }
    /// ```
    pub fn rect(&self) -> Option<[i32; 4]> {
        #[cfg(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows"))]
        { self.native.rect() }
        #[cfg(not(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows")))]
        { None }
    }

    /// Returns whether a system tray host is currently showing the icon, or `None` while unknown.
    ///
    /// - Linux (`dbus` feature): `None` until the initial `org.kde.StatusNotifierWatcher`
    ///   registration and `IsStatusNotifierHostRegistered` query completes, then `Some(true)` when
    ///   a watcher is on the session bus with a registered host and `Some(false)` otherwise.
    ///   Subsequent changes also fire [`TrayEvent::HostChanged`].
    /// - Windows: `Some(true)` once `Shell_NotifyIconW(NIM_ADD, ...)` succeeds, or `Some(false)`
    ///   while waiting for Explorer (`TaskbarCreated`). Transitions fire [`TrayEvent::HostChanged`].
    /// - macOS: always `Some(true)` (the `NSStatusItem` is registered synchronously in
    ///   [`Tray::new`]).
    /// - Other platforms: `None`.
    ///
    /// ```no_run
    /// use rune::{Tray, TrayIcon, TraySpec};
    ///
    /// let icon = TrayIcon::rgba(32, 32, vec![255; 32 * 32 * 4]);
    /// let tray = Tray::new(TraySpec::new("dev.rune.app", "App", icon), |_| {}).unwrap();
    /// if tray.host_shown() == Some(false) {
    ///     // No tray host is showing the icon; keep a window open as fallback.
    /// }
    /// ```
    pub fn host_shown(&self) -> Option<bool> {
        #[cfg(any(all(target_os = "linux", feature = "dbus"), target_os = "windows"))]
        { self.native.host_shown() }
        #[cfg(target_os = "macos")]
        { Some(true) }
        #[cfg(not(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows")))]
        { None }
    }
}
