//! A system tray icon with a native menu (including nested submenus and display-only shortcut
//! hints): StatusNotifierItem and `com.canonical.dbusmenu` over
//! zbus on Linux, `NSStatusBar` / `NSStatusItem` on macOS, and `Shell_NotifyIcon` on its own
//! hidden top-level window on Windows. By default a primary click sends [`TrayEvent::Activate`]
//! and a secondary click (or Control-click on macOS, or keyboard `WM_CONTEXTMENU` on Windows)
//! sends [`TrayEvent::MenuOpened`] before opening the menu, whose picks send [`TrayEvent::Menu`];
//! [`TraySpec::menu_on_primary_click`] opts into opening the menu on a primary click whenever the
//! menu is non-empty. Dropping the [`Tray`] removes the icon.
//!
//! Linux and Windows run each tray on its own thread, so it needs no event loop of the app's
//! and answers while the app's window is closed. On macOS [`Tray::new`] must run on the main
//! thread (and works while every window is hidden, including in an accessory app), while
//! [`Tray::set_menu`], [`Tray::set_tooltip`], [`Tray::set_accessibility_label`],
//! [`Tray::set_icon`], [`Tray::set_icon_name`], [`Tray::set_title`], [`Tray::set_highlighted`],
//! [`Tray::rect`] and dropping [`Tray`] may happen from any thread.
//!
//! Linux shows the icon only where a tray host runs (KDE, waybar, most bars; GNOME needs an
//! extension). Without one, [`Tray::new`] still succeeds and the icon appears once a host
//! starts; call [`Tray::host_shown`] or listen for [`TrayEvent::HostChanged`] to tell whether a
//! host currently displays it. On Windows, if initial registration fails while Explorer is
//! unavailable, the hidden top-level window stays alive and registers automatically once
//! `TaskbarCreated` arrives. The Linux backend needs the default `dbus` feature.
use std::path::PathBuf;
#[cfg(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows"))]
use std::sync::Arc;

use crate::Shortcut;

/// Maximum submenu nesting depth honored across all tray backends.
///
/// Depth `0` is the root menu; a submenu at depth `MAX_SUBMENU_DEPTH` renders empty and omits
/// deeper descendants. `16` keeps `com.canonical.dbusmenu`'s `(ia{sv}av)` wire layout within the
/// D-Bus specification's container nesting limits (32 struct/array, 64 total).
#[cfg_attr(
    not(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows", test)),
    allow(dead_code)
)]
pub(super) const MAX_SUBMENU_DEPTH: usize = 16;

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[path = "tray/sni.rs"]
mod native;
#[cfg(target_os = "macos")]
#[path = "tray/macos.rs"]
mod native;
#[cfg(target_os = "windows")]
#[path = "tray/win32.rs"]
mod native;
#[cfg(any(all(target_os = "linux", feature = "dbus"), test))]
#[path = "tray/dbusmenu.rs"]
mod dbusmenu;
#[cfg(any(all(target_os = "linux", feature = "dbus"), test))]
use dbusmenu::{DBUSMENU_ROOT, DbusMenu, DbusMenuValue};
#[cfg(test)]
use dbusmenu::{dbusmenu_label, dbusmenu_shortcut};
#[cfg(any(all(target_os = "linux", feature = "dbus"), test))]
#[path = "tray/sni_state.rs"]
mod sni_state;
#[cfg(any(target_os = "windows", test))]
#[path = "tray/win32_state.rs"]
mod win32_state;
#[cfg(any(target_os = "macos", test))]
#[path = "tray/file_drop.rs"]
mod file_drop;

#[path = "tray/icon.rs"]
mod icon;
pub use icon::TrayIcon;
#[cfg(test)]
use icon::{MAX_PNG_SIDE, scaled_icon_size};
#[cfg(target_os = "macos")]
use icon::TrayBitmapRef;
#[cfg(any(target_os = "windows", test))]
use icon::select_bitmap_for_size;
use icon::validate_icon;

