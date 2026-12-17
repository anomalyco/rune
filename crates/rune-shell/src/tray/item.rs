//! Tray menu item builders and shortcut resolution.

use super::{ResolvedTrayItem, TrayItem};
use crate::Shortcut;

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

    /// Test-only constructor building `TrayItem::KeyEquivalent` without unwrapping nested layers.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    pub fn key_equivalent_raw(item: Self, shortcut: Shortcut) -> Self {
        Self::KeyEquivalent { item: Box::new(item), shortcut }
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
        not(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows", test, feature = "test-hooks")),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn resolve(&self) -> ResolvedTrayItem<'_> {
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
