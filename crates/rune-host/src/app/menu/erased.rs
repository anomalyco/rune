//! Type-erased, `Send + Sync` native menu action handles and menu items.
//!
//! Non-generic component libraries can construct [`ErasedMenuItem`] trees backed by
//! [`MenuActionHandler`] without threading an application state type `<S: 'static>` through public
//! widget builders, then pass them directly to [`App::menu_item_erased`](crate::App::menu_item_erased),
//! [`AppHandle::set_menu_erased`](crate::AppHandle::set_menu_erased),
//! [`MenuItem::from_erased`], or `rune_kit::Menubar::from_erased_menu_items`.

use std::sync::Arc;

use crate::states::{StateAccess, States};
use crate::{Tx, TxHandler};

use super::items::{ItemKind, ItemMeta, MenuAction, MenuItem, MenuItemAction, OwnedItemKind};

#[doc(hidden)] pub type ErasedMenuActionFn = Arc<dyn Fn(StateAccess<'_>, &mut Tx) + Send + Sync>;

/// Opaque, cheaply cloneable, `Send + Sync` type-erased action handler for native menu items
/// ([`MenuItem::with_handler`], [`MenuItem::about_with_handler`], [`ErasedMenuItem`]).
///
/// Mirrors [`TxHandler`], using `Arc` + `Send + Sync` so menu items remain `Send + Sync` for
/// cross-thread updates via [`AppHandle::set_menu`](crate::AppHandle::set_menu) and
/// [`AppHandle::set_menu_erased`](crate::AppHandle::set_menu_erased) without requiring `S: Send + Sync`.
///
/// ```
/// use rune::{ErasedMenuItem, MenuActionHandler, Tx};
///
/// struct App { opens: usize }
///
/// fn open_item(on_open: MenuActionHandler) -> ErasedMenuItem {
///     ErasedMenuItem::with_handler("Open", on_open).id("file.open").menu("File")
/// }
///
/// let _item = open_item(MenuActionHandler::new(|s: &mut App, _tx: &mut Tx| s.opens += 1));
/// ```
#[derive(Clone)]
pub struct MenuActionHandler(#[doc(hidden)] pub ErasedMenuActionFn);

impl MenuActionHandler {
    /// Creates a `MenuActionHandler` that downcasts the active state to `&mut S`, panicking on a
    /// state type mismatch. Use [`Self::try_new`] to silently skip instead.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, &mut Tx) + Send + Sync + 'static) -> Self {
        rune_core::render_used::mark_layer_isolation();
        Self(Arc::new(move |s, tx| f(s.downcast::<S>(), tx)))
    }

    /// Creates a `MenuActionHandler` using a checked cast to `&mut S` ([`StateAccess::cast`]),
    /// silently skipping when no reachable state slot holds an `S`.
    #[inline]
    pub fn try_new<S: 'static>(f: impl Fn(&mut S, &mut Tx) + Send + Sync + 'static) -> Self {
        rune_core::render_used::mark_layer_isolation();
        Self(Arc::new(move |s, tx| {
            if let Some(s) = s.cast::<S>() {
                f(s, tx);
            }
        }))
    }

    /// Creates a state-independent `MenuActionHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(&mut Tx) + Send + Sync + 'static) -> Self {
        rune_core::render_used::mark_layer_isolation();
        Self(Arc::new(move |_, tx| f(tx)))
    }

    /// Creates a `MenuActionHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, &mut Tx) + Send + Sync + 'static) -> Self {
        rune_core::render_used::mark_layer_isolation();
        Self(Arc::new(f))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, tx: &mut Tx) {
        (self.0)(state, tx);
    }

    /// Invokes this handler directly against a typed `&mut S` without needing an external
    /// [`StateAccess`].
    #[inline]
    pub fn call_typed<S: 'static>(&self, state: &mut S, tx: &mut Tx) {
        (self.0)(StateAccess::new(States::one(state)), tx);
    }

    /// Returns `true` when `self` and `other` share the same underlying `Arc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Adapts this `Send + Sync` menu handler into a UI-thread [`TxHandler`] for wiring into
    /// in-window `El` controls without duplicating callbacks.
    #[inline]
    pub fn to_tx_handler(&self) -> TxHandler {
        let handler = Arc::clone(&self.0);
        TxHandler::from_erased(move |state, tx| handler(state, tx))
    }
}

impl From<MenuActionHandler> for TxHandler {
    #[inline]
    fn from(handler: MenuActionHandler) -> Self {
        let handler = handler.0;
        TxHandler::from_erased(move |state, tx| handler(state, tx))
    }
}

impl std::fmt::Debug for MenuActionHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MenuActionHandler").finish_non_exhaustive()
    }
}