#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TrayItem {
    /// `id` comes back in [`TrayEvent::Menu`] when it's picked.
    Action { id: String, label: String, enabled: bool },
    /// A toggleable menu item with a checkmark. `id` comes back in [`TrayEvent::Menu`] when it's
    /// picked; update the checked state by calling [`Tray::set_menu`] with the new items.
    ///
    /// Drawn with a native checkmark on macOS (`NSMenuItem.state`), Windows (`MF_CHECKED`), and
    /// Linux (`com.canonical.dbusmenu` `toggle-type = "checkmark"`, `toggle-state = 0 | 1`).
    Check { id: String, label: String, enabled: bool, checked: bool },
    /// A titled submenu holding nested [`TrayItem`] entries. Picking an enabled descendant emits
    /// that item's `id` in [`TrayEvent::Menu`]; disabling a submenu prevents any descendant from
    /// firing. Nesting beyond the backend depth bound (`16` levels) renders an empty submenu.
    ///
    /// Drawn with a child `NSMenu` on macOS, `AppendMenuW(MF_POPUP)` on Windows, and
    /// `com.canonical.dbusmenu` `children-display = "submenu"` on Linux.
    Submenu { label: String, enabled: bool, items: Vec<TrayItem> },
    /// An [`Action`](Self::Action) or [`Check`](Self::Check) paired with a display-only keyboard
    /// shortcut hint set via [`TrayItem::key_equivalent`].
    ///
    /// Kept as a separate `#[non_exhaustive]` variant so existing `TrayItem::Action` and
    /// `TrayItem::Check` struct literals and exhaustive patterns stay source-compatible.
    #[non_exhaustive]
    KeyEquivalent { item: Box<TrayItem>, shortcut: Shortcut },
    Separator,
}

#[cfg_attr(
    not(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows", test)),
    allow(dead_code)
)]
pub(super) enum ResolvedTrayItem<'a> {
    Action {
        id: &'a str,
        label: &'a str,
        enabled: bool,
        shortcut: Option<&'a Shortcut>,
    },
    Check {
        id: &'a str,
        label: &'a str,
        enabled: bool,
        checked: bool,
        shortcut: Option<&'a Shortcut>,
    },
    Submenu {
        label: &'a str,
        enabled: bool,
        items: &'a [TrayItem],
    },
    Separator,
}

impl TrayItem {
    pub fn action(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self::Action { id: id.into(), label: label.into(), enabled: true }
    }

    /// Creates an enabled checkable menu item with initial `checked` state.
    ///
    /// ```
    /// use rune::TrayItem;
    ///
    /// let item = TrayItem::check("hud", "Show HUD", true);
    /// assert!(matches!(item, TrayItem::Check { enabled: true, checked: true, .. }));
    /// ```
    pub fn check(id: impl Into<String>, label: impl Into<String>, checked: bool) -> Self {
        Self::Check { id: id.into(), label: label.into(), enabled: true, checked }
    }

    /// Creates an enabled submenu containing `items`.
    ///
    /// ```
    /// use rune::TrayItem;
    ///
    /// let sub = TrayItem::submenu("Recent", [TrayItem::action("doc1", "Notes.md")]);
    /// assert!(matches!(sub, TrayItem::Submenu { enabled: true, .. }));
    /// ```
    pub fn submenu(
        label: impl Into<String>,
        items: impl IntoIterator<Item = TrayItem>,
    ) -> Self {
        Self::Submenu { label: label.into(), enabled: true, items: items.into_iter().collect() }
    }

    /// Attaches a display-only keyboard shortcut hint beside an [`Action`](Self::Action) or
    /// [`Check`](Self::Check) item, matching [`MenuItem::key_equivalent`](crate::MenuItem::key_equivalent)
    /// and [`PopupItem::key_equivalent`](crate::PopupItem::key_equivalent). Does not register a
    /// global hotkey. Calling it again replaces the previous shortcut; leaves
    /// [`Submenu`](Self::Submenu) and [`Separator`](Self::Separator) unchanged.
    ///
    /// - macOS: `NSMenuItem.keyEquivalent` and `keyEquivalentModifierMask`.
    /// - Windows: right-aligned shortcut text after `\t` (for example `"Quit\tCtrl+Q"`).
    /// - Linux: `com.canonical.dbusmenu` `shortcut` property (`aas`, e.g. `[["Control", "q"]]`).
    ///
    /// ```
    /// use rune::{Shortcut, TrayItem};
    ///
    /// let shortcut: Shortcut = "mod+q".parse().unwrap();
    /// let item = TrayItem::action("quit", "Quit").key_equivalent(shortcut.clone());
    /// assert_eq!(item.key_equivalent_shortcut(), Some(&shortcut));
    /// ```
    pub fn key_equivalent(self, shortcut: Shortcut) -> Self {
        let (inner, _) = self.unwrap_key_equivalent();
        match inner {
            Self::Action { .. } | Self::Check { .. } => {
                Self::KeyEquivalent { item: Box::new(inner), shortcut }
            }
            other => other,
        }
    }

