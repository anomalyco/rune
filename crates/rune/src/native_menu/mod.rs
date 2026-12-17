//! Native application, window, and Dock menus.
//!
//! - **macOS:** one App owns the process-wide menu bar at a time (the one whose window last took
//!   focus), preserving default AppKit/winit items.
//! - **Windows:** each standard OS-decorated window (`!borderless && App::titlebar` unset) gets
//!   its own Win32 menu bar holding the App's named top-level menus (`MenuItem::menu`) with
//!   submenus, separators, checked/enabled states, `WM_COMMAND` dispatch, and keyboard
//!   accelerators. Custom-titlebar (`App::titlebar`) and borderless windows keep the Win32 menu
//!   bar unattached so Rune's custom chrome is not clobbered.
//! - **Linux (with the `dbus` feature):** exports each window's named top-level menus
//!   (`MenuItem::menu`) over `com.canonical.dbusmenu` v3 on the session D-Bus and announces them
//!   to the desktop's global menu host via Wayland `org_kde_kwin_appmenu` or X11
//!   `_KDE_NET_WM_APPMENU_*` properties and `com.canonical.AppMenu.Registrar`. Reports
//!   `Cx::has_native_menubar() == true` only while a non-empty menu bar is served, announced, and
//!   `com.canonical.AppMenu.Registrar` is owned on the session bus so desktops without a global
//!   menu panel automatically keep in-window fallback bars (`rune_kit::native_menu_bar`).
//! - **iOS / iPadOS:** publishes the active App's menu tree and hardware-keyboard shortcuts into
//!   `UIMenuSystem.mainSystem` via `UIMenuBuilder`, `UIMenu`, `UIKeyCommand`, and `UICommand`
//!   (rebuilding on menu changes and validating live enabled/checked state in `validateCommand:`).
//! - **Other native platforms** (and Linux built without the `dbus` feature) return
//!   `MenuError::Unsupported`; headless scripts use the same item lookup and action dispatch on
//!   every platform.
use std::sync::Arc;
#[cfg(test)]
use crate::App;
#[cfg(all(feature = "desktop-shell", test))]
use crate::AppHandle;
use crate::app::Shared;
use crate::{Shortcut, Tx};

mod about_panel;
#[cfg(all(feature = "desktop-shell", any(test, target_os = "macos")))]
mod bar_wait;
mod edit_actions;
mod erased;
#[cfg(test)]
mod erased_tests;
#[cfg(feature = "desktop-shell")]
mod guard;
#[cfg(feature = "desktop-shell")]
pub(crate) mod hooks;
mod hub;
#[cfg(all(feature = "desktop-shell", any(test, target_os = "ios")))]
pub(crate) mod ios;
#[cfg(all(feature = "desktop-shell", any(test, all(target_os = "linux", feature = "dbus"))))]
pub(crate) mod linux;
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
pub(crate) mod macos;
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
mod default_macos;
#[cfg_attr(not(all(feature = "desktop-shell", target_os = "macos")), allow(dead_code))]
mod key_equivalent;
#[cfg(all(feature = "desktop-shell", any(test, target_os = "windows", all(target_os = "linux", feature = "dbus"))))]
mod plan;
#[cfg(test)]
mod fallback_tests;
#[cfg(all(feature = "desktop-shell", test))]
mod key_equivalent_tests;
#[cfg(all(feature = "desktop-shell", test))]
mod tests;
#[cfg(feature = "desktop-shell")]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod standard;
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
mod standard_macos;
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
mod repeat_macos;
#[cfg(all(feature = "desktop-shell", any(test, target_os = "windows")))]
pub(crate) mod win32;
#[cfg(not(feature = "desktop-shell"))]
#[path = "../desktop_shell_stubs/native_menu.rs"]
mod stubs;
#[cfg(not(feature = "desktop-shell"))]
pub(crate) use stubs::hooks;
#[cfg(not(feature = "desktop-shell"))]
use stubs::guard;
#[cfg(all(not(feature = "desktop-shell"), any(test, target_os = "ios")))]
pub(crate) use stubs::ios;

