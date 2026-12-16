//! In-window fallback pop-up menu request ([`PopupMenuRequest`]) and resolution
//! ([`Tx::resolve_popup_menu`]) for platforms without native pop-up menus (such as Linux).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use super::{PopupAnchor, PopupMenu, Show};
use crate::{PointerPress, Tx};

/// A pop-up or context-menu request handed to [`App::on_popup_menu`](crate::App::on_popup_menu)
/// on platforms where [`popup_menu_supported`](crate::popup_menu_supported) is `false` and not on
/// the web (such as Linux), or on macOS and Windows when
/// [`App::in_window_popup_menus`](crate::App::in_window_popup_menus) is enabled.
///
/// Covers every menu that flows through Rune's pop-up queue: app [`Tx::popup_menu`] calls,
/// selectable-text Copy menus, default link/image context menus, and text-field menus when
/// [`App::on_field_menu`](crate::App::on_field_menu) is not registered.
///
/// Inspect [`Self::menu`] with [`PopupMenu::entries`] (or pass the request to
/// `rune_kit::Menu::from_popup_menu`) to draw an in-window menu at [`Self::point`] /
/// [`Self::anchor_rect`], then answer with [`Tx::resolve_popup_menu`](crate::Tx::resolve_popup_menu).
///
/// ```
/// use rune::{App, AppSpec, PopupEntry, PopupMenuRequest, Tx, el};
///
/// struct S { open_menu: Option<PopupMenuRequest> }
/// let _app = App::new(AppSpec::new("demo", (480.0, 320.0), || S { open_menu: None }, |_, _| el()))
///     .on_popup_menu(|s: &mut S, req: PopupMenuRequest, _tx: &mut Tx| {
///         let _entries: &[PopupEntry] = req.menu().entries();
///         s.open_menu = Some(req);
///     });
/// ```
#[derive(Clone)]
pub struct PopupMenuRequest {
    menu: PopupMenu,
    anchor: PopupAnchor,
    point: PointerPress,
    anchor_rect: Option<[f32; 4]>,
    min_width: f32,
    positioned: Option<String>,
    /// Presentation-only open submenu path shared across clones of this open request so
    /// `rune_kit::Menu::from_popup_menu` can open and close nested submenus without requiring
    /// extra fields in app state.
    open_submenu: Rc<RefCell<Vec<usize>>>,
    /// Live open state shared across clones of this delivered request: `true` while Rune still
    /// waits for `Tx::resolve_popup_menu`, cleared to `false` once answered or dismissed.
    open: Rc<Cell<bool>>,
}

impl PartialEq for PopupMenuRequest {
    fn eq(&self, other: &Self) -> bool {
        self.menu == other.menu
            && self.anchor == other.anchor
            && self.point == other.point
            && self.anchor_rect == other.anchor_rect
            && self.min_width == other.min_width
            && self.positioned == other.positioned
    }
}

impl std::fmt::Debug for PopupMenuRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PopupMenuRequest")
            .field("menu", &self.menu)
            .field("anchor", &self.anchor)
            .field("point", &self.point)
            .field("anchor_rect", &self.anchor_rect)
            .field("min_width", &self.min_width)
            .field("positioned", &self.positioned)
            .finish()
    }
}

