use std::cell::RefCell;
use std::rc::Rc;
use crate::{PointerPress, Tx};
pub mod field;
pub mod menu;
pub mod request;
pub mod selection;
pub mod style;
pub use field::{FieldMenuContext, FieldMenuRequest};
pub use menu::{PopupEntry, PopupItem, PopupMenu};
pub use request::PopupMenuRequest;
pub use selection::SelectionMenuContext;
pub use style::PopupMenuStyle;

/// Where a menu opens: over an element (by key, or a key path like `row-3/more`), or at a
/// point in window points, such as a context menu's [`PointerPress`].
#[derive(Clone, Debug, PartialEq)]
pub enum PopupAnchor {
    Key(String),
    Point(f32, f32),
}

impl From<&str> for PopupAnchor { fn from(key: &str) -> Self { Self::Key(key.into()) } }
impl From<String> for PopupAnchor { fn from(key: String) -> Self { Self::Key(key) } }
impl From<&String> for PopupAnchor { fn from(key: &String) -> Self { Self::Key(key.clone()) } }
impl From<PointerPress> for PopupAnchor { fn from(p: PointerPress) -> Self { Self::Point(p.x, p.y) } }
impl From<(f32, f32)> for PopupAnchor { fn from((x, y): (f32, f32)) -> Self { Self::Point(x, y) } }

/// Why [`crate::Runtime::resolve_popup`] could not answer a menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PopupMenuError {
    NotOpen,
    UnknownItem(String),
    Disabled(String),
}

impl std::fmt::Display for PopupMenuError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotOpen => f.write_str("no pop-up menu is open"),
            Self::UnknownItem(id) => write!(f, "the pop-up menu has no item {id:?}"),
            Self::Disabled(id) => write!(f, "pop-up menu item {id:?} is disabled"),
        }
    }
}
impl std::error::Error for PopupMenuError {}

#[doc(hidden)] pub type PickFn = Box<dyn FnOnce(crate::states::States<'_>, Option<&str>, &mut Tx)>;

#[doc(hidden)] pub struct Request {
    pub menu: PopupMenu,
    pub anchor: PopupAnchor,
    pub on_pick: PickFn,
    /// A text field's own menu, whose picks the runtime acts on.
    pub field: Option<Box<crate::runtime::field_menu::FieldMenu>>,
    /// True for text-selection menus (a field's menu or selectable text's Copy menu) that a host
    /// with `host.text_menus` takes through `take_text_menu`.
    pub text_menu: bool,
}

impl Request {
    #[doc(hidden)] pub fn validate(&self) -> Result<(), String> { self.menu.validate(&mut Default::default()) }
}

/// A `Tx`'s menu request. `Tx` is `Clone`; clones share the request and the runtime takes it once.
#[derive(Clone)]
#[doc(hidden)] pub struct Call(Rc<RefCell<Option<Request>>>);

impl Call {
    #[doc(hidden)] pub fn take(&self) -> Option<Request> { self.0.borrow_mut().take() }
}

impl std::fmt::Debug for Call {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let menu = self.0.borrow();
        f.debug_tuple("PopupMenuCall").field(&menu.as_ref().map(|r| (&r.menu, &r.anchor))).finish()
    }
}

