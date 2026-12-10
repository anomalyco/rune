//! Native pop-up and context menus. A handler asks with [`Tx::popup_menu`]; once the handler's
//! frame is done the window opens the menu, and the callback runs with the picked item's id, or
//! `None` when the menu is dismissed. The answer goes through the same path as
//! [`Runtime::update`], so it commits on the next frame.
//!
//! - macOS: an `NSMenu` popped up in the window's view, overlays included. Rune keeps drawing
//!   while the menu tracks: frames, display-link pacing and animations keep running.
//! - Windows: a `TrackPopupMenuEx` menu owned by the window, light or dark as the window's
//!   content is. It drops down below an element anchor, as Windows menus do, and Rune keeps
//!   drawing while it tracks: frames, wakes, timers and overlays.
//! - Other platforms: [`popup_menu_supported`] is false and the callback gets `None` at once.
//! - Headless runs: the menu stays open in `--tree` (`popupMenu`) until a script's
//!   `{"type": "menu-pick", "id": "dark"}` or `{"type": "menu-cancel"}` answers it.

use std::cell::RefCell;
use std::rc::Rc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

use serde_json::{Value, json};
#[cfg(not(target_arch = "wasm32"))]
use winit::window::Window;

#[cfg(not(target_arch = "wasm32"))]
use crate::runtime::Waker;
#[cfg(test)]
use crate::Runtime;
use crate::{PointerPress, Shortcut, Tx};

mod request;
mod style;
pub use request::PopupMenuRequest;
pub use style::PopupMenuStyle;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as host;
#[cfg(target_os = "macos")]
pub(crate) use macos::will_suppress_left_mouse_down;
#[cfg(target_os = "windows")]
mod win32;
#[cfg(target_os = "windows")]
use win32 as host;
#[cfg(target_os = "windows")]
pub(crate) use win32::{Turns, enter_menu_loop, layout, turns};

/// Platforms without native menus: nothing opens, so every request answers `None` at once.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod host {
    #[cfg(not(target_arch = "wasm32"))]
    use super::{Arc, Rc, Session, Show, Waker, Window};
    pub(super) const SUPPORTED: bool = false;
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) type Tracking = ();
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn show(_: &Arc<Window>, _: Show, _: bool, _: Rc<Session>, _: Option<Waker>) -> bool { false }
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn stop(_: Tracking) {}
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn start(_: Waker) {}
}

/// Whether this platform shows native pop-up menus (macOS and Windows). Where it doesn't,
/// [`Tx::popup_menu`] calls back with `None` straight away, so an app can draw its own menu
/// instead.
pub fn popup_menu_supported() -> bool { host::SUPPORTED }

/// The event loop starts. `turn` runs its idle turn (due timers, overlays), for a platform whose
/// menus hold the event loop in a modal loop of their own while they track.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn start(turn: Waker) { host::start(turn); }

/// One choice in a [`PopupMenu`]: enabled and unchecked unless set.
#[derive(Clone, Debug, PartialEq)]
pub struct PopupItem {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) enabled: bool,
    pub(crate) checked: bool,
    pub(crate) key_equivalent: Option<Shortcut>,
    pub(crate) symbol: Option<String>,
    pub(crate) access_key: Option<char>,
}

impl PopupItem {
    pub fn new(id: impl Into<String>, title: impl Into<String>) -> Self {
        Self { id: id.into(), title: title.into(), enabled: true, checked: false, key_equivalent: None, symbol: None, access_key: None }
    }
    pub fn enabled(mut self, enabled: bool) -> Self { self.enabled = enabled; self }
    /// A checkmark beside the title, as a picker shows its current value.
    pub fn checked(mut self, checked: bool) -> Self { self.checked = checked; self }
    /// The shortcut shown beside the title. It is a hint: the menu doesn't register it.
    pub fn key_equivalent(mut self, shortcut: Shortcut) -> Self { self.key_equivalent = Some(shortcut); self }
    /// An SF Symbol shown before the title on macOS 11 and later, e.g. `"moon"`. Windows shows
    /// no symbol.
    pub fn symbol(mut self, name: impl Into<String>) -> Self { self.symbol = Some(name.into()); self }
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

