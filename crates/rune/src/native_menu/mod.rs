//! Native application, window, and Dock menus.
//!
//! - **macOS:** one App owns the process-wide menu bar at a time (the one whose window last took
//!   focus), preserving default AppKit/winit items.
//! - **Windows:** each standard OS-decorated window (`!borderless && App::titlebar` unset) gets
//!   its own Win32 menu bar holding the App's named top-level menus (`MenuItem::menu`) with
//!   submenus, separators, checked/enabled states, `WM_COMMAND` dispatch, and keyboard
//!   accelerators. Custom-titlebar (`App::titlebar`) and borderless windows keep the Win32 menu
//!   bar unattached so Rune's custom chrome is not clobbered.
//! - **iOS / iPadOS:** publishes the active App's menu tree and hardware-keyboard shortcuts into
//!   `UIMenuSystem.mainSystem` via `UIMenuBuilder`, `UIMenu`, `UIKeyCommand`, and `UICommand`
//!   (rebuilding on menu changes and validating live enabled/checked state in `validateCommand:`).
//! - **Other native platforms** return `MenuError::Unsupported`; headless scripts use the same
//!   item lookup and action dispatch on every platform.
use std::sync::{Arc, Mutex};
use crate::machine::{Attempt, Seq};
use crate::{App, AppHandle, Shortcut, Tx, app::Shared};

mod about_panel;
#[cfg(any(test, target_os = "macos"))]
mod bar_wait;
mod edit_actions;
mod guard;
#[cfg(any(test, target_os = "ios"))]
pub(crate) mod ios;
#[cfg(target_os = "macos")]
pub(crate) mod macos;
#[cfg(target_os = "macos")]
mod default_macos;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod key_equivalent;
#[cfg(test)]
mod fallback_tests;
#[cfg(test)]
mod key_equivalent_tests;
#[cfg(test)]
mod tests;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod standard;
#[cfg(target_os = "macos")]
mod standard_macos;
#[cfg(target_os = "macos")]
mod repeat_macos;
#[cfg(any(test, target_os = "windows"))]
pub(crate) mod win32;

pub use about_panel::AboutPanel;
pub use edit_actions::StandardEditAction;

const NATIVE_SUPPORTED: bool =
    cfg!(any(target_os = "macos", target_os = "windows", target_os = "ios"));
pub(crate) use guard::MenuGuard;
#[cfg(target_os = "macos")]
pub(crate) use guard::{
    bar_ready, bar_waits, ensure_default_menu, list_window, promote_default_menu,
};
#[cfg(target_os = "macos")]
use guard::bar_state;
#[cfg(target_os = "macos")]
pub(crate) use default_macos::set_layout_direction;
#[cfg(target_os = "macos")]
pub(crate) use standard_macos::{adopt as adopt_standard_view, install as install_standard_menus, settle as settle_standard_menus};
#[cfg(target_os = "macos")]
pub(crate) use key_equivalent::set_key_equivalent;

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

type Location = MenuLocation;

/// Normalizes an explicit menu access key, rejecting control characters, whitespace, and `&`
/// (which cannot serve as a Win32 mnemonic prefix).
pub(crate) fn normalize_access_key(key: char) -> Option<char> {
    (!key.is_control() && !key.is_whitespace() && key != '&').then_some(key)
}

#[derive(Clone)]
struct ItemMeta {
    id: String,
    title: String,
    location: Location,
    after: Option<String>,
    equivalent: Option<Shortcut>,
    access_key: Option<char>,
    menu_access_key: Option<char>,
    keys_first: bool,
    enabled: bool,
    checked: bool,
    checkable: bool,
    alternate: bool,
    replaces_about: bool,
}

impl ItemMeta {
    fn new(title: String) -> Self {
        Self {
            id: title.clone(),
            title,
            location: Location::App,
            after: None,
            equivalent: None,
            access_key: None,
            menu_access_key: None,
            keys_first: false,
            enabled: true,
            checked: false,
            checkable: false,
            alternate: false,
            replaces_about: false,
        }
    }
}

#[derive(Clone)]
enum EntryKind {
    Action,
    Separator,
    Submenu(Vec<Description>),
}

#[derive(Clone)]
struct Description {
    meta: ItemMeta,
    kind: EntryKind,
}