    /// Returns the display-only keyboard shortcut hint attached with
    /// [`TrayItem::key_equivalent`], if any.
    pub fn key_equivalent_shortcut(&self) -> Option<&Shortcut> {
        match self.resolve() {
            ResolvedTrayItem::Action { shortcut, .. }
            | ResolvedTrayItem::Check { shortcut, .. } => shortcut,
            ResolvedTrayItem::Submenu { .. } | ResolvedTrayItem::Separator => None,
        }
    }

    /// Sets whether an [`Action`](Self::Action), [`Check`](Self::Check), or
    /// [`Submenu`](Self::Submenu) can be picked or opened. Preserves any attached
    /// [`key_equivalent`](Self::key_equivalent) and leaves [`Separator`](Self::Separator) unchanged.
    ///
    /// ```
    /// use rune::TrayItem;
    ///
    /// let item = TrayItem::check("hud", "Show HUD", true).enabled(false);
    /// assert!(matches!(item, TrayItem::Check { enabled: false, checked: true, .. }));
    /// ```
    pub fn enabled(self, enabled: bool) -> Self {
        let (inner, shortcut) = self.unwrap_key_equivalent();
        let updated = match inner {
            Self::Action { id, label, .. } => Self::Action { id, label, enabled },
            Self::Check { id, label, checked, .. } => Self::Check { id, label, enabled, checked },
            Self::Submenu { label, items, .. } => Self::Submenu { label, enabled, items },
            Self::Separator => Self::Separator,
            Self::KeyEquivalent { .. } => return inner,
        };
        match shortcut {
            Some(shortcut) => updated.key_equivalent(shortcut),
            None => updated,
        }
    }

    /// Sets the checked state of a menu item, converting [`Action`](Self::Action) into
    /// [`Check`](Self::Check) while keeping its id, label, enabled state, and any attached
    /// [`key_equivalent`](Self::key_equivalent). Leaves [`Submenu`](Self::Submenu) and
    /// [`Separator`](Self::Separator) unchanged.
    ///
    /// ```
    /// use rune::TrayItem;
    ///
    /// let item = TrayItem::check("mute", "Mute", false).checked(true);
    /// assert!(matches!(item, TrayItem::Check { checked: true, .. }));
    /// ```
    pub fn checked(self, checked: bool) -> Self {
        let (inner, shortcut) = self.unwrap_key_equivalent();
        let updated = match inner {
            Self::Action { id, label, enabled } | Self::Check { id, label, enabled, .. } => {
                Self::Check { id, label, enabled, checked }
            }
            Self::Submenu { .. } | Self::Separator => inner,
            Self::KeyEquivalent { .. } => return inner,
        };
        match shortcut {
            Some(shortcut) => updated.key_equivalent(shortcut),
            None => updated,
        }
    }

    fn unwrap_key_equivalent(mut self) -> (Self, Option<Shortcut>) {
        let mut outer = None;
        while let Self::KeyEquivalent { item, shortcut } = self {
            if outer.is_none() {
                outer = Some(shortcut);
            }
            self = *item;
        }
        (self, outer)
    }

