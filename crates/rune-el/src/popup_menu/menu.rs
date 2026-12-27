use std::borrow::Cow;

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
use rune_json::{Value, json};

use super::PopupMenuStyle;
use crate::Shortcut;

/// One choice in a [`PopupMenu`]: enabled and unchecked unless set.
#[derive(Clone, Debug, PartialEq)]
pub struct PopupItem {
    #[doc(hidden)] pub id: String,
    pub title: String,
    #[doc(hidden)] pub enabled: bool,
    pub checked: bool,
    #[doc(hidden)] pub destructive: bool,
    pub key_equivalent: Option<Shortcut>,
    #[doc(hidden)] pub shortcut_hint: Option<String>,
    #[doc(hidden)] pub symbol: Option<String>,
    pub access_key: Option<char>,
    #[doc(hidden)] pub badge: Option<String>,
}

impl PopupItem {
    pub fn new(id: impl Into<String>, title: impl Into<String>) -> Self {
        Self { id: id.into(), title: title.into(), enabled: true, checked: false, destructive: false, key_equivalent: None, shortcut_hint: None, symbol: None, access_key: None, badge: None }
    }
    pub fn enabled(mut self, enabled: bool) -> Self { self.enabled = enabled; self }
    /// A checkmark beside the title, as a picker shows its current value.
    pub fn checked(mut self, checked: bool) -> Self { self.checked = checked; self }
    /// Marks this action as destructive (rendered in danger ink by `Menu::from_popup_menu`, and
    /// in red via `UIMenuElementAttributesDestructive` on iOS native context and edit menus).
    pub fn destructive(mut self, destructive: bool) -> Self { self.destructive = destructive; self }
    /// The shortcut shown beside the title. It is a hint: the menu doesn't register it.
    pub fn key_equivalent(mut self, shortcut: Shortcut) -> Self { self.key_equivalent = Some(shortcut); self }
    /// A display-only shortcut hint string shown beside the title (for example
    /// `"Ctrl+Shift+P / F1"` or a non-US layout key) without registering or intercepting any key.
    ///
    /// Independent of [`Self::key_equivalent`] regardless of setter order: when both are set, a
    /// non-empty hint overrides the displayed text on platforms that support passive shortcut
    /// columns while keeping `key_equivalent` intact. Passing `""` clears the hint and restores
    /// the `key_equivalent` display.
    ///
    /// Rendered on Windows (after `\t`), Web (also exposed via `aria-description`, never
    /// `aria-keyshortcuts`), and `rune-kit` (`Menu::from_popup_menu`). Omitted on native macOS
    /// `NSMenuItem` and iOS menus, which have no native passive free-form shortcut column.
    pub fn shortcut_hint(mut self, hint: impl Into<String>) -> Self {
        let hint = hint.into();
        self.shortcut_hint = (!hint.is_empty()).then_some(hint);
        self
    }
    /// An SF Symbol shown before the title on macOS 11 and later, e.g. `"moon"`. Windows shows
    /// no symbol.
    pub fn symbol(mut self, name: impl Into<String>) -> Self { self.symbol = Some(name.into()); self }
    /// A short status badge shown beside the title, such as `"offline"` or `"New"`. Empty strings
    /// are treated as unset (`None`) so platforms that fall back to appending `" (badge)"` never
    /// render `"title ()"`.
    ///
    /// Shown as a muted trailing chip in `Menu::from_popup_menu` and web pop-up menus, via
    /// `NSMenuItemBadge` on macOS 14 and later, via `UIAction.subtitle` on iOS 15+ context menus,
    /// and appended as `"title (badge)"` on Windows, macOS < 14, iOS < 15 context menus, and iOS
    /// text-edit menus.
    pub fn badge(mut self, text: impl Into<String>) -> Self {
        let text = text.into();
        self.badge = (!text.is_empty()).then_some(text);
        self
    }
    /// Explicit mnemonic access key for this item on Windows (and in-window fallback menus).
    /// Keeps literal `&` characters in `title` intact (such as `"Save & Close"`). Control
    /// characters, whitespace, and `&` are ignored. Ignored on macOS.
    pub fn access_key(mut self, key: char) -> Self {
        self.access_key = crate::native_menu::normalize_access_key(key);
        self
    }