pub use about_panel::AboutPanel;
pub use edit_actions::StandardEditAction;
pub use erased::{ErasedMenu, ErasedMenuItem, ErasedMenuItemAction, MenuActionHandler};

const NATIVE_SUPPORTED: bool = cfg!(all(
    feature = "desktop-shell",
    any(
        target_os = "macos",
        target_os = "windows",
        target_os = "ios",
        all(target_os = "linux", feature = "dbus"),
    )
));
use hub::{HubCore, Presence, enqueue_core, validate};
#[cfg(test)]
pub(crate) use hub::fire;
pub(crate) use crate::app::shell_hooks::MenuGuard;
pub(crate) use hooks::register_native_menu;
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
use guard::{bar_state, ensure_default_menu};
#[cfg(target_os = "macos")]
pub(crate) use hooks::promote_default_menu;
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
pub(crate) use default_macos::set_layout_direction;
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
pub(crate) use key_equivalent::set_key_equivalent;
// Shutdown routes through `overlay::runtime_hooks::shell_presenters::native_menu_shutdown`.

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

/// Normalizes an optional app-menu title (`App::app_menu_title` / `AppHandle::set_app_menu_title`),
/// trimming surrounding whitespace and treating empty or whitespace-only strings as `None`.
pub(crate) fn normalize_app_menu_title(title: Option<&str>) -> Option<&str> {
    rune_el::runtime_pods::native_menu::normalize_app_menu_title(title)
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
    stateless: bool,
}