    #[cfg_attr(
        not(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows", test)),
        allow(dead_code)
    )]
    pub(super) fn resolve(&self) -> ResolvedTrayItem<'_> {
        let mut current = self;
        let mut shortcut = None;
        while let Self::KeyEquivalent { item, shortcut: eq } = current {
            if shortcut.is_none() {
                shortcut = Some(eq);
            }
            current = item;
        }
        match current {
            Self::Action { id, label, enabled } => {
                ResolvedTrayItem::Action { id, label, enabled: *enabled, shortcut }
            }
            Self::Check { id, label, enabled, checked } => ResolvedTrayItem::Check {
                id,
                label,
                enabled: *enabled,
                checked: *checked,
                shortcut,
            },
            Self::Submenu { label, enabled, items } => {
                ResolvedTrayItem::Submenu { label, enabled: *enabled, items }
            }
            Self::Separator => ResolvedTrayItem::Separator,
            Self::KeyEquivalent { .. } => ResolvedTrayItem::Separator,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TrayEvent {
    /// The icon's primary click. `token` is the XDG activation token a Wayland tray host hands
    /// over with it, for showing a window with focus.
    Activate { token: Option<String> },
    /// The tray's context menu is about to open.
    ///
    /// Calling [`Tray::set_menu`] synchronously from this callback updates the items before the
    /// menu is shown on macOS, Windows, and Linux hosts that invoke `com.canonical.dbusmenu`
    /// `AboutToShow`.
    MenuOpened,
    /// A menu item's `id`.
    Menu(String),
    /// Whether a tray host is currently showing the icon resolved or changed.
    ///
    /// Emitted only when [`Tray::host_shown`] transitions to a new `Some(bool)` value (including
    /// the initial `None -> Some(bool)` resolution on Linux). On Windows, emitted when an icon
    /// transitions between pending and registered (for example after `TaskbarCreated`). Never
    /// emitted on macOS, where [`Tray::host_shown`] is `Some(true)` from construction.
    HostChanged(bool),
    /// Local files or folders dropped onto the tray icon (macOS opt-in via
    /// [`TraySpec::accept_file_drops`]). Emitted once per accepted drop without activating the app,
    /// opening a window, or reading file contents.
    FilesDropped(Vec<PathBuf>),
}

#[derive(Clone, Debug)]
#[cfg_attr(not(all(target_os = "linux", feature = "dbus")), allow(dead_code))]
pub struct TraySpec {
    /// A stable application id (Linux `Id`, macOS `NSStatusBarButton.accessibilityIdentifier`).
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) tooltip: String,
    pub(crate) icon_name: String,
    pub(crate) icon: TrayIcon,
    pub(crate) menu: Vec<TrayItem>,
    pub(crate) menu_on_primary_click: bool,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) accept_file_drops: bool,
}
impl TraySpec {
    pub fn new(id: impl Into<String>, title: impl Into<String>, icon: TrayIcon) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            tooltip: String::new(),
            icon_name: String::new(),
            icon,
            menu: Vec::new(),
            menu_on_primary_click: false,
            accept_file_drops: false,
        }
    }
    pub fn tooltip(mut self, tooltip: impl Into<String>) -> Self { self.tooltip = tooltip.into(); self }
    /// A freedesktop icon theme name (Linux `IconName`) a host may draw instead of the pixels.
    pub fn icon_name(mut self, name: impl Into<String>) -> Self { self.icon_name = name.into(); self }
    pub fn menu(mut self, menu: Vec<TrayItem>) -> Self { self.menu = menu; self }
    /// Opens the tray menu on a primary click while the menu is non-empty, instead of sending
    /// [`TrayEvent::Activate`].
    ///
    /// Off by default. When enabled and the menu has items, a primary click opens the native
    /// menu (on mouse-down on macOS, on button-up on Windows, and via `ItemIsMenu = true` on
    /// Linux StatusNotifierItem hosts). When the menu is empty, a primary click still sends
    /// [`TrayEvent::Activate`].
    pub fn menu_on_primary_click(mut self, enabled: bool) -> Self {
        self.menu_on_primary_click = enabled;
        self
    }
    /// Opts into accepting local file drops on the tray icon (macOS only), emitting
    /// [`TrayEvent::FilesDropped`]. Off by default; unsupported (no-op) on other platforms.
    pub fn accept_file_drops(mut self, enabled: bool) -> Self {
        self.accept_file_drops = enabled;
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TrayError { Unsupported, Backend(String) }
impl std::fmt::Display for TrayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self { Self::Unsupported => f.write_str("no system tray on this platform"), Self::Backend(e) => f.write_str(e) }
    }
}
impl std::error::Error for TrayError {}

/// Runs on the tray's thread (or the main thread on macOS); keep it short and hand work to the app.
#[cfg(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows"))]
pub(crate) type Handler = Arc<dyn Fn(TrayEvent) + Send + Sync>;

pub struct Tray {
    #[cfg(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows"))]
    native: native::Native,
}