enum MenuAction<S> {
    Fn(fn(&mut S, &mut Tx)),
    #[allow(clippy::type_complexity)]
    Shared(Arc<dyn Fn(&mut S, &mut Tx) + Send + Sync>),
}

impl<S> Clone for MenuAction<S> {
    fn clone(&self) -> Self {
        match self {
            Self::Fn(f) => Self::Fn(*f),
            Self::Shared(f) => Self::Shared(Arc::clone(f)),
        }
    }
}

impl<S> MenuAction<S> {
    fn call(&self, state: &mut S, tx: &mut Tx) {
        match self {
            Self::Fn(f) => f(state, tx),
            Self::Shared(f) => f(state, tx),
        }
    }
}

/// Cheaply cloneable action handle extracted from a [`MenuItem`] via [`MenuItem::action`].
///
/// Allows in-window menu bars (such as `rune_kit::Menubar::from_menu_items`) to invoke the exact
/// same callback as a native menu pick without duplicating handlers.
pub struct MenuItemAction<S>(MenuAction<S>);

impl<S> Clone for MenuItemAction<S> {
    fn clone(&self) -> Self { Self(self.0.clone()) }
}

impl<S> MenuItemAction<S> {
    /// Runs the menu item's action callback on `state` and `tx`.
    pub fn call(&self, state: &mut S, tx: &mut Tx) { self.0.call(state, tx); }
}

enum ItemKind<S> {
    Action(MenuAction<S>),
    Separator,
    Submenu(Vec<MenuItem<S>>),
}

impl<S> Clone for ItemKind<S> {
    fn clone(&self) -> Self {
        match self {
            Self::Action(action) => Self::Action(action.clone()),
            Self::Separator => Self::Separator,
            Self::Submenu(children) => Self::Submenu(children.clone()),
        }
    }
}

/// A custom native item. Defaults to the app menu (after its About item, in the order given),
/// enabled and unchecked, with its title as id. Picking an item (or pressing its key
/// equivalent) animates like an in-window input handler unless the action calls
/// [`Tx::instant`] or [`Tx::settle`].
pub struct MenuItem<S> {
    meta: ItemMeta,
    kind: ItemKind<S>,
}

impl<S> Clone for MenuItem<S> {
    fn clone(&self) -> Self {
        Self { meta: self.meta.clone(), kind: self.kind.clone() }
    }
}

impl<S> MenuItem<S> {
    pub fn new(title: impl Into<String>, action: fn(&mut S, &mut Tx)) -> Self {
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
    /// Call [`AboutPanel::show`] inside `action` to display AppKit's standard About panel with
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
    /// Explicit mnemonic access key for this item or submenu on Windows (for example `'s'` on
    /// `"Save & Close"` underlines `S` while keeping the literal `&`). Appends `(&X)` when the
    /// character does not appear in the title. Does not alter `title` or the default `id`. Control
    /// characters, whitespace, and `&` are ignored. Ignored on macOS.
    pub fn access_key(mut self, key: char) -> Self {
        self.meta.access_key = normalize_access_key(key);
        self
    }
    /// Explicit mnemonic access key for the named top-level menu ([`Self::menu`]) that holds this
    /// item on Windows (for example `'f'` on `"File"` emits `&File` so `Alt+F` opens it). When
    /// multiple items in the same top-level menu set one, the first wins. Does not alter menu
    /// grouping or `Label::Menu` lookup. Control characters, whitespace, and `&` are ignored.
    /// Ignored on macOS.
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
    /// Whether this item was constructed with [`Self::about`].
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
    /// [`walk_leaves`].
    fn split(self, actions: &mut Vec<MenuAction<S>>) -> Description {
        let kind = match self.kind {
            ItemKind::Action(action) => {
                actions.push(action);
                EntryKind::Action
            }
            ItemKind::Separator => EntryKind::Separator,
            ItemKind::Submenu(items) => {
                let children = items.into_iter().map(|child| child.split(actions)).collect();
                EntryKind::Submenu(children)
            }
        };
        Description { meta: self.meta, kind }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuError {
    Unsupported,
    NotRunning,
    InUse,
    Invalid(String),
    UnknownItem(String),
    AmbiguousTitle(String),
    Disabled(String),
    Backend(String),
}
impl std::fmt::Display for MenuError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported => f.write_str("native menus are unsupported on this platform"),
            Self::NotRunning => f.write_str("the menu's app is not running"),
            Self::InUse => f.write_str("another Rune app owns the native menu"),
            Self::Invalid(message) => write!(f, "invalid menu: {message}"),
            Self::UnknownItem(item) => write!(f, "unknown menu item: {item}"),
            Self::AmbiguousTitle(item) => write!(f, "ambiguous menu title: {item}; use its id"),
            Self::Disabled(item) => write!(f, "menu item is disabled: {item}"),
            Self::Backend(message) => write!(f, "native menu: {message}"),
        }
    }
}
impl std::error::Error for MenuError {}

