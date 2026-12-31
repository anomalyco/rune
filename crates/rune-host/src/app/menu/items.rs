//! Pure native-menu item builders, snapshot description PODs, and lazy dispatch hook table
//! decoupling `crate::app::menu` (and the future `rune-host` crate) from `crate::native_menu`.

use std::sync::{Arc, Mutex, OnceLock};

use crate::app::Shared;
use crate::app::shell_hooks::{ErasedShellCore, MenuError};
use crate::machine::Attempt;
use crate::{Shortcut, Tx};

use super::erased::MenuActionHandler;

/// Where a [`MenuItem`] appears in a native menu bar.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MenuLocation {
    /// The macOS application menu (the leftmost bold app-name menu).
    App,
    /// A named top-level menu (for example `"File"`, `"Edit"`, `"View"`).
    Named(String),
    /// The macOS Dock context menu.
    Dock,
}

#[doc(hidden)] pub type Location = MenuLocation;

/// Normalizes an explicit menu access key, rejecting control characters, whitespace, and `&`
/// (which cannot serve as a Win32 mnemonic prefix).
#[doc(hidden)] pub fn normalize_access_key(key: char) -> Option<char> {
    (!key.is_control() && !key.is_whitespace() && key != '&').then_some(key)
}

#[derive(Clone)]
#[doc(hidden)] pub struct ItemMeta {
    #[doc(hidden)] pub id: String,
    #[doc(hidden)] pub title: String,
    #[doc(hidden)] pub location: Location,
    #[doc(hidden)] pub after: Option<String>,
    #[doc(hidden)] pub equivalent: Option<Shortcut>,
    #[doc(hidden)] pub shortcut_hint: Option<String>,
    #[doc(hidden)] pub badge: Option<String>,
    #[doc(hidden)] pub access_key: Option<char>,
    #[doc(hidden)] pub menu_access_key: Option<char>,
    #[doc(hidden)] pub keys_first: bool,
    #[doc(hidden)] pub enabled: bool,
    #[doc(hidden)] pub checked: bool,
    #[doc(hidden)] pub checkable: bool,
    #[doc(hidden)] pub alternate: bool,
    #[doc(hidden)] pub replaces_about: bool,
    #[doc(hidden)] pub stateless: bool,
}

impl ItemMeta {
    #[doc(hidden)] pub fn new(title: String) -> Self {
        crate::app::shell_hooks::menu_register();
        Self {
            id: title.clone(),
            title,
            location: Location::App,
            after: None,
            equivalent: None,
            shortcut_hint: None,
            badge: None,
            access_key: None,
            menu_access_key: None,
            keys_first: false,
            enabled: true,
            checked: false,
            checkable: false,
            alternate: false,
            replaces_about: false,
            stateless: false,
        }
    }
}

#[doc(hidden)] pub enum EntryKind {
    Action,
    Separator,
    Submenu(Vec<Description>),
}

#[doc(hidden)] pub struct Description {
    #[doc(hidden)] pub meta: ItemMeta,
    #[doc(hidden)] pub kind: EntryKind,
}

fn drop_submenu_tree<T>(
    children: &mut Vec<T>,
    mut submenu_children: impl FnMut(&mut T) -> Option<&mut Vec<T>>,
) {
    if children.is_empty() {
        return;
    }
    let mut stack = Vec::new();
    for mut node in std::mem::take(children) {
        if submenu_children(&mut node).is_some_and(|sub| !sub.is_empty()) {
            stack.push(node);
        }
    }
    while let Some(mut node) = stack.pop() {
        if let Some(sub) = submenu_children(&mut node) {
            for mut child in std::mem::take(sub) {
                if submenu_children(&mut child).is_some_and(|grand| !grand.is_empty()) {
                    stack.push(child);
                }
            }
        }
    }
}

impl Drop for EntryKind {
    fn drop(&mut self) {
        if let Self::Submenu(children) = self {
            drop_submenu_tree(children, |d| match &mut d.kind {
                Self::Submenu(sub) => Some(sub),
                _ => None,
            });
        }
    }
}