    pub fn id(&self) -> &str { &self.id }
    pub fn title(&self) -> &str { &self.title }
    pub fn is_enabled(&self) -> bool { self.enabled }
    pub fn is_checked(&self) -> bool { self.checked }
    /// Whether this item was marked destructive with [`PopupItem::destructive`].
    pub fn is_destructive(&self) -> bool { self.destructive }
    /// The explicit mnemonic access key set with [`PopupItem::access_key`], if any.
    pub fn access_key_char(&self) -> Option<char> { self.access_key }

    /// The shortcut hint shown beside the title, if one was set with [`PopupItem::key_equivalent`].
    ///
    /// ```
    /// # use rune::{PopupItem, Shortcut};
    /// let shortcut: Shortcut = "mod+c".parse().unwrap();
    /// let item = PopupItem::new("copy", "Copy").key_equivalent(shortcut.clone());
    /// assert_eq!(item.key_equivalent_shortcut(), Some(&shortcut));
    /// assert_eq!(PopupItem::new("plain", "Plain").key_equivalent_shortcut(), None);
    /// ```
    pub fn key_equivalent_shortcut(&self) -> Option<&Shortcut> { self.key_equivalent.as_ref() }

    /// The display-only shortcut hint set with [`PopupItem::shortcut_hint`], if any.
    pub fn shortcut_hint_text(&self) -> Option<&str> { self.shortcut_hint.as_deref().filter(|h| !h.is_empty()) }

    /// The macOS SF Symbol name set with [`PopupItem::symbol`], if any.
    ///
    /// ```
    /// # use rune::PopupItem;
    /// let item = PopupItem::new("copy", "Copy").symbol("doc.on.doc");
    /// assert_eq!(item.symbol_name(), Some("doc.on.doc"));
    /// assert_eq!(PopupItem::new("plain", "Plain").symbol_name(), None);
    /// ```
    pub fn symbol_name(&self) -> Option<&str> { self.symbol.as_deref() }

    /// The short badge text set with [`PopupItem::badge`], if any.
    ///
    /// ```
    /// # use rune::PopupItem;
    /// let item = PopupItem::new("host", "prod-db").badge("offline");
    /// assert_eq!(item.badge_text(), Some("offline"));
    /// assert_eq!(PopupItem::new("empty", "Empty").badge("").badge_text(), None);
    /// assert_eq!(PopupItem::new("plain", "Plain").badge_text(), None);
    /// ```
    pub fn badge_text(&self) -> Option<&str> { self.badge.as_deref().filter(|b| !b.is_empty()) }
}

/// Formats a pop-up item title with a plain-text fallback badge (`"title (badge)"`) for platforms
/// without native menu badges (Windows `HMENU`, macOS < 14, iOS < 15 context menus, and iOS
/// text-edit menus). Returns `title` unchanged without allocating when `badge` is `None` or empty.
#[doc(hidden)]
pub fn format_title_with_badge<'a>(title: &'a str, badge: Option<&str>) -> Cow<'a, str> {
    match badge.filter(|b| !b.is_empty()) {
        Some(badge) => Cow::Owned(format!("{title} ({badge})")),
        None => Cow::Borrowed(title),
    }
}

/// One entry in a [`PopupMenu`]: an item, a separator, or a nested submenu.
///
/// Returned as a slice by [`PopupMenu::entries`] so headless tests and in-app fallback menus can
/// inspect an open menu without cloning it.
///
/// ```
/// # use rune::{PopupEntry, PopupItem, PopupMenu};
/// let menu = PopupMenu::new()
///     .item(PopupItem::new("copy", "Copy"))
///     .separator()
///     .submenu("More", PopupMenu::new().item(PopupItem::new("share", "Share")));
/// assert!(matches!(&menu.entries()[0], PopupEntry::Item(i) if i.id() == "copy"));
/// assert!(matches!(&menu.entries()[1], PopupEntry::Separator));
/// assert!(matches!(&menu.entries()[2], PopupEntry::Submenu { title, enabled: true, .. } if title == "More"));
/// ```
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum PopupEntry {
    /// A selectable item.
    Item(PopupItem),
    /// A divider between groups of items.
    Separator,
    /// A titled submenu, and whether it opens.
    Submenu {
        title: String,
        menu: PopupMenu,
        enabled: bool,
    },
}