impl PopupMenuRequest {
    /// Builds a [`PopupMenuRequest`] in view points from a validated [`Show`] (which stores
    /// window points = view points × `zoom`).
    #[doc(hidden)] pub fn from_show(show: &Show, anchor: PopupAnchor, zoom: f32) -> Self {
        let inv = if zoom > 0.0 && zoom.is_finite() { 1.0 / zoom } else { 1.0 };
        let point = PointerPress { x: show.at.0 * inv, y: show.at.1 * inv };
        let anchor_rect = show.element.map(|[x, y, w, h]| [x * inv, y * inv, w * inv, h * inv]);
        let min_width = show.min_width * inv;
        Self {
            menu: show.menu.clone(),
            anchor,
            point,
            anchor_rect,
            min_width,
            positioned: show.positioned.clone(),
            open_submenu: Rc::new(RefCell::new(Vec::new())),
            open: Rc::new(Cell::new(true)),
        }
    }

    /// The menu to display (items, separators, disabled/checked states, shortcuts, and submenus).
    /// Read its entries with [`PopupMenu::entries`].
    ///
    /// ```
    /// # use rune::{PopupMenuRequest, Tx};
    /// fn inspect(req: &PopupMenuRequest, tx: &mut Tx) {
    ///     if req.menu().entries().is_empty() { tx.resolve_popup_menu(None); }
    /// }
    /// ```
    pub fn menu(&self) -> &PopupMenu { &self.menu }

    /// Consumes the request and returns its [`PopupMenu`].
    ///
    /// ```
    /// # use rune::{PopupMenu, PopupMenuRequest};
    /// fn take_menu(req: PopupMenuRequest) -> PopupMenu { req.into_menu() }
    /// ```
    pub fn into_menu(self) -> PopupMenu { self.menu }

    /// The anchor originally passed to [`Tx::popup_menu`] (`PopupAnchor::Key` or
    /// `PopupAnchor::Point`).
    ///
    /// ```
    /// # use rune::{PopupAnchor, PopupMenuRequest};
    /// fn is_key_anchored(req: &PopupMenuRequest) -> bool {
    ///     matches!(req.anchor(), PopupAnchor::Key(_))
    /// }
    /// ```
    pub fn anchor(&self) -> &PopupAnchor { &self.anchor }

    /// Where the menu should open, in view points: the press point for [`PopupAnchor::Point`],
    /// the anchor element's top-left when [`Self::positioned`] is set, or its bottom-left
    /// otherwise.
    ///
    /// ```
    /// # use rune::{PointerPress, PopupMenuRequest};
    /// fn coords(req: &PopupMenuRequest) -> PointerPress { req.point() }
    /// ```
    pub fn point(&self) -> PointerPress { self.point }

    /// The anchor element's drawn rectangle `[x, y, width, height]` in view points when anchored
    /// by [`PopupAnchor::Key`], or `None` for [`PopupAnchor::Point`].
    ///
    /// ```
    /// # use rune::PopupMenuRequest;
    /// fn trigger_rect(req: &PopupMenuRequest) -> Option<[f32; 4]> { req.anchor_rect() }
    /// ```
    pub fn anchor_rect(&self) -> Option<[f32; 4]> { self.anchor_rect }

    /// Minimum width for the menu in view points: the anchor element's width when anchored by
    /// [`PopupAnchor::Key`], or `0.0` for [`PopupAnchor::Point`].
    ///
    /// ```
    /// # use rune::PopupMenuRequest;
    /// fn width_floor(req: &PopupMenuRequest) -> f32 { req.min_width() }
    /// ```
    pub fn min_width(&self) -> f32 { self.min_width }

    /// The top-level selected item id set with [`PopupMenu::selected`] or [`PopupMenu::picker`],
    /// if it names a top-level item.
    ///
    /// ```
    /// # use rune::PopupMenuRequest;
    /// fn selected_item(req: &PopupMenuRequest) -> Option<&str> { req.positioned() }
    /// ```
    pub fn positioned(&self) -> Option<&str> { self.positioned.as_deref() }

    /// Whether this delivered request is still open and waiting for
    /// [`Tx::resolve_popup_menu`](crate::Tx::resolve_popup_menu).
    ///
    /// Returns `false` once answered (including immediately while a closing modal waits for commit
    /// before executing a pick) or dismissed by Rune (on window blur, anchor element removal, a
    /// superseding menu request, or window cancellation). Clones of the same request share this
    /// state, and `memo` / `memo::region` scopes that read it rebuild automatically when it flips
    /// to `false`. To query whether *any* fallback menu is open without holding the request, see
    /// [`Cx::popup_menu_fallback_open`](crate::Cx::popup_menu_fallback_open).
    ///
    /// ```
    /// # use rune::PopupMenuRequest;
    /// fn should_draw(req: &PopupMenuRequest) -> bool { req.is_open() }
    /// ```
    #[inline]
    pub fn is_open(&self) -> bool {
        let open = self.open.get();
        crate::memo::read_popup_open(&self.open, open);
        open
    }

    /// Shared open-state cell cleared by the runtime when this request leaves `Open`.
    #[inline]
    #[doc(hidden)] pub fn open_flag(&self) -> Rc<Cell<bool>> {
        Rc::clone(&self.open)
    }

    /// Presentation-only open submenu index path shared across all clones of this delivered
    /// request, for custom in-window fallback menu renderers (such as
    /// `rune_kit::Menu::from_popup_menu` or stock-`rune` design systems).
    ///
    /// Each element is the 0-based index into [`PopupMenu::entries`] at that nesting depth:
    /// empty when no submenu is open, `[2]` when top-level entry `2` is an open submenu,
    /// `[2, 0]` when entry `0` inside that submenu is also open, and so on. Because clones of
    /// the same `PopupMenuRequest` share the underlying `Rc<RefCell<Vec<usize>>>`, event
    /// handlers can update the open path without requiring extra fields in app state.
    ///
    /// # Borrowing and memoization
    ///
    /// - Keep `RefCell` borrows short-lived (for example, clone the `Vec<usize>` before walking
    ///   entries and drop the guard before invoking callbacks) so re-entrant view rebuilds or
    ///   close handlers never trigger a `BorrowMutError`.
    /// - The submenu path is presentation-only: [`PartialEq`] ignores it, and mutating it does
    ///   not automatically invalidate [`memo`](crate::memo) / [`region`](crate::region) scopes
    ///   (unlike [`Self::is_open`]). If a fallback menu is wrapped in `memo`, include a snapshot
    ///   of the path (such as `req.submenu_open_path().borrow().clone()`) in the memo key.
    ///
    /// ```
    /// use rune::{App, AppSpec, Env, PopupItem, PopupMenu, PopupMenuRequest, Tx, el};
    ///
    /// #[derive(Default)]
    /// struct S { open_menu: Option<PopupMenuRequest> }
    ///
    /// let mut rt = App::new(AppSpec::new("demo", (240.0, 160.0), S::default, |_, _| el()))
    ///     .in_window_popup_menus(true)
    ///     .on_popup_menu(|s: &mut S, req: PopupMenuRequest, _| s.open_menu = Some(req))
    ///     .headless_runtime((240.0, 160.0), Env::new(true, 1.0));
    /// rt.frame(0.0);
    /// rt.update(|_, tx: &mut Tx| {
    ///     let menu = PopupMenu::new()
    ///         .item(PopupItem::new("copy", "Copy"))
    ///         .submenu("Export", PopupMenu::new().item(PopupItem::new("pdf", "PDF")));
    ///     tx.popup_menu(menu, (16.0, 16.0), |_: &mut S, _, _| {});
    /// });
    /// rt.frame(0.0);
    ///
    /// let req = rt.state.open_menu.clone().unwrap();
    /// let clone = req.clone();
    /// assert!(req.submenu_open_path().borrow().is_empty());
    /// req.submenu_open_path().borrow_mut().push(1);
    /// assert_eq!(*clone.submenu_open_path().borrow(), [1]);
    /// assert_eq!(req, clone);
    /// ```
    #[inline]
    pub fn submenu_open_path(&self) -> Rc<RefCell<Vec<usize>>> {
        Rc::clone(&self.open_submenu)
    }
}

impl Tx {
    /// Answers the pending pop-up menu delivered to
    /// [`App::on_popup_menu`](crate::App::on_popup_menu).
    ///
    /// Pass `Some(id)` with the picked [`PopupItem::id`](crate::PopupItem::id) to run the menu's
    /// callback (or built-in selection/link/image/field action), or `None` to dismiss it. Unknown
    /// or disabled item ids are ignored and leave the menu open; calls when no fallback menu is
    /// open do nothing.
    ///
    /// ```
    /// use rune::{Tx, el};
    ///
    /// let _dark = el().on_press(|_: &mut (), tx: &mut Tx| {
    ///     tx.resolve_popup_menu(Some("dark"));
    /// });
    /// ```
    pub fn resolve_popup_menu(&mut self, id: Option<&str>) {
        crate::el::used::mark_popup_menu();
        self.cold_mut().popup_menu_resolution = Some(id.map(str::to_owned));
    }
}