    /// The macOS SF Symbol name set with [`PopupItem::symbol`], if any.
    ///
    /// ```
    /// # use rune::PopupItem;
    /// let item = PopupItem::new("copy", "Copy").symbol("doc.on.doc");
    /// assert_eq!(item.symbol_name(), Some("doc.on.doc"));
    /// assert_eq!(PopupItem::new("plain", "Plain").symbol_name(), None);
    /// ```
    pub fn symbol_name(&self) -> Option<&str> { self.symbol.as_deref() }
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
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PopupMenu {
    pub(crate) entries: Vec<PopupEntry>,
    pub(crate) selected: Option<String>,
    pub(crate) style: Option<PopupMenuStyle>,
    pub(crate) access_key: Option<char>,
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
    pub(crate) fn positioned(&self) -> Option<&str> {
        let selected = self.selected.as_deref()?;
        self.entries.iter().any(|e| matches!(e, PopupEntry::Item(item) if item.id == selected)).then_some(selected)
    }

    fn validate(&self, ids: &mut std::collections::HashSet<String>) -> Result<(), String> {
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
    pub(crate) fn to_json(&self) -> Value {
        let mut v = self.entries_json();
        if let Some(style) = &self.style { v["style"] = style.to_json(); }
        v
    }

    fn entries_json(&self) -> Value {
        let entries: Vec<Value> = self.entries.iter().map(|entry| match entry {
            PopupEntry::Item(item) => {
                let mut v = json!({ "id": item.id, "title": item.title, "enabled": item.enabled, "checked": item.checked });
                if let Some(shortcut) = &item.key_equivalent { v["keyEquivalent"] = shortcut.to_string().into(); }
                if let Some(symbol) = &item.symbol { v["symbol"] = symbol.clone().into(); }
                if let Some(key) = item.access_key { v["accessKey"] = key.to_string().into(); }
                v
            }
            PopupEntry::Separator => json!({ "separator": true }),
            PopupEntry::Submenu { title, menu, enabled } => {
                let mut v = json!({ "submenu": title, "menu": menu.entries_json() });
                if !enabled { v["enabled"] = false.into(); }
                if let Some(key) = menu.access_key { v["accessKey"] = key.to_string().into(); }
                v
            }
        }).collect();
        let mut v = json!({ "items": entries });
        if let Some(selected) = &self.selected { v["selected"] = selected.clone().into(); }
        v
    }
}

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

/// Context handed to [`El::field_menu`](crate::El::field_menu) when Rune builds or resolves a
/// text field's built-in context menu.
#[derive(Clone, Debug, PartialEq)]
pub struct FieldMenuContext {
    point: PointerPress,
    hit_offset: Option<usize>,
    caret: usize,
    selection: (usize, usize),
    misspelled_word: Option<(usize, usize)>,
}

impl FieldMenuContext {
    pub(crate) fn new(
        point: PointerPress,
        hit_offset: Option<usize>,
        caret: usize,
        selection: (usize, usize),
        misspelled_word: Option<(usize, usize)>,
    ) -> Self {
        Self { point, hit_offset, caret, selection, misspelled_word }
    }

    /// Where the menu was opened, in window points (the secondary-press point, or the focused
    /// field's bottom-left for keyboard Menu / Shift+F10).
    pub fn point(&self) -> PointerPress { self.point }

    /// UTF-8 byte offset in [`TextEdit::text`](crate::TextEdit::text) under the secondary press,
    /// or `None` when opened from the keyboard or touch selection toolbar.
    pub fn hit_offset(&self) -> Option<usize> { self.hit_offset }

    /// Current caret byte offset (`edit.focus`) after Rune's right-click caret/word placement.
    pub fn caret(&self) -> usize { self.caret }

    /// Current ordered selection byte range (`edit.range()`) when the menu opens.
    pub fn selection(&self) -> (usize, usize) { self.selection }

    /// Byte range of the misspelled word at the click/selection, when Rune's spell checker
    /// detected one.
    pub fn misspelled_word(&self) -> Option<(usize, usize)> { self.misspelled_word }
}

/// A text field's context-menu request handed to [`App::on_field_menu`](crate::App::on_field_menu)
/// on platforms where [`popup_menu_supported`] is false (such as Linux), or on macOS and Windows
/// when [`App::in_window_popup_menus`](crate::App::in_window_popup_menus) is enabled.
///
/// Inspect [`Self::menu`] with [`PopupMenu::entries`] to build an in-window menu at
/// [`Self::point`], then answer with [`Tx::resolve_field_menu`](crate::Tx::resolve_field_menu).
///
/// ```
/// use rune::{App, AppSpec, FieldMenuRequest, PopupEntry, Tx, el};
///
/// struct S { open_menu: Option<FieldMenuRequest> }
/// let _app = App::new(AppSpec::new("demo", (480.0, 320.0), || S { open_menu: None }, |_, _| el()))
///     .on_field_menu(|s: &mut S, req: FieldMenuRequest, _tx: &mut Tx| {
///         let _entries: &[PopupEntry] = req.menu().entries();
///         s.open_menu = Some(req);
///     });
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct FieldMenuRequest {
    field_key: Option<String>,
    field_path: String,
    point: PointerPress,
    menu: PopupMenu,
}

impl FieldMenuRequest {
    pub(crate) fn new(field_key: Option<String>, field_path: String, point: PointerPress, menu: PopupMenu) -> Self {
        Self { field_key, field_path, point, menu }
    }

    /// The text field's element key (`El::key`), if one was set.
    pub fn field_key(&self) -> Option<&str> { self.field_key.as_deref() }

    /// The text field's full tree path.
    pub fn field_path(&self) -> &str { &self.field_path }

    /// Where the menu was requested, in view points (the secondary-press point, or the focused
    /// field's bottom-left for keyboard Menu / Shift+F10).
    pub fn point(&self) -> PointerPress { self.point }

    /// The ready-built field menu (spelling suggestions, Cut, Copy, Paste, Select All,
    /// Spellcheck, Spellcheck Languages). Read its items with [`PopupMenu::entries`].
    pub fn menu(&self) -> &PopupMenu { &self.menu }

    /// Consumes the request and returns its [`PopupMenu`].
    pub fn into_menu(self) -> PopupMenu { self.menu }
}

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

pub(crate) type PickFn = Box<dyn FnOnce(crate::states::States<'_>, Option<&str>, &mut Tx)>;

pub(crate) struct Request {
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
    pub(crate) fn validate(&self) -> Result<(), String> { self.menu.validate(&mut Default::default()) }
}

/// A `Tx`'s menu request. `Tx` is `Clone`; clones share the request and the runtime takes it once.
#[derive(Clone)]
pub(crate) struct Call(Rc<RefCell<Option<Request>>>);

impl Call {
    pub(crate) fn take(&self) -> Option<Request> { self.0.borrow_mut().take() }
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
        self.cold_mut().field_menu_resolution = Some(id.map(str::to_owned));
    }
}

/// What a host opens: the menu, where its positioned item (or its top-left corner) goes, in
/// window points, and the narrowest it may be. `element` is the anchor element's rect, for a
/// host that places menus its platform's way.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Show {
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
    pub(crate) fn new(menu: PopupMenu, anchor: &PopupAnchor, rect: [f32; 4]) -> Self {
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

/// Where one native menu is. The presenter holds no session while it's closed; a handed-over
/// menu is `Opening` until the platform puts it up, `Open` while it tracks, and ends
/// `Resolved` with its answer, or `Cancelled` when its window goes away first. A cancelled
/// menu never opens (or stops tracking), and its answer is dropped.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
#[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
pub(crate) enum Phase {
    #[default]
    Opening,
    /// Up. `tracking` is the platform's hold on the menu while its loop runs, to stop it.
    Open { tracking: Option<host::Tracking> },
    /// Closed with `picked`. `pointer`: where the pointer was over the window as it closed, in
    /// window points, for a platform that sends no pointer move until the pointer moves again.
    Resolved { picked: Option<String>, pointer: Option<(f32, f32)> },
    Cancelled,
}

/// One native menu, from the host handing it over until its answer is read.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub(crate) struct Session {
    phase: RefCell<Phase>,
}

// Only macOS and Windows open menus; elsewhere every request answers `None` before a session.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
impl Session {
    /// `Opening` → `Open`, as the menu comes up. False when it was cancelled first.
    pub(crate) fn begin(&self) -> bool {
        let mut phase = self.phase.borrow_mut();
        if !matches!(*phase, Phase::Opening) { return false; }
        *phase = Phase::Open { tracking: None };
        true
    }

    /// The menu's tracking loop starts (`Some`) or returns (`None`).
    pub(crate) fn tracking(&self, menu: Option<host::Tracking>) {
        if let Phase::Open { tracking } = &mut *self.phase.borrow_mut() { *tracking = menu; }
    }

    /// `Opening` or `Open` → `Resolved`: the menu closed with `picked`, the pointer at
    /// `pointer`. False, and the answer dropped, when it was cancelled first.
    pub(crate) fn resolve(&self, picked: Option<String>, pointer: Option<(f32, f32)>) -> bool {
        let mut phase = self.phase.borrow_mut();
        if !matches!(*phase, Phase::Opening | Phase::Open { .. }) { return false; }
        *phase = Phase::Resolved { picked, pointer };
        true
    }

    /// Any phase → `Cancelled`. The menu to stop, when its loop was tracking.
    pub(crate) fn cancel(&self) -> Option<host::Tracking> {
        match self.phase.replace(Phase::Cancelled) {
            Phase::Open { tracking } => tracking,
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn is_cancelled(&self) -> bool { matches!(*self.phase.borrow(), Phase::Cancelled) }

    /// The answer of a `Resolved` menu, and where the pointer was, once: the session is
    /// `Cancelled` after.
    #[allow(clippy::type_complexity)]
    fn take_answer(&self) -> Option<(Option<String>, Option<(f32, f32)>)> {
        let mut phase = self.phase.borrow_mut();
        match std::mem::replace(&mut *phase, Phase::Cancelled) {
            Phase::Resolved { picked, pointer } => Some((picked, pointer)),
            other => {
                *phase = other;
                None
            }
        }
    }
}

/// One window's native menu: opens what its runtime asks for, and hands the answer back after
/// `wake` brings the host to its inbox.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub(crate) struct Presenter {
    session: Option<Rc<Session>>,
    wake: Option<Waker>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Presenter {
    pub(crate) fn new(wake: Waker) -> Self { Self { session: None, wake: Some(wake) } }

    pub(crate) fn connect(&mut self, wake: Waker) { self.wake = Some(wake); }

    /// Runs the callback of a menu that closed since the last event. True when one ran. The
    /// pointer the menu released is back where the menu left it, so a click that doesn't move
    /// it first still lands.
    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn answer<S: 'static>(&mut self, rt: &mut Runtime<S>) -> bool {
        let (core, mut app) = rt.split_mut();
        self.answer_core(core, &mut app)
    }

    pub(crate) fn answer_core(&mut self, rt: &mut crate::runtime::RuntimeCore, app: &mut dyn crate::runtime::AppDriver) -> bool {
        let Some((picked, pointer)) = self.session.as_ref().and_then(|s| s.take_answer()) else { return false };
        self.session = None;
        if let Err(error) = rt.resolve_popup(app, picked.as_deref()) {
            eprintln!("rune: {error}");
            rt.resolve_popup(app, None).ok();
        }
        // In window points; mapped through the optional pointer transform or zoom.
        if let Some((x, y)) = pointer
            && rt.pointer().is_none()
            && let Some((vx, vy)) = rt.map_window_point(app, x, y)
        {
            rt.pointer_move(app, vx, vy);
        }
        true
    }

    /// Opens the runtime's next menu over `window`. Without a shown window or native menus the
    /// callback gets `None` at once. With `paints`, a menu anchored to an element waits while
    /// the runtime has changes to commit, so the next frame places it from the new layout.
    /// True when the window should draw: a callback ran, the pointer was released, or a menu
    /// waits for that frame.
    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn open<S: 'static>(&mut self, rt: &mut Runtime<S>, window: Option<&Arc<Window>>, paints: bool) -> bool {
        let (core, mut app) = rt.split_mut();
        self.open_core(core, &mut app, window, paints)
    }

    pub(crate) fn open_core(&mut self, rt: &mut crate::runtime::RuntimeCore, app: &mut dyn crate::runtime::AppDriver, window: Option<&Arc<Window>>, paints: bool) -> bool {
        if rt.popup_menu_fallback_active(app) {
            if window.is_none() {
                if rt.popup_menu().is_some() {
                    rt.cancel_popups(app);
                    return true;
                }
                return false;
            }
            if paints && rt.popup_waits_for_layout() { return true; }
            return rt.deliver_popup_menu_fallback_from_host(app);
        }
        let mut redraw = false;
        loop {
            if window.is_some() && paints && rt.popup_waits_for_layout() { return true; }
            let Some(show) = rt.take_popup() else { return redraw };
            redraw = true;
            if let (Some(show), Some(window)) = (show, window) {
                // Match an opaque root fill when present; otherwise honor the window's effective ColorScheme.
                let dark = rt.surface_dark();
                let session = Rc::new(Session::default());
                if host::show(window, show, dark, session.clone(), self.wake.clone()) {
                    self.session = Some(session);
                    return true;
                }
            }
            rt.resolve_popup(app, None).ok();
        }
    }

    /// The window is going away (hidden, closed or quitting): the open menu stops tracking and
    /// every request still waiting is answered `None`, while its state is alive. An answer the
    /// cancelled menu gives later is dropped.
    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn cancel<S: 'static>(&mut self, rt: &mut Runtime<S>) {
        let (core, mut app) = rt.split_mut();
        self.cancel_core(core, &mut app);
    }

    pub(crate) fn cancel_core(&mut self, rt: &mut crate::runtime::RuntimeCore, app: &mut dyn crate::runtime::AppDriver) {
        self.stop();
        rt.cancel_popups(app);
    }

    /// Stops any active native menu tracking session after the runtime's pending pop-up has
    /// already been resolved synthetically (for example via `--inspect-socket`).
    #[cfg_attr(not(any(feature = "tooling", feature = "hot", debug_assertions, test)), allow(dead_code))]
    pub(crate) fn dismiss(&mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        let Some(session) = self.session.take() else { return };
        if let Some(menu) = session.cancel() { host::stop(menu); }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for Presenter {
    fn drop(&mut self) { self.stop(); }
}

#[cfg(test)]
mod tests;