impl Clone for EntryKind {
    fn clone(&self) -> Self {
        match self {
            Self::Action => Self::Action,
            Self::Separator => Self::Separator,
            Self::Submenu(children) => Self::Submenu(children.iter().map(Description::clone).collect()),
        }
    }
}

impl Clone for Description {
    fn clone(&self) -> Self {
        struct Frame<'a> {
            meta: ItemMeta,
            iter: std::slice::Iter<'a, Description>,
            children: Vec<Description>,
        }

        let mut stack: Vec<Frame<'_>> = Vec::new();
        let mut current = self;
        loop {
            let mut produced = match &current.kind {
                EntryKind::Action => {
                    Description { meta: current.meta.clone(), kind: EntryKind::Action }
                }
                EntryKind::Separator => {
                    Description { meta: current.meta.clone(), kind: EntryKind::Separator }
                }
                EntryKind::Submenu(items) => {
                    let mut iter = items.iter();
                    if let Some(first) = iter.next() {
                        stack.push(Frame {
                            meta: current.meta.clone(),
                            iter,
                            children: Vec::with_capacity(items.len()),
                        });
                        current = first;
                        continue;
                    }
                    Description { meta: current.meta.clone(), kind: EntryKind::Submenu(Vec::new()) }
                }
            };

            loop {
                let Some(top) = stack.last_mut() else {
                    return produced;
                };
                top.children.push(produced);
                if let Some(next) = top.iter.next() {
                    current = next;
                    break;
                }
                let Frame { meta, children, .. } = stack.pop().unwrap();
                produced = Description { meta, kind: EntryKind::Submenu(children) };
            }
        }
    }
}

#[doc(hidden)] pub enum MenuAction<S> {
    Fn(fn(&mut S, &mut Tx)),
    #[allow(clippy::type_complexity)]
    Shared(Arc<dyn Fn(&mut S, &mut Tx) + Send + Sync>),
    Erased(MenuActionHandler, fn(&MenuActionHandler, &mut S, &mut Tx)),
}

impl<S> Clone for MenuAction<S> {
    fn clone(&self) -> Self {
        match self {
            Self::Fn(f) => Self::Fn(*f),
            Self::Shared(f) => Self::Shared(Arc::clone(f)),
            Self::Erased(h, call) => Self::Erased(h.clone(), *call),
        }
    }
}

impl<S> MenuAction<S> {
    #[doc(hidden)] pub fn call(&self, state: &mut S, tx: &mut Tx) {
        match self {
            Self::Fn(f) => f(state, tx),
            Self::Shared(f) => f(state, tx),
            Self::Erased(h, call) => call(h, state, tx),
        }
    }
}

/// Cheaply cloneable action handle extracted from a [`MenuItem`] via [`MenuItem::action`].
///
/// Allows in-window menu bars (such as `rune_kit::Menubar::from_menu_items` and
/// `rune_kit::Menubar::from_erased_menu_items`) to invoke the exact same callback as a native menu
/// pick without duplicating handlers.
pub struct MenuItemAction<S>(#[doc(hidden)] pub MenuAction<S>);

impl<S> Clone for MenuItemAction<S> {
    fn clone(&self) -> Self { Self(self.0.clone()) }
}

impl<S> std::fmt::Debug for MenuItemAction<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MenuItemAction").finish_non_exhaustive()
    }
}

impl<S> MenuItemAction<S> {
    /// Runs the menu item's action callback on `state` and `tx`.
    #[inline]
    pub fn call(&self, state: &mut S, tx: &mut Tx) { self.0.call(state, tx); }
}

#[doc(hidden)] pub enum ItemKind<S> {
    Action(MenuAction<S>),
    Separator,
    Submenu(Vec<MenuItem<S>>),
}

pub(super) enum OwnedItemKind<S> {
    Action(MenuAction<S>),
    Separator,
    Submenu(Vec<MenuItem<S>>),
}

impl<S> ItemKind<S> {
    pub(super) fn take_owned(&mut self) -> OwnedItemKind<S> {
        match self {
            Self::Action(action) => {
                fn noop<S>(_: &mut S, _: &mut Tx) {}
                OwnedItemKind::Action(std::mem::replace(action, MenuAction::Fn(noop)))
            }
            Self::Separator => OwnedItemKind::Separator,
            Self::Submenu(items) => OwnedItemKind::Submenu(std::mem::take(items)),
        }
    }
}