/// Whether an App's window is running, and whether it runs with no native menu bar.
enum Presence {
    /// No window of the App runs: `set_menu` says NotRunning and a click goes nowhere.
    Absent,
    /// A window runs. Headless runs the menu actions on the state thread with no bar.
    Running { headless: bool },
}
impl Presence {
    fn running(&self) -> bool { matches!(self, Self::Running { .. }) }
    fn headless(&self) -> bool { matches!(self, Self::Running { headless: true }) }
}

struct CoreState {
    descriptions: Vec<Description>,
    /// Incremented whenever `descriptions` is cleared without holding the typed actions lock, so
    /// the typed table discards stale actions before its next read or write.
    clear_gen: u64,
    /// Each new set of items is a new attempt: a click on an item from an earlier set, or a
    /// guard that drained one, is stale. It is the version of `descriptions`, so it outlives a run.
    revision: Seq,
    presence: Presence,
    errors: Vec<MenuError>,
}

impl CoreState {
    fn clear(&mut self) {
        self.descriptions.clear();
        self.clear_gen += 1;
    }

    fn check_set(&self, descriptions: &[Description]) -> Result<(), MenuError> {
        if !NATIVE_SUPPORTED && !self.presence.headless() { return Err(MenuError::Unsupported); }
        if !self.presence.running() { return Err(MenuError::NotRunning); }
        validate(descriptions)
    }
}

struct HubCore {
    state: Mutex<CoreState>,
}

impl Default for HubCore {
    fn default() -> Self {
        Self {
            state: Mutex::new(CoreState {
                descriptions: Vec::new(),
                clear_gen: 0,
                revision: Seq::default(),
                presence: Presence::Absent,
                errors: Vec::new(),
            }),
        }
    }
}

impl HubCore {
    fn take_errors(&self) -> Vec<MenuError> {
        std::mem::take(&mut crate::sync::lock_unpoisoned(&self.state).errors)
    }
}

pub(crate) struct Hub<S> {
    core: Arc<HubCore>,
    actions: Mutex<(u64, Vec<MenuAction<S>>)>,
}

impl<S> Default for Hub<S> {
    fn default() -> Self {
        Self { core: Arc::default(), actions: Mutex::new((0, Vec::new())) }
    }
}

impl<S> Hub<S> {
    fn push(&self, item: MenuItem<S>) {
        let mut new_actions = Vec::new();
        let description = item.split(&mut new_actions);
        let dropped_actions = {
            let mut state = crate::sync::lock_unpoisoned(&self.core.state);
            let mut actions = crate::sync::lock_unpoisoned(&self.actions);
            let cleared = if actions.0 != state.clear_gen {
                actions.0 = state.clear_gen;
                std::mem::take(&mut actions.1)
            } else {
                Vec::new()
            };
            state.descriptions.push(description);
            actions.1.extend(new_actions);
            state.revision.next();
            cleared
        };
        drop(dropped_actions);
    }

    fn set(&self, descriptions: Vec<Description>, new_actions: Vec<MenuAction<S>>) -> Result<(), MenuError> {
        let (old_descriptions, old_actions) = {
            let mut state = crate::sync::lock_unpoisoned(&self.core.state);
            state.check_set(&descriptions)?;
            let mut actions = crate::sync::lock_unpoisoned(&self.actions);
            let old_descriptions = std::mem::replace(&mut state.descriptions, descriptions);
            let old_actions = std::mem::replace(&mut *actions, (state.clear_gen, new_actions)).1;
            state.revision.next();
            (old_descriptions, old_actions)
        };
        drop((old_descriptions, old_actions));
        Ok(())
    }

