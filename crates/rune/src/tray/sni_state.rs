//! Pure state machines and signal-deduplication rules for the Linux StatusNotifierItem backend
//! (`sni.rs`).
//!
//! Kept free of D-Bus handles so every transition compiles and runs under unit tests on all
//! platforms.

use super::{DbusMenu, TrayItem, primary_click_opens_menu};

/// ARGB32 icon bitmaps in network byte order (`(width, height, argb_bytes)`), matching
/// `org.kde.StatusNotifierItem.IconPixmap`.
pub(super) type SniPixmaps = Vec<(i32, i32, Vec<u8>)>;

/// Signal sent to the StatusNotifierItem D-Bus worker after a [`SniModel`] update changed
/// observable state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SniSignal {
    LayoutUpdated { item_is_menu_changed: bool },
    NewToolTip,
    NewIcon,
    NewTitle,
}

/// Pure StatusNotifierItem model shared between the caller API and the D-Bus service interfaces.
///
/// Each setter compares the incoming value against the stored state and returns `None` when
/// nothing changed so no-op updates emit no D-Bus signals and keep the menu revision unchanged.
pub(super) struct SniModel {
    #[cfg_attr(not(all(target_os = "linux", feature = "dbus")), allow(dead_code))]
    pub(super) id: String,
    pub(super) title: String,
    pub(super) tooltip: String,
    pub(super) icon_name: String,
    pub(super) pixmaps: SniPixmaps,
    pub(super) menu: DbusMenu,
    pub(super) menu_on_primary_click: bool,
    #[cfg_attr(not(all(target_os = "linux", feature = "dbus")), allow(dead_code))]
    pub(super) token: Option<String>,
    pub(super) host: HostState,
}

impl SniModel {
    pub(super) fn item_is_menu(&self) -> bool {
        primary_click_opens_menu(self.menu_on_primary_click, !self.menu.is_empty())
    }

    pub(super) fn set_menu(&mut self, menu: Vec<TrayItem>) -> Option<SniSignal> {
        let was_menu = self.item_is_menu();
        if !self.menu.update(menu) {
            return None;
        }
        Some(SniSignal::LayoutUpdated { item_is_menu_changed: was_menu != self.item_is_menu() })
    }

    pub(super) fn set_tooltip(&mut self, tooltip: String) -> Option<SniSignal> {
        if self.tooltip == tooltip {
            return None;
        }
        self.tooltip = tooltip;
        Some(SniSignal::NewToolTip)
    }

    pub(super) fn set_pixmaps(&mut self, pixmaps: SniPixmaps) -> Option<SniSignal> {
        if self.pixmaps == pixmaps {
            return None;
        }
        self.pixmaps = pixmaps;
        Some(SniSignal::NewIcon)
    }

    pub(super) fn set_icon_name(&mut self, icon_name: String) -> Option<SniSignal> {
        if self.icon_name == icon_name {
            return None;
        }
        self.icon_name = icon_name;
        Some(SniSignal::NewIcon)
    }

    pub(super) fn set_title(&mut self, title: String) -> Option<SniSignal> {
        if self.title == title {
            return None;
        }
        self.title = title;
        Some(SniSignal::NewTitle)
    }
}

/// Pure StatusNotifierItem host-visibility rule: the icon is shown if and only if
/// `org.kde.StatusNotifierWatcher` is currently owned on the session bus and reports at least
/// one registered host (`IsStatusNotifierHostRegistered == true`).
pub(super) fn host_shown_from_state(watcher_on_bus: bool, host_registered: bool) -> bool {
    watcher_on_bus && host_registered
}

/// Lifecycle state of the Linux `org.kde.StatusNotifierWatcher` host-visibility probe.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum HostState {
    /// Initial watcher registration and `IsStatusNotifierHostRegistered` query have not resolved
    /// yet.
    #[default]
    Unknown,
    /// Resolved visibility reported via [`super::Tray::host_shown`].
    Resolved(bool),
}

/// Inputs advancing [`HostState`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HostInput {
    /// No service owns `org.kde.StatusNotifierWatcher` on the session bus (initially or after
    /// `NameOwnerChanged` with an empty `new_owner`).
    WatcherAbsent,
    /// `org.kde.StatusNotifierWatcher` is owned on the bus and `IsStatusNotifierHostRegistered`
    /// evaluated to `host_registered`.
    WatcherQueried { host_registered: bool },
    /// `org.kde.StatusNotifierWatcher` emitted `StatusNotifierHostRegistered`.
    HostRegistered,
    /// `org.kde.StatusNotifierWatcher` emitted `StatusNotifierHostUnregistered` and re-querying
    /// `IsStatusNotifierHostRegistered` did not succeed.
    HostUnregistered,
}

impl HostState {
    /// Returns the resolved visibility, or `None` while the initial probe is still pending.
    pub(super) fn host_shown(self) -> Option<bool> {
        match self {
            Self::Unknown => None,
            Self::Resolved(shown) => Some(shown),
        }
    }

    /// Applies `input` and returns `Some(shown)` only when the resolved `Option<bool>` changes
    /// (including the first `None -> Some(shown)` transition).
    pub(super) fn apply(&mut self, input: HostInput) -> Option<bool> {
        let shown = match input {
            HostInput::WatcherAbsent => host_shown_from_state(false, false),
            HostInput::WatcherQueried { host_registered } => {
                host_shown_from_state(true, host_registered)
            }
            HostInput::HostRegistered => host_shown_from_state(true, true),
            HostInput::HostUnregistered => host_shown_from_state(true, false),
        };
        let next = Self::Resolved(shown);
        if *self == next {
            None
        } else {
            *self = next;
            Some(shown)
        }
    }
}

/// Classifies an `org.freedesktop.DBus.NameOwnerChanged` `(name, old_owner, new_owner)` signal.
///
/// Returns `Some(true)` when a non-empty owner holds `expected`, `Some(false)` when `expected`
/// lost its owner, or `None` when `name` refers to a different bus name.
pub(super) fn classify_watcher_owner_change(
    name: &str,
    new_owner: &str,
    expected: &str,
) -> Option<bool> {
    (name == expected).then_some(!new_owner.is_empty())
}

#[cfg(test)]
#[path = "sni_state_tests.rs"]
mod tests;