impl<S> Drop for ItemKind<S> {
    fn drop(&mut self) {
        if let Self::Submenu(children) = self {
            drop_submenu_tree(children, |item| match &mut item.kind {
                Self::Submenu(sub) => Some(sub),
                _ => None,
            });
        }
    }
}

impl<S> Clone for ItemKind<S> {
    fn clone(&self) -> Self {
        match self {
            Self::Action(action) => Self::Action(action.clone()),
            Self::Separator => Self::Separator,
            Self::Submenu(children) => Self::Submenu(children.iter().map(MenuItem::clone).collect()),
        }
    }
}

/// A custom native item. Defaults to the app menu (after its About item, in the order given),
/// enabled and unchecked, with its title as id. Picking an item (or pressing its key
/// equivalent) animates like an in-window input handler unless the action calls
/// [`Tx::instant`] or [`Tx::settle`].
pub struct MenuItem<S> {
    #[doc(hidden)] pub meta: ItemMeta,
    #[doc(hidden)] pub kind: ItemKind<S>,
}

impl<S> Clone for MenuItem<S> {
    fn clone(&self) -> Self {
        struct Frame<'a, S> {
            meta: ItemMeta,
            iter: std::slice::Iter<'a, MenuItem<S>>,
            children: Vec<MenuItem<S>>,
        }

        let mut stack: Vec<Frame<'_, S>> = Vec::new();
        let mut current = self;
        loop {
            let mut produced = match &current.kind {
                ItemKind::Action(action) => {
                    MenuItem { meta: current.meta.clone(), kind: ItemKind::Action(action.clone()) }
                }
                ItemKind::Separator => {
                    MenuItem { meta: current.meta.clone(), kind: ItemKind::Separator }
                }
                ItemKind::Submenu(items) => {
                    let mut iter = items.iter();
                    if let Some(first) = iter.next() {
                        stack.push(Frame {
                            meta: current.meta.clone(),
                            iter,
                            children: Vec::with_capacity(items.len()),
                        });
                        current = first;
                        continue;
                    }
                    MenuItem { meta: current.meta.clone(), kind: ItemKind::Submenu(Vec::new()) }
                }
            };

            loop {
                let Some(top) = stack.last_mut() else {
                    return produced;
                };
                top.children.push(produced);
                if let Some(next) = top.iter.next() {
                    current = next;
                    break;
                }
                let Frame { meta, children, .. } = stack.pop().unwrap();
                produced = MenuItem { meta, kind: ItemKind::Submenu(children) };
            }
        }
    }
}

