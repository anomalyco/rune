//! Linux global menu bar export over `com.canonical.dbusmenu` v3 (KDE Plasma Wayland
//! `org_kde_kwin_appmenu` and X11 `_KDE_NET_WM_APPMENU_*` + `com.canonical.AppMenu.Registrar`).
//!
//! Planning, mnemonic label formatting (`_` escaping and CJK `(_X)` fallback), the
//! `com.canonical.dbusmenu` v3 tree model/differ (`dbusmenu`), and the 4-condition [`ExportState`]
//! visibility machine are pure Rust so they compile and run unit tests on every platform.

use std::sync::atomic::{AtomicBool, Ordering};

use super::plan::{AcceleratorEntry, chars_match_ci, group_named_menus, order_entries};
use super::{Description, EntryKind};
use crate::Shortcut;

#[doc(hidden)] pub mod dbusmenu;
#[cfg(all(target_os = "linux", feature = "dbus"))]
#[doc(hidden)] pub mod bus;
#[cfg(all(target_os = "linux", feature = "dbus"))]
#[doc(hidden)] pub mod imp;

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[doc(hidden)] pub use imp::{Native, shutdown};

/// Well-known session D-Bus name owned by an active global menu host (KDE Plasma AppMenu
/// applet, Vala Panel AppMenu, Unity).
#[doc(hidden)] pub const REGISTRAR_BUS_NAME: &str = "com.canonical.AppMenu.Registrar";

/// Maximum submenu nesting depth for `com.canonical.dbusmenu` `(ia{sv}av)` layouts, keeping wire
/// containers well within the D-Bus specification's nesting limits.
#[doc(hidden)] pub use super::MAX_SUBMENU_DEPTH;

/// Classifies an `org.freedesktop.DBus.NameOwnerChanged` `(name, old_owner, new_owner)` signal
/// for [`REGISTRAR_BUS_NAME`]. Returns `Some(true)` when owned, `Some(false)` when unowned, or
/// `None` for any other bus name.
#[doc(hidden)] pub fn classify_registrar_owner_change(name: &str, new_owner: &str) -> Option<bool> {
    (name == REGISTRAR_BUS_NAME).then_some(!new_owner.is_empty())
}

/// Pure 4-condition visibility state for Linux global menu export (`Cx::has_native_menubar`).
///
/// Every condition must hold simultaneously for [`Self::is_exported`] to return `true`:
/// 1. `has_menu`: the planned menu bar contains at least one named top-level menu.
/// 2. `bus_served`: the window's `com.canonical.dbusmenu` object is registered on a live session
///    D-Bus connection.
/// 3. `window_announced`: the window announced its `(service_name, object_path)` via Wayland
///    `org_kde_kwin_appmenu.set_address` or X11 `_KDE_NET_WM_APPMENU_*`.
/// 4. `registrar_owned`: `com.canonical.AppMenu.Registrar` currently has an owner on the session
///    bus. KWin always advertises `org_kde_kwin_appmenu_manager` even when no Global Menu applet
///    is added to a panel, so registrar ownership prevents hiding in-window fallback bars when no
///    global menu bar is visible.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct ExportState {
    pub has_menu: bool,
    pub bus_served: bool,
    pub window_announced: bool,
    pub registrar_owned: bool,
}

impl ExportState {
    #[inline]
    #[doc(hidden)] pub const fn is_exported(self) -> bool {
        self.has_menu && self.bus_served && self.window_announced && self.registrar_owned
    }
}

/// Lock-free per-window status shared between the UI thread and the `"rune-appmenu"` D-Bus
/// worker so bus disconnects immediately clear `bus_served` and `registrar_owned`.
#[derive(Default)]
#[doc(hidden)] pub struct WindowBusStatus {
    #[doc(hidden)] pub served: AtomicBool,
    #[doc(hidden)] pub registrar_owned: AtomicBool,
    #[doc(hidden)] pub disconnected: AtomicBool,
}

impl WindowBusStatus {
    #[doc(hidden)] pub fn set_served(&self, served: bool) {
        self.served.store(served, Ordering::Release);
    }

    #[doc(hidden)] pub fn set_registrar_owned(&self, owned: bool) {
        self.registrar_owned.store(owned, Ordering::Release);
    }

    /// Marks the D-Bus worker disconnected or exited, clearing `served` and `registrar_owned`
    /// immediately so `Cx::has_native_menubar()` drops back to `false`.
    #[doc(hidden)] pub fn mark_disconnected(&self) {
        self.served.store(false, Ordering::Release);
        self.registrar_owned.store(false, Ordering::Release);
        self.disconnected.store(true, Ordering::Release);
    }

    #[doc(hidden)] pub fn is_served(&self) -> bool {
        !self.disconnected.load(Ordering::Acquire) && self.served.load(Ordering::Acquire)
    }

    #[doc(hidden)] pub fn is_registrar_owned(&self) -> bool {
        !self.disconnected.load(Ordering::Acquire) && self.registrar_owned.load(Ordering::Acquire)
    }

    #[doc(hidden)] pub fn is_disconnected(&self) -> bool {
        self.disconnected.load(Ordering::Acquire)
    }
}