impl Tx {
    /// Open a native pop-up menu once this handler's frame is done. `on_pick` runs, as an
    /// update would, with the picked item's id after the menu closes, or `None` when it's
    /// dismissed or this platform has no native menu ([`popup_menu_supported`]). Exactly one
    /// call per request. A menu asked for while another is open opens after it closes.
    ///
    /// ```
    /// # use rune::{PopupMenu, Tx, el};
    /// # struct Settings { theme: String }
    /// # let _ = el()
    /// .on_press(|_: &mut Settings, tx: &mut Tx| {
    ///     let menu = PopupMenu::picker([("system", "System"), ("light", "Light"), ("dark", "Dark")], "system");
    ///     tx.popup_menu(menu, "theme-button", |s: &mut Settings, picked, _| {
    ///         if let Some(id) = picked { s.theme = id.into(); }
    ///     });
    /// })
    /// # ;
    /// ```
    pub fn popup_menu<S: 'static>(
        &mut self,
        menu: PopupMenu,
        anchor: impl Into<PopupAnchor>,
        on_pick: impl FnOnce(&mut S, Option<&str>, &mut Tx) + 'static,
    ) {
        crate::el::used::mark_popup_menu();
        let on_pick: PickFn = Box::new(move |s, picked, tx| {
            // None once the playground has dropped the stage that asked.
            if let Some(s) = s.cast::<S>() { on_pick(s, picked, tx); }
        });
        let request = Request { menu, anchor: anchor.into(), on_pick, field: None, text_menu: false };
        self.cold_mut().popups.push(Call(Rc::new(RefCell::new(Some(request)))));
    }

    /// [`Self::popup_menu`] delivering the active state via [`StateAccess`](crate::StateAccess)
    /// so non-generic handlers can open native pop-up menus without naming `S`.
    ///
    /// Preserves the exact take-once request cell semantics of [`Self::popup_menu`]: `on_pick`
    /// runs at most once per request, receiving `Some(id)` on pick or `None` on dismissal or when
    /// the menu cannot open. Call [`StateAccess::cast`](crate::StateAccess::cast) inside
    /// `on_pick` to skip cleanly if a playground stage has been dropped.
    pub fn popup_menu_erased(
        &mut self,
        menu: PopupMenu,
        anchor: impl Into<PopupAnchor>,
        on_pick: impl FnOnce(crate::states::StateAccess<'_>, Option<&str>, &mut Tx) + 'static,
    ) {
        crate::el::used::mark_popup_menu();
        let on_pick: PickFn = Box::new(move |s, picked, tx| {
            on_pick(crate::states::StateAccess::new(s), picked, tx);
        });
        let request = Request { menu, anchor: anchor.into(), on_pick, field: None, text_menu: false };
        self.cold_mut().popups.push(Call(Rc::new(RefCell::new(Some(request)))));
    }

    /// Answers the pending text-field menu delivered to
    /// [`App::on_field_menu`](crate::App::on_field_menu).
    ///
    /// Pass `Some(id)` with the picked [`PopupItem::id`] to run that field action (Cut, Copy,
    /// Paste, Select All, a spelling suggestion, Learn Spelling, or a spellcheck setting), or
    /// `None` to dismiss it. Unknown or disabled item ids are ignored, and calls with no
    /// pending fallback menu do nothing.
    ///
    /// ```
    /// use rune::{Tx, el};
    ///
    /// let _copy = el().on_press(|_: &mut (), tx: &mut Tx| {
    ///     tx.resolve_field_menu(Some("copy"));
    /// });
    /// ```
    pub fn resolve_field_menu(&mut self, id: Option<&str>) {
        crate::el::used::mark_edit();
        self.cold_mut().field_menu_resolution = Some(id.map(str::to_owned));
    }
}


/// What a host opens: the menu, where its positioned item (or its top-left corner) goes, in
/// window points, and the narrowest it may be. `element` is the anchor element's rect, for a
/// host that places menus its platform's way.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct Show {
    pub menu: PopupMenu,
    pub at: (f32, f32),
    pub positioned: Option<String>,
    pub min_width: f32,
    #[cfg_attr(not(any(target_os = "windows", target_os = "macos")), allow(dead_code))]
    pub element: Option<[f32; 4]>,
}

impl Show {
    /// Over an element with a selected item, that item covers the element's top-left, as a
    /// pop-up button opens; without one, the menu drops down from the element's bottom-left.
    /// Either way it is at least as wide as the element. At a point, the menu (or its selected
    /// item) opens with its top-left corner there.
    #[doc(hidden)] pub fn new(menu: PopupMenu, anchor: &PopupAnchor, rect: [f32; 4]) -> Self {
        let positioned = menu.positioned().map(str::to_owned);
        let [x, y, w, h] = rect;
        let (at, min_width) = match anchor {
            PopupAnchor::Key(_) if positioned.is_some() => ((x, y), w),
            PopupAnchor::Key(_) => ((x, y + h), w),
            PopupAnchor::Point(..) => ((x, y), 0.0),
        };
        let element = matches!(anchor, PopupAnchor::Key(_)).then_some(rect);
        Self { menu, at, positioned, min_width, element }
    }
}