impl<S> MenuItem<S> {
    pub fn new(title: impl Into<String>, action: fn(&mut S, &mut Tx)) -> Self {
        crate::app::ensure_host_hooks();
        rune_core::render_used::mark_layer_isolation();
        Self { meta: ItemMeta::new(title.into()), kind: ItemKind::Action(MenuAction::Fn(action)) }
    }
    /// A menu item whose action is a closure capturing per-item data, such as an entry from a
    /// dynamic list. Defaults to the app menu, enabled and unchecked, with its title as id.
    /// The closure runs on the app thread whenever the item is picked. `MenuItem<S>` remains
    /// `Clone`, `Send`, and `Sync` without requiring `S: Send + Sync`.
    ///
    /// ```no_run
    /// # use rune::{App, AppSpec, MenuItem, el};
    /// # struct State { selected: String }
    /// let hosts = ["prod", "staging"];
    /// let mut app = App::new(AppSpec::new("Demo", (400.0, 300.0), || State { selected: String::new() }, |_, _| el()));
    /// for host in hosts {
    ///     let name = host.to_owned();
    ///     app = app.menu_item(
    ///         MenuItem::with_action(host, move |s: &mut State, _| s.selected = name.clone())
    ///             .id(format!("host-{host}"))
    ///             .menu("Session"),
    ///     );
    /// }
    /// ```
    pub fn with_action(
        title: impl Into<String>,
        action: impl Fn(&mut S, &mut Tx) + Send + Sync + 'static,
    ) -> Self {
        crate::app::ensure_host_hooks();
        rune_core::render_used::mark_layer_isolation();
        Self {
            meta: ItemMeta::new(title.into()),
            kind: ItemKind::Action(MenuAction::Shared(Arc::new(action))),
        }
    }
    /// A submenu holding child items (action items, separators, or nested submenus). Defaults
    /// to the app menu, enabled and unchecked, with its title as id; place it in a top-level
    /// menu with [`MenuItem::menu`], in the Dock menu with [`MenuItem::dock`], or nest it
    /// inside another submenu. Child items inside a submenu cannot set `menu` or `dock` or use
    /// [`MenuItem::about`]; disabling a submenu prevents any descendant item from firing.
    ///
    /// ```no_run
    /// # use rune::{App, AppSpec, MenuItem, el};
    /// # struct State { target: String }
    /// let app = App::new(AppSpec::new("Demo", (400.0, 300.0), || State { target: String::new() }, |_, _| el()))
    ///     .menu_item(
    ///         MenuItem::submenu("Attach", [
    ///             MenuItem::submenu("prod", [
    ///                 MenuItem::with_action("main", |s: &mut State, _| s.target = "prod/main".into())
    ///                     .id("attach-prod-main"),
    ///             ]),
    ///         ])
    ///         .menu("Session"),
    ///     );
    /// ```
    pub fn submenu(
        title: impl Into<String>,
        items: impl IntoIterator<Item = MenuItem<S>>,
    ) -> Self {
        Self {
            meta: ItemMeta::new(title.into()),
            kind: ItemKind::Submenu(items.into_iter().collect()),
        }
    }
    /// Replace the macOS app menu's standard About item (`orderFrontStandardAboutPanel:`)
    /// with this item at the top of the app menu. Enabled and unchecked, with its title as id.
    /// Call [`crate::AboutPanel::show`] inside `action` to display AppKit's standard About panel with
    /// app-supplied values.
    /// At most one About replacement may appear in a menu snapshot, and it must stay in the
    /// app menu (cannot be moved with `menu` or `dock`, placed with `after`, or marked
    /// `alternate`). Clearing custom items restores AppKit's standard About item. Elsewhere
    /// it behaves like a normal item in headless menus.
    ///
    /// ```no_run
    /// # use rune::{App, AppSpec, MenuItem, el};
    /// # struct State { about: bool }
    /// let app = App::new(AppSpec::new("Demo", (400.0, 300.0), || State { about: false }, |_, _| el()))
    ///     .menu_item(MenuItem::about("About Demo", |s: &mut State, _| s.about = true));
    /// ```
    pub fn about(title: impl Into<String>, action: fn(&mut S, &mut Tx)) -> Self {
        let mut item = Self::new(title, action);
        item.meta.replaces_about = true;
        item
    }
    /// A separator line, placed with `menu` or `dock` like an item. It has no id or title,
    /// can't be fired, and needs no unique id.
    pub fn separator() -> Self {
        Self { meta: ItemMeta::new(String::new()), kind: ItemKind::Separator }
    }
    pub fn id(mut self, id: impl Into<String>) -> Self { self.meta.id = id.into(); self }
    /// Place this item in a named top-level menu. Existing native menus are reused. A menu
    /// Rune makes is titled with the app's `Label::Menu(name)`, so the name stays the same in
    /// every language (`rune::set_labels`).
    pub fn menu(mut self, title: impl Into<String>) -> Self { self.meta.location = Location::Named(title.into()); self }
    pub fn dock(mut self) -> Self { self.meta.location = Location::Dock; self }
    /// Place this item right after `anchor` in its menu: another of this app's items by id, or
    /// a native item by its AppKit action (`"paste:"`, `"selectAll:"`), as Electron's menu
    /// items name the item they follow. Items after the same anchor keep the order given. A
    /// menu without the anchor takes the item at its end, as without one.
    pub fn after(mut self, anchor: impl Into<String>) -> Self { self.meta.after = Some(anchor.into()); self }
    pub fn key_equivalent(mut self, shortcut: Shortcut) -> Self { self.meta.equivalent = Some(shortcut); self }
    /// A display-only shortcut hint string (for example `"Ctrl+Shift+P / F1"`) that never
    /// registers a native accelerator, `NSMenuItem.keyEquivalent`, or in-window key binding.
    ///
    /// Independent of [`Self::key_equivalent`] regardless of setter order: when both are set, a
    /// non-empty hint overrides the displayed text where supported while leaving `key_equivalent`
    /// active. Passing `""` clears the hint and restores the `key_equivalent` display.
    ///
    /// Rendered on Windows (after `\t`) and in `rune-kit`'s in-window `Menubar::from_menu_items`
    /// (also exposed as an accessible description rather than `aria-keyshortcuts`). Omitted on
    /// native macOS `NSMenuItem`, Linux `com.canonical.dbusmenu`, and iOS `UIMenu`, which do not
    /// provide a passive free-form shortcut column; any explicit `key_equivalent` is preserved.
    pub fn shortcut_hint(mut self, hint: impl Into<String>) -> Self {
        let hint = hint.into();
        self.meta.shortcut_hint = (!hint.is_empty()).then_some(hint);
        self
    }
    /// Explicit mnemonic access key for this item or submenu on Windows and Linux global menus
    /// (for example `'s'` on `"Save & Close"` underlines `S` while escaping literal `&` on Windows
    /// or `_` on Linux `com.canonical.dbusmenu`). Appends `(&X)` / `(_X)` when the character
    /// does not appear in the title. Does not alter `title` or the default `id`. Control
    /// characters, whitespace, and `&` are ignored (`_` is also ignored on Linux). Ignored on
    /// macOS.
    pub fn access_key(mut self, key: char) -> Self {
        self.meta.access_key = normalize_access_key(key);
        self
    }
    /// Explicit mnemonic access key for the named top-level menu ([`Self::menu`]) that holds this
    /// item on Windows and Linux global menus (for example `'f'` on `"File"` emits `&File` on
    /// Windows and `_File` on Linux). When multiple items in the same top-level menu set one, the
    /// first wins. Does not alter menu grouping or `Label::Menu` lookup. Control characters,
    /// whitespace, and `&` are ignored (`_` is also ignored on Linux). Ignored on macOS.
    pub fn menu_access_key(mut self, key: char) -> Self {
        self.meta.menu_access_key = normalize_access_key(key);
        self
    }
    /// Let the window's own key handling see this item's key equivalent first. AppKit gives a
    /// menu equivalent to the menu before any view, so by default the item takes the chord
    /// even while a field, a modal or `on_key` wants it. With this, the press goes to the key
    /// window like any other key (focused [`El::on_physical_input`](crate::El::on_physical_input),
    /// the focused element, modals, then `on_key`), with
    /// [`Tx::key_fallback`](crate::Tx::key_fallback) reporting `Some(KeyFallback::Menu)`, and the
    /// item runs only if no handler takes it. Picking the item in the menu always runs it.
    pub fn keys_first(mut self) -> Self { self.meta.keys_first = true; self }
    pub fn enabled(mut self, enabled: bool) -> Self { self.meta.enabled = enabled; self }
    pub fn checked(mut self, checked: bool) -> Self {
        self.meta.checked = checked;
        self.meta.checkable = true;
        self
    }
    /// macOS: the item before it in its menu shows this one in its place while the modifier this
    /// one's key equivalent adds is held (Option, mostly), as AppKit's Close All stands behind
    /// Close Window. Give it the same key with that modifier more. Elsewhere it is an item like
    /// any other.
    pub fn alternate(mut self) -> Self { self.meta.alternate = true; self }