/// Unconstructible state marker for type-erased native menu trees ([`ErasedMenuItem`] and
/// [`ErasedMenuItemAction`]).
#[derive(Debug)]
pub struct ErasedMenu(#[doc(hidden)] pub ());

/// A non-generic native menu item backed by [`MenuActionHandler`] (and compatible with separators
/// and nested submenus).
///
/// Convert into any concrete [`MenuItem<S>`] via [`ErasedMenuItem::into_typed`] or
/// [`MenuItem::from_erased`], or register directly with
/// [`App::menu_item_erased`](crate::App::menu_item_erased) and
/// [`AppHandle::set_menu_erased`](crate::AppHandle::set_menu_erased).
pub type ErasedMenuItem = MenuItem<ErasedMenu>;

/// Action handle extracted from an [`ErasedMenuItem`] via [`MenuItem::action`].
pub type ErasedMenuItemAction = MenuItemAction<ErasedMenu>;

#[inline(never)]
fn erased_menu_action_handler(action: MenuAction<ErasedMenu>) -> MenuActionHandler {
    match action {
        MenuAction::Erased(handler, _) => handler,
        MenuAction::Fn(f) => MenuActionHandler::from_erased(move |_, tx| {
            let mut dummy = ErasedMenu(());
            f(&mut dummy, tx);
        }),
        MenuAction::Shared(f) => MenuActionHandler::from_erased(move |_, tx| {
            let mut dummy = ErasedMenu(());
            f(&mut dummy, tx);
        }),
    }
}

#[inline(never)]
fn handler_item_meta(title: String, replaces_about: bool) -> ItemMeta {
    let mut meta = ItemMeta::new(title);
    meta.replaces_about = replaces_about;
    meta
}

impl ErasedMenuItem {
    /// Converts this type-erased menu item (and any nested submenu tree) into a typed
    /// [`MenuItem<S>`] for registration with [`App::menu_item`](crate::App::menu_item) or
    /// [`AppHandle::set_menu`](crate::AppHandle::set_menu).
    ///
    /// Moves [`MenuActionHandler`] leaves in `O(1)` without extra wrapping or closure allocations.
    pub fn into_typed<S: 'static>(self) -> MenuItem<S> {
        struct Frame<S> {
            meta: ItemMeta,
            iter: std::vec::IntoIter<ErasedMenuItem>,
            children: Vec<MenuItem<S>>,
        }

        let mut stack: Vec<Frame<S>> = Vec::new();
        let mut current = self;
        loop {
            let MenuItem { meta, mut kind } = current;
            let mut produced = match kind.take_owned() {
                OwnedItemKind::Action(action) => MenuItem {
                    meta,
                    kind: ItemKind::Action(MenuAction::erased(erased_menu_action_handler(action))),
                },
                OwnedItemKind::Separator => MenuItem { meta, kind: ItemKind::Separator },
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
                    MenuItem { meta, kind: ItemKind::Submenu(Vec::new()) }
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

#[inline]
fn invoke_if_erased_menu<S: 'static>(f: &dyn Fn(&mut S, &mut Tx), tx: &mut Tx) -> bool {
    if std::any::TypeId::of::<S>() == std::any::TypeId::of::<ErasedMenu>() {
        let mut dummy = ErasedMenu(());
        if let Some(s) = (&mut dummy as &mut dyn std::any::Any).downcast_mut::<S>() {
            f(s, tx);
            return true;
        }
    }
    false
}

impl<S: 'static> MenuAction<S> {
    #[inline]
    #[doc(hidden)] pub fn erased(handler: MenuActionHandler) -> Self {
        Self::Erased(handler, MenuActionHandler::call_typed::<S>)
    }

    #[inline(never)]
    fn call_erased(&self, state: StateAccess<'_>, tx: &mut Tx) {
        let f: &dyn Fn(&mut S, &mut Tx) = match self {
            Self::Fn(f) => f,
            Self::Shared(f) => f.as_ref(),
            Self::Erased(h, _) => { h.call(state, tx); return; }
        };
        if !invoke_if_erased_menu(f, tx) {
            f(state.downcast::<S>(), tx);
        }
    }

    #[inline(never)]
    fn try_call_erased(&self, state: StateAccess<'_>, tx: &mut Tx) -> bool {
        let f: &dyn Fn(&mut S, &mut Tx) = match self {
            Self::Fn(f) => f,
            Self::Shared(f) => f.as_ref(),
            Self::Erased(h, _) => { h.call(state, tx); return true; }
        };
        if invoke_if_erased_menu(f, tx) { return true; }
        let Some(s) = state.cast::<S>() else { return false };
        f(s, tx);
        true
    }

    #[inline]
    fn to_tx_handler(&self) -> TxHandler {
        self.clone().into_tx_handler()
    }

    #[inline(never)]
    fn into_tx_handler(self) -> TxHandler {
        match self {
            Self::Erased(h, _) => h.into(),
            action => TxHandler::from_erased(move |state, tx| action.call_erased(state, tx)),
        }
    }

    #[inline(never)]
    fn to_action_handler(&self) -> MenuActionHandler {
        match self {
            Self::Erased(h, _) => h.clone(),
            Self::Fn(_) | Self::Shared(_) => {
                let action = self.clone();
                MenuActionHandler::from_erased(move |state, tx| action.call_erased(state, tx))
            }
        }
    }
}

impl<S: 'static> MenuItemAction<S> {
    /// Runs the menu item's action callback using an active [`StateAccess`].
    ///
    /// Type-erased actions ([`MenuItem::with_handler`], [`ErasedMenuItem`]) invoke their
    /// [`MenuActionHandler`] directly without downcasting to `S`. Typed actions downcast `state`
    /// to `&mut S` and panic on mismatch; use [`Self::try_call_erased`] to decline mismatches.
    #[inline]
    pub fn call_erased(&self, state: StateAccess<'_>, tx: &mut Tx) {
        self.0.call_erased(state, tx);
    }

    /// Runs the menu item's action callback using a checked cast on `state`, returning `true`
    /// when invoked or `false` when a typed action's state `S` is not reachable.
    ///
    /// Type-erased actions ([`MenuItem::with_handler`], [`ErasedMenuItem`]) invoke their
    /// [`MenuActionHandler`] directly without casting to `S` and return `true`.
    #[inline]
    pub fn try_call_erased(&self, state: StateAccess<'_>, tx: &mut Tx) -> bool {
        self.0.try_call_erased(state, tx)
    }

    /// Adapts this action handle into a UI-thread [`TxHandler`].
    #[inline]
    pub fn to_tx_handler(&self) -> TxHandler {
        self.0.to_tx_handler()
    }
}

