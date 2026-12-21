//! Selectable-text context menu customization setters on [`El`]: [`El::selection_menu`] and
//! [`El::selection_menu_handler`].
//!
//! Lets apps extend or filter Rune's built-in selectable-text, link, and image context menus
//! across desktop pop-up menus and the iOS native edit menu without replacing right-click word
//! selection, touch long-press handles, or built-in Copy / Link / Image actions.

use std::rc::Rc;

use crate::el::handler_set::SelectionMenuSpec;
use crate::el::{El, Tx};
use crate::states::{downcast, downcast_ref};
use crate::{PopupMenu, SelectionMenuContext};

use super::{handles::{define_erased_cached_handler, define_erased_cached_ref_handler}, zst_cache::CachedHandler};

#[doc(hidden)] pub type SelectionMenuBuildFn =
    Rc<dyn Fn(crate::states::StatesRef<'_>, &SelectionMenuContext, PopupMenu) -> PopupMenu>;
#[doc(hidden)] pub type SelectionMenuPickFn =
    Rc<dyn Fn(crate::states::States<'_>, &str, &SelectionMenuContext, &mut Tx)>;

define_erased_cached_ref_handler! {
    /// Opaque, cheaply cloneable single-`Rc` builder with signature
    /// `(&S, &SelectionMenuContext, PopupMenu) -> PopupMenu`.
    ///
    /// Fits [`El::selection_menu_handler`].
    "a" SelectionMenuBuildHandler(SelectionMenuBuildFn): fn(ctx: &SelectionMenuContext, menu: PopupMenu) -> PopupMenu;
}

define_erased_cached_handler! {
    /// Opaque, cheaply cloneable single-`Rc` pick handler with signature
    /// `(&mut S, &str, &SelectionMenuContext, &mut Tx)`.
    ///
    /// Fits [`El::selection_menu_handler`].
    "a" SelectionMenuPickHandler(SelectionMenuPickFn): fn(id: &str, ctx: &SelectionMenuContext, tx: &mut Tx);
}

impl El {
    /// Extends or customizes the context menu opened on selectable text, inline links, or opted-in
    /// images inside this element (on the leaf itself or on an enclosing container such as a
    /// [`El::selection_group`], Markdown view, or CodeView) across desktop pop-up menus and the
    /// iOS native edit menu.
    ///
    /// `build` receives read-only app state `&S`, a [`SelectionMenuContext`], and Rune's built-in
    /// [`PopupMenu`] (Copy, and link or image items where they apply), returning the menu to show.
    /// Returning an empty [`PopupMenu`] suppresses opening the menu while preserving right-click
    /// word selection and touch selection handles.
    ///
    /// `on_pick` runs when the user selects any enabled item whose id is not one of Rune's
    /// built-in ids (`"copy"`, `"open-link"`, `"copy-link"`, `"save-image-as"`, `"copy-image"`,
    /// `"copy-image-address"`).
    ///
    /// Stored behind `HandlersRare` so elements without a selection menu pay zero inline bytes.
    /// Never fires on [`El::secure`] or [`El::redacted`] nodes, even when attached to an enclosing
    /// container. An [`El::on_secondary_press`] on the same or a nearer node still wins, while a
    /// nearer `selection_menu` wins over an outer `on_secondary_press`.
    #[inline] pub fn selection_menu<S: 'static>(
        self,
        build: impl Fn(&S, &SelectionMenuContext, PopupMenu) -> PopupMenu + 'static,
        on_pick: impl Fn(&mut S, &str, &SelectionMenuContext, &mut Tx) + 'static,
    ) -> Self {
        let build = <SelectionMenuBuildFn as CachedHandler>::get_or_init::<OnSelectionMenuBuild, S, _>(build, |f| -> SelectionMenuBuildFn {
            Rc::new(move |s, ctx, menu| f(downcast_ref::<S>(s), ctx, menu))
        });
        let on_pick = <SelectionMenuPickFn as CachedHandler>::get_or_init::<OnSelectionMenuPick, S, _>(on_pick, |f| -> SelectionMenuPickFn {
            Rc::new(move |s, id, ctx, tx| f(downcast::<S>(s), id, ctx, tx))
        });
        self.selection_menu_handler(SelectionMenuBuildHandler(build), SelectionMenuPickHandler(on_pick))
    }

    /// [`El::selection_menu`] accepting pre-erased [`SelectionMenuBuildHandler`] and
    /// [`SelectionMenuPickHandler`] handles without extra `Rc` allocation.
    #[inline(never)]
    pub fn selection_menu_handler(
        mut self,
        build: SelectionMenuBuildHandler,
        on_pick: SelectionMenuPickHandler,
    ) -> Self {
        crate::el::used::mark_selection();
        self.handlers.selection_menu = Some(Box::new(SelectionMenuSpec {
            build: build.0,
            on_pick: on_pick.0,
        }));
        self
    }
}

struct OnSelectionMenuBuild;
struct OnSelectionMenuPick;