    /// The item's identifier (defaults to its title unless overridden with [`Self::id`]).
    pub fn item_id(&self) -> &str { &self.meta.id }
    /// The item's display title (empty for separators).
    pub fn title(&self) -> &str { &self.meta.title }
    /// Where this item is placed in the menu bar ([`MenuLocation::App`] by default).
    pub fn location(&self) -> &MenuLocation { &self.meta.location }
    /// Anchor id set via [`Self::after`], if any.
    pub fn after_anchor(&self) -> Option<&str> { self.meta.after.as_deref() }
    /// Keyboard shortcut set via [`Self::key_equivalent`], if any.
    pub fn key_equivalent_shortcut(&self) -> Option<&Shortcut> { self.meta.equivalent.as_ref() }
    /// Display-only shortcut hint set via [`Self::shortcut_hint`], if any.
    pub fn shortcut_hint_text(&self) -> Option<&str> { self.meta.shortcut_hint.as_deref().filter(|h| !h.is_empty()) }
    /// Short plain-text status badge shown on this item or submenu row (for example `"offline"`).
    /// Empty strings clear the badge. Uses `NSMenuItemBadge` on macOS 14+, a trailing chip in
    /// in-window `rune-kit` menubars, and a `" (badge)"` title suffix on older macOS, Windows,
    /// Linux `dbusmenu`, and iOS.
    pub fn badge(mut self, text: impl Into<String>) -> Self {
        let text = text.into();
        self.meta.badge = (!text.is_empty()).then_some(text);
        self
    }
    /// Non-empty status badge text set via [`Self::badge`], if any.
    pub fn badge_text(&self) -> Option<&str> { self.meta.badge.as_deref().filter(|b| !b.is_empty()) }
    /// Explicit item mnemonic access key set via [`Self::access_key`], if any.
    pub fn access_key_char(&self) -> Option<char> { self.meta.access_key }
    /// Explicit top-level menu mnemonic access key set via [`Self::menu_access_key`], if any.
    pub fn menu_access_key_char(&self) -> Option<char> { self.meta.menu_access_key }
    /// Whether [`Self::keys_first`] was enabled on this item.
    pub fn is_keys_first(&self) -> bool { self.meta.keys_first }
    /// Whether this item or submenu is enabled.
    pub fn is_enabled(&self) -> bool { self.meta.enabled }
    /// Whether this item currently shows a checkmark.
    pub fn is_checked(&self) -> bool { self.meta.checked }
    /// Explicit checkbox state set with [`Self::checked`], or `None` for non-checkable items.
    pub fn checked_state(&self) -> Option<bool> { self.meta.checkable.then_some(self.meta.checked) }
    /// Whether [`Self::alternate`] was set on this item.
    pub fn is_alternate(&self) -> bool { self.meta.alternate }
    /// Whether this item was constructed with [`Self::about`] or [`Self::about_with_handler`].
    pub fn is_about(&self) -> bool { self.meta.replaces_about }
    /// Whether this entry is a separator line ([`Self::separator`]).
    pub fn is_separator(&self) -> bool { matches!(self.kind, ItemKind::Separator) }
    /// Whether this entry is a submenu ([`Self::submenu`]).
    pub fn is_submenu(&self) -> bool { matches!(self.kind, ItemKind::Submenu(_)) }
    /// Child entries when this item is a submenu, or `None` for actions and separators.
    pub fn children(&self) -> Option<&[MenuItem<S>]> {
        match &self.kind {
            ItemKind::Submenu(children) => Some(children.as_slice()),
            ItemKind::Action(_) | ItemKind::Separator => None,
        }
    }
    /// Clones this item's action handle when it is an action item, or `None` for separators and
    /// submenus.
    pub fn action(&self) -> Option<MenuItemAction<S>> {
        match &self.kind {
            ItemKind::Action(action) => Some(MenuItemAction(action.clone())),
            ItemKind::Separator | ItemKind::Submenu(_) => None,
        }
    }
    /// Runs this item's action on `state` and `tx` when it is an enabled action item.
    /// Returns `true` if the action ran, or `false` for disabled items, separators, and submenus.
    pub fn invoke(&self, state: &mut S, tx: &mut Tx) -> bool {
        if !self.meta.enabled {
            return false;
        }
        match &self.kind {
            ItemKind::Action(action) => {
                action.call(state, tx);
                true
            }
            ItemKind::Separator | ItemKind::Submenu(_) => false,
        }
    }

