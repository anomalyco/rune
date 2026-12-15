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

use super::{ItemKind, MenuAction, MenuItem, MenuItemAction};

type ErasedMenuActionFn = Arc<dyn Fn(StateAccess<'_>, &mut Tx) + Send + Sync>;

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
pub struct MenuActionHandler(pub(super) ErasedMenuActionFn);

impl MenuActionHandler {
    /// Creates a `MenuActionHandler` that downcasts the active state to `&mut S`, panicking on a
    /// state type mismatch. Use [`Self::try_new`] to silently skip instead.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, &mut Tx) + Send + Sync + 'static) -> Self {
        rune_render::layers::register_layer_effects();
        Self(Arc::new(move |s, tx| f(s.downcast::<S>(), tx)))
    }

    /// Creates a `MenuActionHandler` using a checked cast to `&mut S` ([`StateAccess::cast`]),
    /// silently skipping when no reachable state slot holds an `S`.
    #[inline]
    pub fn try_new<S: 'static>(f: impl Fn(&mut S, &mut Tx) + Send + Sync + 'static) -> Self {
        rune_render::layers::register_layer_effects();
        Self(Arc::new(move |s, tx| {
            if let Some(s) = s.cast::<S>() {
                f(s, tx);
            }
        }))
    }

    /// Creates a state-independent `MenuActionHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(&mut Tx) + Send + Sync + 'static) -> Self {
        rune_render::layers::register_layer_effects();
        Self(Arc::new(move |_, tx| f(tx)))
    }

    /// Creates a `MenuActionHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, &mut Tx) + Send + Sync + 'static) -> Self {
        rune_render::layers::register_layer_effects();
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
pub struct ErasedMenu(());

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

fn into_typed_action<S: 'static>(action: MenuAction<ErasedMenu>) -> MenuAction<S> {
    match action {
        MenuAction::Erased(handler) => MenuAction::Erased(handler),
        MenuAction::Fn(f) => MenuAction::Erased(MenuActionHandler::new::<ErasedMenu>(f)),
        MenuAction::Shared(f) => {
            MenuAction::Erased(MenuActionHandler::new::<ErasedMenu>(move |s, tx| f(s, tx)))
        }
    }
}

impl ErasedMenuItem {
    /// Converts this type-erased menu item (and any nested submenu tree) into a typed
    /// [`MenuItem<S>`] for registration with [`App::menu_item`](crate::App::menu_item) or
    /// [`AppHandle::set_menu`](crate::AppHandle::set_menu).
    ///
    /// Moves [`MenuActionHandler`] leaves in `O(1)` without extra wrapping or closure allocations.
    pub fn into_typed<S: 'static>(self) -> MenuItem<S> {
        let kind = match self.kind {
            ItemKind::Action(action) => ItemKind::Action(into_typed_action(action)),
            ItemKind::Separator => ItemKind::Separator,
            ItemKind::Submenu(children) => {
                ItemKind::Submenu(children.into_iter().map(Self::into_typed).collect())
            }
        };
        MenuItem { meta: self.meta, kind }
    }
}