/// Escapes `title` for `com.canonical.dbusmenu` (`_` -> `__`, strips `\0`, replaces `\t` with
/// `' '`) and optionally inserts a single mnemonic `_` before the first case-insensitive match of
/// `access_key`, or appends `(_X)` when absent (for example on CJK labels).
#[doc(hidden)] pub fn format_dbusmenu_label(title: &str, access_key: Option<char>) -> String {
    let key = access_key
        .and_then(super::normalize_access_key)
        .filter(|&k| k != '_');
    let mut out = String::with_capacity(title.len() + 4);
    let mut inserted = false;
    for ch in title.chars() {
        match ch {
            '_' => out.push_str("__"),
            '\0' => {}
            '\t' => out.push(' '),
            _ => {
                if !inserted && let Some(k) = key && chars_match_ci(ch, k) {
                    out.push('_');
                    inserted = true;
                }
                out.push(ch);
            }
        }
    }
    if !inserted && let Some(k) = key {
        out.push_str("(_");
        for up in k.to_uppercase() {
            out.push(up);
        }
        out.push(')');
    }
    out
}

/// One planned entry inside a Linux top-level menu or nested submenu.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum LinuxEntry {
    Action {
        id: String,
        label: String,
        enabled: bool,
        checkable: bool,
        checked: bool,
        shortcut: Option<Shortcut>,
    },
    Separator,
    Submenu {
        id: String,
        label: String,
        enabled: bool,
        children: Vec<LinuxEntry>,
    },
}

/// One planned top-level menu exported under the `com.canonical.dbusmenu` root node.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct LinuxTopMenu {
    pub name: String,
    pub label: String,
    pub entries: Vec<LinuxEntry>,
}

/// Complete Linux global menu bar plan derived from a validated `Description` snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct LinuxBarPlan {
    pub tops: Vec<LinuxTopMenu>,
    pub accelerators: Vec<AcceleratorEntry>,
}

#[doc(hidden)] pub fn plan_linux_entries(
    entries: &[&Description],
    ancestors_enabled: bool,
    depth: usize,
    accelerators: &mut Vec<AcceleratorEntry>,
) -> Vec<LinuxEntry> {
    let ordered = order_entries(entries);
    let mut out = Vec::with_capacity(ordered.len());
    for d in ordered {
        match &d.kind {
            EntryKind::Separator => out.push(LinuxEntry::Separator),
            EntryKind::Action => {
                let effective_enabled = ancestors_enabled && d.meta.enabled;
                if effective_enabled && let Some(shortcut) = &d.meta.equivalent {
                    accelerators.push(AcceleratorEntry {
                        shortcut: shortcut.clone(),
                        id: d.meta.id.clone(),
                        keys_first: d.meta.keys_first,
                    });
                }
                out.push(LinuxEntry::Action {
                    id: d.meta.id.clone(),
                    label: format_dbusmenu_label_with_badge(&d.meta.title, d.meta.access_key, d.meta.badge.as_deref()),
                    enabled: effective_enabled,
                    checkable: d.meta.checkable,
                    checked: d.meta.checked,
                    shortcut: d.meta.equivalent.clone(),
                });
            }
            EntryKind::Submenu(children) => {
                let effective_enabled = ancestors_enabled && d.meta.enabled;
                let planned_children = if depth < MAX_SUBMENU_DEPTH {
                    let child_refs: Vec<&Description> = children.iter().collect();
                    plan_linux_entries(&child_refs, effective_enabled, depth + 1, accelerators)
                } else {
                    Vec::new()
                };
                out.push(LinuxEntry::Submenu {
                    id: d.meta.id.clone(),
                    label: format_dbusmenu_label_with_badge(&d.meta.title, d.meta.access_key, d.meta.badge.as_deref()),
                    enabled: effective_enabled,
                    children: planned_children,
                });
            }
        }
    }
    out
}

fn format_dbusmenu_label_with_badge(title: &str, access_key: Option<char>, badge: Option<&str>) -> String {
    let mut label = format_dbusmenu_label(title, access_key);
    if let Some(badge) = badge.filter(|b| !b.is_empty()) {
        label.push_str(" (");
        label.push_str(&format_dbusmenu_label(badge, None));
        label.push(')');
    }
    label
}

/// Plans a Linux global menu bar from `descriptions`, turning each distinct `Location::Named`
/// group into a top-level menu titled with `label_menu(name)`. When `app_menu_title` is `Some`
/// (non-empty), `Location::App` items are placed in slot 0 ahead of `File` under that title;
/// otherwise `Location::App` is omitted. `Location::Dock` items are always omitted.
#[inline]
#[doc(hidden)] pub fn plan_linux_menu_bar(
    descriptions: &[Description],
    app_menu_title: Option<&str>,
    label_menu: impl Fn(&str) -> String,
) -> LinuxBarPlan {
    plan_linux_menu_bar_dyn(descriptions, app_menu_title, &label_menu)
}

#[doc(hidden)] pub fn plan_linux_menu_bar_dyn(
    descriptions: &[Description],
    app_menu_title: Option<&str>,
    label_menu: &dyn Fn(&str) -> String,
) -> LinuxBarPlan {
    let groups = group_named_menus(descriptions, app_menu_title);
    let mut accelerators = Vec::new();
    let tops = groups
        .into_iter()
        .map(|(name, items)| {
            let top_access_key = items.iter().find_map(|d| d.meta.menu_access_key);
            // Depth 1: root (0) -> top-level menu (1) -> children (2..=MAX_SUBMENU_DEPTH).
            let entries = plan_linux_entries(&items, true, 1, &mut accelerators);
            LinuxTopMenu {
                name: name.to_owned(),
                label: format_dbusmenu_label(&label_menu(name), top_access_key),
                entries,
            }
        })
        .collect();
    LinuxBarPlan { tops, accelerators }
}