    /// Splits the tree into a non-generic `Description` and pre-order leaf actions matching
    /// `native_menu::hub::walk_leaves`.
    #[doc(hidden)] pub fn split(self, actions: &mut Vec<MenuAction<S>>) -> Description {
        struct Frame<S> {
            meta: ItemMeta,
            iter: std::vec::IntoIter<MenuItem<S>>,
            children: Vec<Description>,
        }

        let mut stack: Vec<Frame<S>> = Vec::new();
        let mut current = self;
        loop {
            let MenuItem { meta, mut kind } = current;
            let mut produced = match kind.take_owned() {
                OwnedItemKind::Action(action) => {
                    actions.push(action);
                    Description { meta, kind: EntryKind::Action }
                }
                OwnedItemKind::Separator => Description { meta, kind: EntryKind::Separator },
                OwnedItemKind::Submenu(items) => {
                    let len = items.len();
                    let mut iter = items.into_iter();
                    if let Some(first) = iter.next() {
                        stack.push(Frame {
                            meta,
                            iter,
                            children: Vec::with_capacity(len),
                        });
                        current = first;
                        continue;
                    }
                    Description { meta, kind: EntryKind::Submenu(Vec::new()) }
                }
            };

            loop {
                let Some(top) = stack.last_mut() else {
                    return produced;
                };
                top.children.push(produced);
                if let Some(next) = top.iter.next() {
                    current = next;
                    break;
                }
                let Frame { meta, children, .. } = stack.pop().unwrap();
                produced = Description { meta, kind: EntryKind::Submenu(children) };
            }
        }
    }
}

