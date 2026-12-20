//! Opt-in native system context menu setters on [`El`]: [`El::system_context_menu`] and
//! [`El::system_context_menu_handler`].
//!
//! On iOS, attaching a system context menu opts the element into UIKit's native
//! `UIContextMenuInteraction` with a lifted `UITargetedPreview` matching the element's rounded
//! bounds and a native `UIMenu` / `UIAction` tree built from the returned [`PopupMenu`].
//! Existing Rune custom context menus ([`El::on_secondary_press`]) remain unaffected.

use std::rc::Rc;

use crate::el::{El, Tx};
use crate::el::handler_set::SystemContextMenuSpec;
use crate::states::{downcast, downcast_ref};
use crate::PopupMenu;

use super::{handles::{define_erased_cached_handler, define_erased_cached_ref_handler}, zst_cache::CachedHandler};

#[doc(hidden)] pub type SystemContextMenuBuildFn = Rc<dyn Fn(crate::states::StatesRef<'_>) -> PopupMenu>;
pub type SystemContextMenuActionFn = Rc<dyn Fn(crate::states::States<'_>, &str, &mut Tx)>;

define_erased_cached_ref_handler! {
    /// Opaque, cheaply cloneable single-`Rc` builder with signature `(&S) -> PopupMenu`.
    ///
    /// Fits [`El::system_context_menu_handler`].
    "a" SystemContextMenuBuildHandler(SystemContextMenuBuildFn): fn() -> PopupMenu;
}

define_erased_cached_handler! {
    /// Opaque, cheaply cloneable single-`Rc` action handler with signature
    /// `(&mut S, &str, &mut Tx)`.
    ///
    /// Fits [`El::system_context_menu_handler`].
    "a" SystemContextMenuActionHandler(SystemContextMenuActionFn): fn(id: &str, tx: &mut Tx);
}

impl El {
    /// Opts this element into the platform's native system context menu with a lifted preview
    /// (`UIContextMenuInteraction` with `UITargetedPreview` on iOS).
    ///
    /// `build` runs on demand when the system context menu is requested and returns a
    /// [`PopupMenu`](crate::PopupMenu) describing actions, separators, submenus, SF Symbols
    /// ([`PopupItem::symbol`](crate::PopupItem::symbol)), enabled/checked states, and destructive
    /// styling ([`PopupItem::destructive`](crate::PopupItem::destructive)). Returning an empty
    /// [`PopupMenu`](crate::PopupMenu) suppresses the native menu for that interaction.
    ///
    /// `on_action` runs on the app thread when the user selects an enabled item, receiving the
    /// picked [`PopupItem::id`](crate::PopupItem::id) and a [`Tx`](crate::Tx) so state changes
    /// commit and animate through the normal Rune transaction pipeline.
    ///
    /// Stored behind `HandlersRare` so elements without a system context menu pay zero inline
    /// bytes. On non-iOS and headless targets, query and invoke targets through
    /// [`Runtime::system_context_menu_at`](crate::Runtime::system_context_menu_at) and
    /// [`Runtime::invoke_system_context_menu_action`](crate::Runtime::invoke_system_context_menu_action).
    #[inline] pub fn system_context_menu<S: 'static>(
        self,
        build: impl Fn(&S) -> PopupMenu + 'static,
        on_action: impl Fn(&mut S, &str, &mut Tx) + 'static,
    ) -> Self {
        let build = <SystemContextMenuBuildFn as CachedHandler>::get_or_init::<OnSystemContextMenuBuild, S, _>(
            build,
            |f| -> SystemContextMenuBuildFn { Rc::new(move |s| f(downcast_ref::<S>(s))) },
        );
        let on_action = <SystemContextMenuActionFn as CachedHandler>::get_or_init::<OnSystemContextMenuAction, S, _>(
            on_action, |f| -> SystemContextMenuActionFn { Rc::new(move |s, id, tx| f(downcast::<S>(s), id, tx)) },
        );
        self.system_context_menu_handler(SystemContextMenuBuildHandler(build), SystemContextMenuActionHandler(on_action))
    }

    /// [`El::system_context_menu`] accepting pre-erased [`SystemContextMenuBuildHandler`] and
    /// [`SystemContextMenuActionHandler`] handles without extra `Rc` allocation.
    #[inline(never)]
    pub fn system_context_menu_handler(
        mut self,
        build: SystemContextMenuBuildHandler,
        on_action: SystemContextMenuActionHandler,
    ) -> Self {
        self.handlers.system_context_menu = Some(Box::new(SystemContextMenuSpec {
            build: build.0,
            on_action: on_action.0,
        }));
        self
    }
}

struct OnSystemContextMenuBuild;
struct OnSystemContextMenuAction;