/// The items of a native pop-up or context menu. Ids must be unique across the menu and its
/// submenus.
#[derive(Clone, Debug, PartialEq)]
pub struct PopupMenu {
    #[doc(hidden)] pub entries: Vec<PopupEntry>,
    pub selected: Option<String>,
    #[doc(hidden)] pub style: Option<PopupMenuStyle>,
    pub access_key: Option<char>,
    #[doc(hidden)] pub badge: Option<String>,
}

impl Default for PopupMenu {
    fn default() -> Self {
        crate::el::used::mark_popup_menu();
        Self {
            entries: Vec::new(),
            selected: None,
            style: None,
            access_key: None,
            badge: None,
        }
    }
}

impl PopupMenu {
    pub fn new() -> Self { Self::default() }

    /// A picker's menu: one item per `(id, title)`, with `selected` checked and placed over the
    /// anchor, as a SwiftUI menu-style `Picker` opens.
    pub fn picker<I, T>(options: impl IntoIterator<Item = (I, T)>, selected: &str) -> Self
    where I: Into<String>, T: Into<String> {
        let items = options.into_iter().map(|(id, title)| {
            let id = id.into();
            let checked = id == selected;
            PopupItem::new(id, title).checked(checked)
        });
        Self::new().items(items).selected(selected)
    }

    pub fn item(mut self, item: PopupItem) -> Self { self.entries.push(PopupEntry::Item(item)); self }
    pub fn items(mut self, items: impl IntoIterator<Item = PopupItem>) -> Self {
        self.entries.extend(items.into_iter().map(PopupEntry::Item));
        self
    }
    pub fn separator(mut self) -> Self { self.entries.push(PopupEntry::Separator); self }
    pub fn submenu(mut self, title: impl Into<String>, menu: PopupMenu) -> Self {
        self.entries.push(PopupEntry::Submenu { title: title.into(), menu, enabled: true });
        self
    }
    /// A submenu shown greyed out and closed unless `enabled`.
    pub fn submenu_enabled(mut self, title: impl Into<String>, menu: PopupMenu, enabled: bool) -> Self {
        self.entries.push(PopupEntry::Submenu { title: title.into(), menu, enabled });
        self
    }
    /// The top-level item that opens over an element anchor, like a pop-up button's current
    /// value. Without one, a menu anchored to an element drops down below it. Over a point
    /// anchor, this item opens under the point instead of the menu's top-left corner.
    pub fn selected(mut self, id: impl Into<String>) -> Self { self.selected = Some(id.into()); self }
    /// How the web draws this menu and its submenus, such as from the app's palette. Native
    /// menus (macOS, Windows) ignore it. A submenu's own style is unused and left out of
    /// `--tree`.
    pub fn style(mut self, style: PopupMenuStyle) -> Self { self.style = Some(style); self }

    /// Explicit mnemonic access key used when this menu is mounted as a submenu on Windows
    /// (and in-window fallback menus). Control characters, whitespace, and `&` are ignored.
    /// Ignored on macOS.
    pub fn access_key(mut self, key: char) -> Self {
        self.access_key = crate::native_menu::normalize_access_key(key);
        self
    }

    /// The explicit submenu mnemonic access key set with [`PopupMenu::access_key`], if any.
    pub fn access_key_char(&self) -> Option<char> { self.access_key }

    /// Short plain-text status badge shown on this menu's row when mounted as a submenu (for
    /// example `"offline"`). Empty strings clear the badge.
    ///
    /// Drawn with `NSMenuItemBadge` on macOS 14+, as a trailing chip on web and in-window
    /// `rune-kit` menus, and appended as `" (badge)"` on older macOS, Windows, and iOS.
    pub fn badge(mut self, text: impl Into<String>) -> Self {
        let text = text.into();
        self.badge = (!text.is_empty()).then_some(text);
        self
    }

    /// The non-empty submenu badge text set with [`PopupMenu::badge`], if any.
    pub fn badge_text(&self) -> Option<&str> { self.badge.as_deref().filter(|b| !b.is_empty()) }

    /// The style set with [`PopupMenu::style`], if any.
    pub fn menu_style(&self) -> Option<&PopupMenuStyle> { self.style.as_ref() }