impl<S: 'static> From<MenuItemAction<S>> for TxHandler {
    #[inline]
    fn from(action: MenuItemAction<S>) -> Self {
        action.0.into_tx_handler()
    }
}

impl<S: 'static> MenuItem<S> {
    /// A menu item backed by a pre-erased [`MenuActionHandler`]. Defaults to the app menu,
    /// enabled and unchecked, with its title as id. Works identically on typed [`MenuItem<S>`]
    /// and non-generic [`ErasedMenuItem`].
    #[inline]
    pub fn with_handler(title: impl Into<String>, handler: MenuActionHandler) -> Self {
        rune_core::render_used::mark_layer_isolation();
        Self { meta: handler_item_meta(title.into(), false), kind: ItemKind::Action(MenuAction::erased(handler)) }
    }

    /// Like [`Self::about`], accepting a pre-erased [`MenuActionHandler`]. Works identically on
    /// typed [`MenuItem<S>`] and non-generic [`ErasedMenuItem`].
    #[inline]
    pub fn about_with_handler(title: impl Into<String>, handler: MenuActionHandler) -> Self {
        rune_core::render_used::mark_layer_isolation();
        Self { meta: handler_item_meta(title.into(), true), kind: ItemKind::Action(MenuAction::erased(handler)) }
    }

    /// Converts a non-generic [`ErasedMenuItem`] (and any nested submenu tree) into a typed
    /// [`MenuItem<S>`], moving [`MenuActionHandler`] leaves in `O(1)`.
    #[inline]
    pub fn from_erased(item: ErasedMenuItem) -> Self {
        item.into_typed()
    }

    /// Returns a type-erased [`MenuActionHandler`] for this item when it is an action item, or
    /// `None` for separators and submenus.
    ///
    /// Items built with [`Self::with_handler`] or [`Self::about_with_handler`] clone the existing
    /// `Arc` directly with zero extra allocation; typed items wrap their action with a downcast
    /// to `&mut S`.
    pub fn erased_action(&self) -> Option<MenuActionHandler> {
        match &self.kind {
            ItemKind::Action(action) => Some(action.to_action_handler()),
            ItemKind::Separator | ItemKind::Submenu(_) => None,
        }
    }

    /// Runs this item's action using an active [`StateAccess`] when it is an enabled action item.
    /// Returns `true` if the action ran, or `false` for disabled items, separators, and submenus.
    ///
    /// Type-erased actions ([`Self::with_handler`], [`ErasedMenuItem`]) invoke their
    /// [`MenuActionHandler`] directly without downcasting to `S`.
    pub fn invoke_erased(&self, state: StateAccess<'_>, tx: &mut Tx) -> bool {
        if !self.meta.enabled {
            return false;
        }
        match &self.kind {
            ItemKind::Action(action) => {
                action.call_erased(state, tx);
                true
            }
            ItemKind::Separator | ItemKind::Submenu(_) => false,
        }
    }
}