    fn resolve_action(&self, revision: Attempt, id: &str) -> Option<MenuAction<S>> {
        let state = crate::sync::lock_unpoisoned(&self.core.state);
        if !state.presence.running() || state.revision.current() != revision { return None; }
        let (index, _) = lookup(&state, id).ok()?;
        let actions = crate::sync::lock_unpoisoned(&self.actions);
        (actions.0 == state.clear_gen).then(|| actions.1.get(index).cloned()).flatten()
    }
}

fn validate(descriptions: &[Description]) -> Result<(), MenuError> {
    // App-defined menu item ids (trusted internal keys): Fx hashing, membership only.
    let mut ids =
        rustc_hash::FxHashSet::with_capacity_and_hasher(descriptions.len(), Default::default());
    let mut has_about = false;
    validate_entries(descriptions, false, &mut ids, &mut has_about)
}

fn validate_entries<'a>(
    descriptions: &'a [Description],
    nested: bool,
    ids: &mut rustc_hash::FxHashSet<&'a str>,
    has_about: &mut bool,
) -> Result<(), MenuError> {
    for d in descriptions {
        if nested {
            if d.meta.location != Location::App {
                return Err(MenuError::Invalid("submenu item cannot set menu or dock".into()));
            }
            if d.meta.replaces_about {
                return Err(MenuError::Invalid("about item must be in the app menu".into()));
            }
        } else {
            if matches!(&d.meta.location, Location::Named(title) if title.trim().is_empty()) {
                return Err(MenuError::Invalid("empty menu title".into()));
            }
            if d.meta.replaces_about {
                if d.meta.location != Location::App { return Err(MenuError::Invalid("about item must be in the app menu".into())); }
                if d.meta.after.is_some() { return Err(MenuError::Invalid("about item cannot use after".into())); }
                if d.meta.alternate { return Err(MenuError::Invalid("about item cannot be an alternate".into())); }
                if *has_about { return Err(MenuError::Invalid("duplicate about item".into())); }
                *has_about = true;
            }
        }
        match &d.kind {
            EntryKind::Separator => {}
            EntryKind::Action => {
                if d.meta.id.trim().is_empty() || d.meta.title.trim().is_empty() {
                    return Err(MenuError::Invalid("empty id or title".into()));
                }
                if !ids.insert(d.meta.id.as_str()) {
                    return Err(MenuError::Invalid(format!("duplicate id {}", d.meta.id)));
                }
            }
            EntryKind::Submenu(children) => {
                if d.meta.title.trim().is_empty() {
                    return Err(MenuError::Invalid("empty submenu title".into()));
                }
                validate_entries(children, true, ids, has_about)?;
            }
        }
    }
    Ok(())
}

impl<S: 'static> App<S> {
    /// Add a custom native item at startup. Deferred failures (including Unsupported on
    /// unsupported platforms such as Linux/web) are available through AppHandle::take_menu_errors().
    /// On Windows, named menus (`MenuItem::menu`) attach as a Win32 menu bar on standard
    /// OS-decorated windows; custom-titlebar (`App::titlebar`) and borderless windows keep the
    /// Win32 menu bar unattached so Rune's custom chrome is not clobbered.
    pub fn menu_item(self, item: MenuItem<S>) -> Self {
        self.shared.menus.push(item);
        self
    }
}
impl<S: 'static> AppHandle<S> {
    /// Replace all this App's custom items, preserving native defaults on macOS, rebuilding
    /// the attached Win32 menu bar on standard OS-decorated Windows windows, and rebuilding
    /// `UIMenuSystem.mainSystem` on iOS / iPadOS. Validates and queues the new snapshot;
    /// enabled/checked changes reach the native menu bar on the next event-loop drain. Native
    /// installation failures are retained by take_menu_errors(). On unsupported platforms
    /// (Linux, web, Android) this returns Unsupported without changing anything (except inside a
    /// headless run). Named top-level menus also take the app's current labels
    /// (`rune::set_labels`), so an app calls this again after its language changes.
    pub fn set_menu(&self, items: impl IntoIterator<Item = MenuItem<S>>) -> Result<(), MenuError> {
        let items = items.into_iter();
        let mut actions = Vec::with_capacity(items.size_hint().0);
        let descriptions: Vec<_> = items.map(|i| i.split(&mut actions)).collect();
        self.shared.menus.set(descriptions, actions)?;
        self.shared.core.wake();
        Ok(())
    }
    #[inline]
    pub fn take_menu_errors(&self) -> Vec<MenuError> {
        self.shared.menus.core.take_errors()
    }
}