    /// The menu's entries in order: items, separators, and nested submenus.
    ///
    /// ```
    /// # use rune::{PopupEntry, PopupItem, PopupMenu};
    /// let menu = PopupMenu::new()
    ///     .item(PopupItem::new("copy", "Copy"))
    ///     .separator()
    ///     .item(PopupItem::new("paste", "Paste").enabled(false));
    /// assert_eq!(menu.entries().len(), 3);
    /// assert!(matches!(&menu.entries()[2], PopupEntry::Item(i) if !i.is_enabled()));
    /// ```
    pub fn entries(&self) -> &[PopupEntry] { &self.entries }

    /// The item id set with [`PopupMenu::selected`] or [`PopupMenu::picker`], if any.
    ///
    /// ```
    /// # use rune::PopupMenu;
    /// let menu = PopupMenu::picker([("light", "Light"), ("dark", "Dark")], "dark");
    /// assert_eq!(menu.selected_id(), Some("dark"));
    /// assert_eq!(PopupMenu::new().selected_id(), None);
    /// ```
    pub fn selected_id(&self) -> Option<&str> { self.selected.as_deref() }

    /// The item with this id, in this menu or a submenu.
    pub fn find(&self, id: &str) -> Option<&PopupItem> {
        self.entries.iter().find_map(|entry| match entry {
            PopupEntry::Item(item) if item.id == id => Some(item),
            PopupEntry::Submenu { menu, .. } => menu.find(id),
            _ => None,
        })
    }

    /// The selected id when it names a top-level item, the only kind AppKit can position.
    #[doc(hidden)] pub fn positioned(&self) -> Option<&str> {
        let selected = self.selected.as_deref()?;
        self.entries.iter().any(|e| matches!(e, PopupEntry::Item(item) if item.id == selected)).then_some(selected)
    }

    #[doc(hidden)] pub fn validate(&self, ids: &mut std::collections::HashSet<String>) -> Result<(), String> {
        for entry in &self.entries {
            match entry {
                PopupEntry::Item(item) => {
                    if item.id.is_empty() { return Err("an item has an empty id".into()); }
                    if !ids.insert(item.id.clone()) { return Err(format!("duplicate item id {:?}", item.id)); }
                }
                PopupEntry::Submenu { menu, .. } => menu.validate(ids)?,
                PopupEntry::Separator => {}
            }
        }
        Ok(())
    }

    /// The menu as the web bridge and `--tree` read it. Only the top menu carries its `style`,
    /// the one the page draws every level with.
    #[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub fn to_json(&self) -> Value {
        let mut v = self.entries_json();
        if let Some(style) = &self.style { v["style"] = style.to_json(); }
        v
    }

    #[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
    fn entries_json(&self) -> Value {
        let entries: Vec<Value> = self.entries.iter().map(|entry| match entry {
            PopupEntry::Item(item) => {
                let mut v = json!({ "id": &item.id, "title": &item.title, "enabled": item.enabled, "checked": item.checked });
                if item.destructive { v["destructive"] = true.into(); }
                if let Some(shortcut) = &item.key_equivalent { v["keyEquivalent"] = shortcut.to_string().into(); }
                if let Some(hint) = item.shortcut_hint_text() { v["shortcutHint"] = hint.to_owned().into(); }
                if let Some(symbol) = &item.symbol { v["symbol"] = symbol.clone().into(); }
                if let Some(key) = item.access_key { v["accessKey"] = key.to_string().into(); }
                if let Some(badge) = item.badge_text() { v["badge"] = badge.to_owned().into(); }
                v
            }
            PopupEntry::Separator => json!({ "separator": true }),
            PopupEntry::Submenu { title, menu, enabled } => {
                let mut v = json!({ "submenu": title, "menu": menu.entries_json() });
                if !enabled { v["enabled"] = false.into(); }
                if let Some(key) = menu.access_key { v["accessKey"] = key.to_string().into(); }
                if let Some(badge) = menu.badge_text() { v["badge"] = badge.to_owned().into(); }
                v
            }
        }).collect();
        let mut v = json!({ "items": entries });
        if let Some(selected) = &self.selected { v["selected"] = selected.clone().into(); }
        v
    }
}