/// Takes every tray icon off the notification area now, before a fast exit ends the process
/// (`crate::fast_exit`). Elsewhere the icon goes with the process: its D-Bus name (Linux) or
/// status item (macOS) ends when the connection does.
#[cfg(not(target_arch = "wasm32"))]
/// Removes every live tray icon at once without waiting for `Tray::drop` (called by fast exit
/// and by `Windows::exiting` before any background GPU warm-up drain wait so no tray icon
/// stays visible on screen after the user quits). Safe to call before `Tray::drop`.
pub(crate) fn remove_all() {
    #[cfg(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows"))]
    native::remove_all();
}

impl Tray {
    pub fn new(spec: TraySpec, on_event: impl Fn(TrayEvent) + Send + Sync + 'static) -> Result<Self, TrayError> {
        validate_icon(&spec.icon)?;
        #[cfg(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows"))]
        { native::Native::new(spec, Arc::new(on_event)).map(|native| Self { native }) }
        #[cfg(not(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows")))]
        { let _ = (spec, on_event); Err(TrayError::Unsupported) }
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

/// Escapes a tray menu label so Win32 `AppendMenuW` shows it literally: `&` would underline the
/// next character as a mnemonic, `\t` would start a right-aligned shortcut column, and `\0`
/// would truncate the wide string.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(super) fn win32_menu_label(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    for c in label.chars() {
        match c {
            '&' => out.push_str("&&"),
            '\t' => out.push(' '),
            '\0' => {}
            _ => out.push(c),
        }
    }
    out
}

/// Formats a Win32 tray menu label with an optional right-aligned shortcut hint after `\t`.
/// The base label escapes `&`, `\t`, and `\0` via [`win32_menu_label`]; the shortcut text uses
/// `Shortcut::menu_keycaps().join("+")` (matching `native_menu::win32::format_item_label`),
/// with interior NULs stripped.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(super) fn win32_menu_label_with_shortcut(label: &str, shortcut: Option<&Shortcut>) -> String {
    let mut base = win32_menu_label(label);
    if let Some(shortcut) = shortcut {
        let caps = shortcut.menu_keycaps();
        let mut wrote_any = false;
        for (i, cap) in caps.iter().enumerate() {
            if i > 0 {
                if !wrote_any {
                    base.push('\t');
                    wrote_any = true;
                }
                base.push('+');
            }
            if !cap.contains('\0') {
                if !cap.is_empty() {
                    if !wrote_any {
                        base.push('\t');
                        wrote_any = true;
                    }
                    base.push_str(cap);
                }
            } else {
                for ch in cap.chars().filter(|&c| c != '\0') {
                    if !wrote_any {
                        base.push('\t');
                        wrote_any = true;
                    }
                    base.push(ch);
                }
            }
        }
    }
    base
}

/// Encodes `text` as UTF-16 code units fitting in `max_units` without splitting a surrogate pair
/// or embedding interior NULs.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(super) fn truncate_utf16(text: &str, max_units: usize) -> Vec<u16> {
    let mut out = Vec::with_capacity(text.len().min(max_units));
    let mut buf = [0u16; 2];
    for c in text.chars() {
        if c == '\0' { continue; }
        let encoded = c.encode_utf16(&mut buf);
        if out.len() + encoded.len() > max_units { break; }
        out.extend_from_slice(encoded);
    }
    out
}

/// Builds the two bitmaps Win32 `CreateIcon` copies for a 32-bit icon: the 1-bit AND mask and the
/// BGRA colour. The mask's rows run top-down, each padded to a WORD (`((width + 15) / 16) * 2`
/// bytes), most significant bit first, with a bit set where the pixel is fully transparent.
/// `None` unless `rgba` holds exactly `width × height` pixels of a non-empty icon.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(super) fn win32_icon_bits(width: u32, height: u32, rgba: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let (w, h) = (usize::try_from(width).ok()?, usize::try_from(height).ok()?);
    if w == 0 || h == 0 || w.checked_mul(h)?.checked_mul(4)? != rgba.len() {
        return None;
    }
    let stride = w.div_ceil(16) * 2;
    let mut mask = vec![0u8; stride.checked_mul(h)?];
    let mut bgra = Vec::with_capacity(rgba.len());
    for (y, row) in rgba.chunks_exact(w * 4).enumerate() {
        for (x, p) in row.as_chunks::<4>().0.iter().enumerate() {
            bgra.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
            if p[3] == 0 {
                mask[y * stride + x / 8] |= 0x80 >> (x % 8);
            }
        }
    }
    Some((mask, bgra))
}