impl ItemMeta {
    fn new(title: String) -> Self {
        register_native_menu(); Self {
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
            stateless: false,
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
    fn call(&self, state: &mut S, tx: &mut Tx) {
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
pub struct MenuItemAction<S>(MenuAction<S>);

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
        crate::ensure_el_hooks();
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
        crate::ensure_el_hooks();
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

pub use crate::app::shell_hooks::MenuError;

fn downcast_core(core: &crate::app::shell_hooks::ErasedShellCore) -> &HubCore {
    core.downcast_ref::<HubCore>()
        .expect("MenusHub core must be native_menu::hub::HubCore")
}

pub(crate) fn core_new() -> crate::app::shell_hooks::ErasedShellCore {
    Arc::new(HubCore::default())
}

pub(crate) fn core_set_app_menu_title(
    core: &crate::app::shell_hooks::ErasedShellCore,
    title: Option<String>,
) -> bool {
    downcast_core(core).set_app_menu_title(title)
}

#[inline]
pub(crate) fn core_take_errors(core: &crate::app::shell_hooks::ErasedShellCore) -> Vec<MenuError> {
    register_native_menu();
    downcast_core(core).take_errors()
}

pub(crate) fn core_sync_app_menu_title(
    core: &crate::app::shell_hooks::ErasedShellCore,
    runtime_core: &mut crate::runtime::RuntimeCore,
) -> bool {
    downcast_core(core).sync_app_menu_title(runtime_core)
}

#[cfg(any(feature = "devtools", test))]
pub(crate) fn core_push_playground(
    core: &crate::app::shell_hooks::ErasedShellCore,
    shortcut: Option<Shortcut>,
    fire: crate::app::shell_hooks::StatelessMenuFire,
) {
    let mut meta = ItemMeta::new("Playground".into());
    meta.id = "rune.playground".into();
    meta.location = Location::Named("View".into());
    meta.equivalent = shortcut;
    meta.stateless = true;
    rune_core::render_used::mark_layer_isolation();
    downcast_core(core).push_stateless(Description { meta, kind: EntryKind::Action }, fire);
}

pub(crate) fn attach_erased(
    core: &crate::app::shell_hooks::ErasedShellCore,
    headless: bool,
) -> MenuGuard {
    let core = Arc::clone(core)
        .downcast::<HubCore>()
        .expect("MenusHub core must be native_menu::hub::HubCore");
    #[cfg(feature = "desktop-shell")]
    let inner = guard::MenuGuard::attach_core(&core, headless);
    #[cfg(not(feature = "desktop-shell"))]
    let inner = {
        let core: crate::app::shell_hooks::ErasedShellCore = core;
        let dummy = Arc::new(Shared::<()>::with_menus(
            crate::app::shell_hooks::MenusHub::from_core(core),
        ));
        guard::MenuGuard::attach(&dummy, headless)
    };
    MenuGuard::from_host(Box::new(inner))
}

#[rustfmt::skip]
#[allow(clippy::type_complexity)]
impl crate::app::shell_hooks::NativeMenuGuardHost for guard::MenuGuard {
    #[cfg(target_os = "windows")]
    #[inline] fn attach_window(&mut self, window: &winit::window::Window) { Self::attach_window(self, window); }
    #[cfg(all(test, target_os = "windows", feature = "desktop-shell"))]
    #[inline] fn attach_hwnd(&mut self, hwnd: rune_win32::Win32::Foundation::HWND) { Self::attach_hwnd(self, hwnd); }
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    #[inline] fn attach_window(&mut self, window: &winit::window::Window, wake: crate::runtime::Waker) { Self::attach_window(self, window, wake); }
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    #[inline] fn needs_window_attach(&self) -> bool { Self::needs_window_attach(self) }
    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    #[inline] fn detach_window(&mut self) { Self::detach_window(self); }
    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    #[inline] fn detach_destroyed(&mut self) { Self::detach_destroyed(self); }
    #[inline] fn has_native_menubar(&self) -> bool { Self::has_native_menubar(self) }
    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    #[inline] fn match_accelerator(&self, physical: Option<rune_el::shortcuts::PhysicalKeyCode>, logical: Option<&crate::KeyEvent>, mods: crate::Mods) -> Option<(Arc<dyn Fn() + Send + Sync>, bool)> { Self::match_accelerator(self, physical, logical, mods) }
    #[inline] fn sync_app_menu_title(&mut self, runtime_core: &mut crate::runtime::RuntimeCore) -> bool { Self::sync_app_menu_title(self, runtime_core) }
    #[inline] fn fire(&self, selector: &str) -> Result<(), MenuError> { Self::fire(self, selector) }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline] fn claim(&mut self) { Self::claim(self); }
    #[cfg(any(not(target_arch = "wasm32"), feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
    #[inline] fn drain(&mut self) { Self::drain(self); }
}

/// Forwards `App::menu_item` into `shared.menus` while `Hub::push` stays private to
/// `native_menu`.
pub(crate) fn app_menu_item<S: 'static>(shared: &Arc<Shared<S>>, item: MenuItem<S>) {
    register_native_menu();
    rune_core::render_used::mark_layer_isolation();
    shared.menus.push(shared, item);
}

/// Forwards `AppHandle::set_menu` into `shared.menus` while `Hub::set` and `MenuItem::split`
/// stay private to `native_menu`.
pub(crate) fn handle_set_menu<S: 'static>(
    shared: &Arc<Shared<S>>,
    items: impl IntoIterator<Item = MenuItem<S>>,
) -> Result<(), MenuError> {
    register_native_menu();
    rune_core::render_used::mark_layer_isolation();
    let items = items.into_iter();
    let mut actions = Vec::with_capacity(items.size_hint().0);
    let descriptions: Vec<_> = items.map(|i| i.split(&mut actions)).collect();
    shared.menus.set(shared, descriptions, actions)
}

/// The jump list as the Dock menu (`set_jump_list` on macOS).
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
pub(crate) fn set_jump_menu(list: &crate::jump_list::JumpList) {
    register_native_menu();
    macos::set_jump_menu(list);
}

#[cfg(test)]
pub(crate) use hooks::native_menu_hook_registered;