/// Non-generic menu-action dispatch callback invoked by `native_menu::hub::HubCore`.
#[doc(hidden)] pub type MenuDispatch = Arc<dyn Fn(Attempt, String) + Send + Sync>;

/// Shared typed menu-action storage kept inside `MenusHub<S>` and mirrored by `native_menu::Hub<S>`.
#[doc(hidden)] pub type MenuActions<S> = Arc<Mutex<(u64, Vec<MenuAction<S>>)>>;

/// Non-generic `native_menu` hub-core callbacks supplied via [`register_dispatch_hooks`].
#[allow(clippy::type_complexity)]
#[doc(hidden)] pub struct MenuDispatchHooks {
    #[doc(hidden)] pub new_core: fn() -> ErasedShellCore,
    #[doc(hidden)] pub push: fn(&ErasedShellCore, Description, &mut dyn FnMut() -> MenuDispatch, &mut dyn FnMut(u64)),
    #[doc(hidden)] pub set: fn(
        &ErasedShellCore,
        Vec<Description>,
        &mut dyn FnMut() -> MenuDispatch,
        &mut dyn FnMut(u64),
    ) -> Result<(), MenuError>,
    #[doc(hidden)] pub resolve: fn(&ErasedShellCore, Attempt, &str, &mut dyn FnMut(u64, usize)),
}

static DISPATCH_HOOKS: OnceLock<MenuDispatchHooks> = OnceLock::new();
static DISPATCH_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

/// Registers the lazy native-menu dispatch bootstrap callback. The first registration wins.
#[doc(hidden)] pub fn register_dispatch_bootstrap(boot: fn()) {
    DISPATCH_BOOTSTRAP.get_or_init(|| boot);
}

/// Registers the native-menu dispatch callback table. The first registration wins.
#[doc(hidden)] pub fn register_dispatch_hooks(hooks: MenuDispatchHooks) {
    DISPATCH_HOOKS.get_or_init(|| hooks);
}

#[inline]
fn dispatch_hooks() -> Option<&'static MenuDispatchHooks> {
    if let Some(hooks) = DISPATCH_HOOKS.get() {
        return Some(hooks);
    }
    dispatch_hooks_cold()
}

#[cold]
#[inline(never)]
fn dispatch_hooks_cold() -> Option<&'static MenuDispatchHooks> {
    if DISPATCH_BOOTSTRAP.get().is_none() {
        crate::app::ensure_host_hooks();
    }
    if let Some(boot) = DISPATCH_BOOTSTRAP.get() {
        boot();
    }
    DISPATCH_HOOKS.get()
}