/// Computes the logical point size `(width, height)` for a macOS status-bar icon of pixel
/// dimensions `width × height` so its height matches `bar_thickness` while preserving aspect
/// ratio. Returns `None` for zero dimensions or non-positive/non-finite bar thickness.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(super) fn macos_icon_point_size(width: u32, height: u32, bar_thickness: f64) -> Option<(f64, f64)> {
    if width == 0 || height == 0 || !bar_thickness.is_finite() || bar_thickness <= 0.0 {
        return None;
    }
    let pt_w = (bar_thickness * f64::from(width)) / f64::from(height);
    pt_w.is_finite().then_some((pt_w, bar_thickness))
}

/// Resolves the logical point size `(width, height)` for a macOS `NSImage`: uses
/// `icon.point_size` when explicitly set, otherwise sizes the primary bitmap's aspect ratio to
/// `bar_thickness`.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(super) fn macos_resolved_point_size(icon: &TrayIcon, bar_thickness: f64) -> Option<(f64, f64)> {
    if let Some(size) = icon.point_size {
        let (w, h) = size.as_f64();
        return (w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0).then_some((w, h));
    }
    macos_icon_point_size(icon.width, icon.height, bar_thickness)
}

/// Converts a row of straight RGBA pixels into premultiplied RGBA pixels.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(super) fn premultiply_rgba(straight_rgba: &[u8], out: &mut [u8]) {
    crate::pixels::premultiply(straight_rgba, out);
}

/// What a macOS status-bar click should trigger.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MacClickAction {
    Activate,
    ShowMenu,
}

/// Whether a primary click on the tray icon opens the native menu instead of sending
/// [`TrayEvent::Activate`]. Holds only when `menu_on_primary_click` is enabled and the menu has
/// at least one item.
#[cfg_attr(
    not(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows", test)),
    allow(dead_code)
)]
pub(super) fn primary_click_opens_menu(menu_on_primary_click: bool, has_items: bool) -> bool {
    menu_on_primary_click && has_items
}

/// Resolves the Win32 `NOTIFYICONDATAW::szTip` text: a non-empty tooltip wins, otherwise falls
/// back to the accessibility label (which Narrator reads).
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(super) fn win32_resolved_tip<'a>(tooltip: &'a str, accessibility_label: &'a str) -> &'a str {
    if !tooltip.is_empty() { tooltip } else { accessibility_label }
}

/// Primary click activates; secondary click or Control-click opens the tray menu.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(super) fn classify_mac_click(is_right_button: bool, control_modifier: bool) -> MacClickAction {
    if is_right_button || control_modifier {
        MacClickAction::ShowMenu
    } else {
        MacClickAction::Activate
    }
}

/// Converts an AppKit bottom-up screen rectangle in logical points to top-down physical desktop
/// pixels `[x, y, width, height]` matching winit's `PhysicalPosition` / `AppHandle::set_position`.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(super) fn macos_screen_rect_to_physical(
    origin_x: f64,
    origin_y: f64,
    width: f64,
    height: f64,
    primary_screen_height: f64,
    scale: f64,
) -> Option<[i32; 4]> {
    if ![origin_x, origin_y, width, height, primary_screen_height, scale]
        .into_iter()
        .all(f64::is_finite)
        || width <= 0.0
        || height <= 0.0
        || primary_screen_height <= 0.0
        || scale <= 0.0
    {
        return None;
    }
    let top_y = primary_screen_height - origin_y - height;
    let x = (origin_x * scale).round();
    let y = (top_y * scale).round();
    let w = (width * scale).round();
    let h = (height * scale).round();
    if x < f64::from(i32::MIN)
        || x > f64::from(i32::MAX)
        || y < f64::from(i32::MIN)
        || y > f64::from(i32::MAX)
        || w <= 0.0
        || w > f64::from(i32::MAX)
        || h <= 0.0
        || h > f64::from(i32::MAX)
    {
        return None;
    }
    Some([x as i32, y as i32, w as i32, h as i32])
}

#[cfg(test)]
mod tests;