struct LeafMatch<'a> {
    index: usize,
    id: &'a str,
    enabled: bool,
}

fn walk_leaves<'a>(
    entries: &'a [Description],
    ancestors_enabled: bool,
    next_index: &mut usize,
    visit: &mut impl FnMut(usize, &'a Description, bool),
) {
    for d in entries {
        match &d.kind {
            EntryKind::Separator => {}
            EntryKind::Action => {
                let index = *next_index;
                *next_index += 1;
                visit(index, d, ancestors_enabled && d.meta.enabled);
            }
            EntryKind::Submenu(children) => {
                walk_leaves(children, ancestors_enabled && d.meta.enabled, next_index, visit);
            }
        }
    }
}

fn lookup(state: &CoreState, selector: &str) -> Result<(usize, String), MenuError> {
    if !state.presence.running() { return Err(MenuError::NotRunning); }
    let mut by_id: Option<LeafMatch<'_>> = None;
    let mut by_title: Option<LeafMatch<'_>> = None;
    let mut title_ambiguous = false;
    let mut next_index = 0;
    walk_leaves(&state.descriptions, true, &mut next_index, &mut |index, d, enabled| {
        if by_id.is_none() && d.meta.id == selector {
            by_id = Some(LeafMatch { index, id: &d.meta.id, enabled });
        }
        if d.meta.title == selector {
            if by_title.is_some() {
                title_ambiguous = true;
            } else {
                by_title = Some(LeafMatch { index, id: &d.meta.id, enabled });
            }
        }
    });
    let found = if let Some(found) = by_id {
        found
    } else if title_ambiguous {
        return Err(MenuError::AmbiguousTitle(selector.into()));
    } else {
        by_title.ok_or_else(|| MenuError::UnknownItem(selector.into()))?
    };
    if !found.enabled { return Err(MenuError::Disabled(selector.into())); }
    Ok((found.index, found.id.to_owned()))
}

/// The window host, for a key press it maps to `key`: what to do if no handler takes it, when
/// a menu item (a standard ⌘W or ⌘M, or `MenuItem::keys_first`) is handing Rune that key.
/// The jump list as the Dock menu (`set_jump_list` on macOS).
#[cfg(target_os = "macos")]
pub(crate) fn set_jump_menu(list: &crate::jump_list::JumpList) {
    macos::set_jump_menu(list);
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn take_unhandled(key: Option<&crate::KeyEvent>) -> Option<crate::runtime::Unhandled> {
    #[cfg(target_os = "macos")]
    { key.and_then(standard_macos::take_unhandled) }
    #[cfg(not(target_os = "macos"))]
    { let _ = key; None }
}

type Dispatch = Arc<dyn Fn(Attempt, String) + Send + Sync>;

fn enqueue_core(core: &HubCore, dispatch: &dyn Fn(Attempt, String), selector: &str, expected: Option<Attempt>) -> Result<(), MenuError> {
    let state = crate::sync::lock_unpoisoned(&core.state);
    let revision = state.revision.current();
    if expected.is_some_and(|r| r != revision) { return Ok(()); }
    let (_, id) = lookup(&state, selector)?;
    drop(state);
    dispatch(revision, id);
    Ok(())
}

fn dispatch_typed<S: 'static>(shared: &Arc<Shared<S>>, revision: Attempt, id: String) {
    let weak = Arc::downgrade(shared);
    AppHandle { shared: shared.clone() }.update(move |s, tx| {
        let Some(shared) = weak.upgrade() else { return };
        if let Some(action) = shared.menus.resolve_action(revision, &id) {
            // A menu pick or key equivalent is user input traveling via `AppHandle::update`;
            // ask for motion so it animates like `on_press`/`on_key` unless the handler opts out
            // with `tx.instant()` or `tx.settle()`.
            tx.animated();
            action.call(s, tx);
        }
    });
}

#[cfg(test)]
pub(crate) fn fire<S: 'static>(shared: &Arc<Shared<S>>, selector: &str) -> Result<(), MenuError> {
    enqueue_core(&shared.menus.core, &|revision, id| dispatch_typed(shared, revision, id), selector, None)
}