fn menu_actions<S: 'static>(shared: &Arc<Shared<S>>) -> &MenuActions<S> {
    shared
        .menus
        .get_or_init_actions(|| Arc::new(Mutex::new((0u64, Vec::<MenuAction<S>>::new()))))
}

fn make_dispatch<S: 'static>(shared: &Arc<Shared<S>>) -> MenuDispatch {
    let weak = Arc::downgrade(shared);
    Arc::new(move |revision, id| {
        if let Some(shared) = weak.upgrade() {
            dispatch_typed(&shared, revision, id);
        }
    })
}

fn dispatch_typed<S: 'static>(shared: &Arc<Shared<S>>, revision: Attempt, id: String) {
    let target = shared.menu_dispatch_target();
    let weak = Arc::downgrade(shared);
    crate::AppHandle { shared: target }.update(move |s, tx| {
        let Some(shared) = weak.upgrade() else {
            return;
        };
        let Some(hooks) = dispatch_hooks() else {
            return;
        };
        let core = shared.menus.core_or_init_with(hooks.new_core);
        let actions_slot = menu_actions(&shared);
        let mut found = None;
        (hooks.resolve)(core, revision, &id, &mut |clear_gen, index| {
            let actions = crate::sync::lock_unpoisoned(actions_slot);
            if actions.0 == clear_gen {
                found = actions.1.get(index).cloned();
            }
        });
        if let Some(action) = found {
            // A menu pick or key equivalent is user input traveling via `AppHandle::update`;
            // ask for motion so it animates like `on_press`/`on_key` unless the handler opts out
            // with `tx.instant()` or `tx.settle()`.
            tx.animated();
            action.call(s, tx);
        }
    });
}

/// Pushes a startup menu item into `shared.menus`.
#[doc(hidden)] pub fn app_menu_item<S: 'static>(shared: &Arc<Shared<S>>, item: MenuItem<S>) {
    crate::app::shell_hooks::menu_register();
    rune_core::render_used::mark_layer_isolation();
    let Some(hooks) = dispatch_hooks() else {
        return;
    };
    let core = shared.menus.core_or_init_with(hooks.new_core);
    let actions_slot = menu_actions(shared);
    let mut new_actions = Vec::new();
    let description = item.split(&mut new_actions);
    let mut new_actions = Some(new_actions);
    let mut dropped_actions = Vec::new();
    (hooks.push)(
        core,
        description,
        &mut || make_dispatch(shared),
        &mut |clear_gen| {
            let mut actions = crate::sync::lock_unpoisoned(actions_slot);
            if actions.0 != clear_gen {
                actions.0 = clear_gen;
                dropped_actions = std::mem::take(&mut actions.1);
            }
            if let Some(added) = new_actions.take() {
                actions.1.extend(added);
            }
        },
    );
    drop(dropped_actions);
}

/// Replaces all custom menu items on `shared.menus`.
#[doc(hidden)] pub fn handle_set_menu<S: 'static>(
    shared: &Arc<Shared<S>>,
    items: impl IntoIterator<Item = MenuItem<S>>,
) -> Result<(), MenuError> {
    crate::app::shell_hooks::menu_register();
    rune_core::render_used::mark_layer_isolation();
    let Some(hooks) = dispatch_hooks() else {
        return Err(MenuError::Unsupported);
    };
    let core = shared.menus.core_or_init_with(hooks.new_core);
    let actions_slot = menu_actions(shared);
    let items = items.into_iter();
    let mut new_actions = Vec::with_capacity(items.size_hint().0);
    let descriptions: Vec<_> = items.map(|i| i.split(&mut new_actions)).collect();
    let mut new_actions = Some(new_actions);
    let mut old_actions = Vec::new();
    let res = (hooks.set)(
        core,
        descriptions,
        &mut || make_dispatch(shared),
        &mut |clear_gen| {
            let mut actions = crate::sync::lock_unpoisoned(actions_slot);
            if let Some(next) = new_actions.take() {
                old_actions = std::mem::replace(&mut *actions, (clear_gen, next)).1;
            }
        },
    );
    drop(old_actions);
    res
}
