//! Composable headless [`Listbox`] and [`Menu`] primitives with full ARIA roles, disabled-aware
//! roving keyboard navigation, type-ahead, and render-prop / slot-based custom visuals.

use std::any::Any;
use std::rc::Rc;

use rune::{El, HasPopup, KeyEvent, Orientation, Tx, col, el, row};

use super::floating::FloatingPlacement;
use super::popover::Popover;
use super::roving::{RovingAxis, RovingFocus, RovingOutcome};
use crate::{Placement, nonblank};

type AnyState = dyn Any + 'static;
type ActiveCb = Rc<dyn Fn(&mut AnyState, usize, &mut Tx)>;
type ActiveIdCb = Rc<dyn Fn(&mut AnyState, &str, &mut Tx)>;
type ChooseCb = Rc<dyn Fn(&mut AnyState, usize, &str, &mut Tx)>;
type EscapeCb = Rc<dyn Fn(&mut AnyState, &mut Tx)>;
type BindKey = Box<dyn FnOnce(El, Rc<dyn Fn(&mut AnyState, &KeyEvent, &mut Tx) -> bool>) -> El>;
type BindPress = Rc<dyn Fn(El, Rc<dyn Fn(&mut AnyState, &mut Tx)>) -> El>;
type RenderItem = Box<dyn Fn(ListboxItemState<'_>) -> El>;

enum ActiveTarget {
    Index(usize),
    Id(String),
}

struct NavItem {
    id: String,
    key: String,
    label: String,
    disabled: bool,
}

fn item_key(list_key: &str, item_id: &str) -> String {
    format!("{list_key}-item-{item_id}")
}

/// State passed to a [`Listbox::render_item`] or [`Menu::render_item`] render callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListboxItemState<'a> {
    /// Zero-based position of the item.
    pub index: usize,
    /// Stable identifier of the item.
    pub id: &'a str,
    /// Accessible label of the item.
    pub label: &'a str,
    /// Whether this item is the currently active / focused roving stop.
    pub active: bool,
    /// Whether this item is selected.
    pub selected: bool,
    /// Whether this item is disabled.
    pub disabled: bool,
}

/// One option or menu item inside a headless [`Listbox`] or [`Menu`].
pub struct ListboxItem {
    id: String,
    label: String,
    description: Option<String>,
    selected: bool,
    disabled: bool,
    visual: Option<El>,
}

/// Alias for [`ListboxItem`] when authoring a headless [`Menu`].
pub type MenuItem = ListboxItem;

impl ListboxItem {
    /// Creates an item with a stable `id` and accessible `label`.
    ///
    /// `id` must be unique among items in the same [`Listbox`] or [`Menu`]: each option element is
    /// keyed `{key}-item-{id}` (duplicate ids are renamed by Rune's duplicate-key diagnostics).
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            description: None,
            selected: false,
            disabled: false,
            visual: None,
        }
    }

    /// Optional accessible description (`aria-description`).
    pub fn description(mut self, desc: impl Into<String>) -> Self {
        self.description = nonblank(desc);
        self
    }

    /// Marks the item selected (`aria-selected` on `option`, `aria-checked` on checkable menus).
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Disables the item: skips it during keyboard navigation and suppresses activation.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Supplies a custom visual [`El`] for this individual item (used when [`Listbox::render_item`]
    /// is not set).
    pub fn visual(mut self, visual: El) -> Self {
        self.visual = Some(visual);
        self
    }

    /// Returns this item's stable identifier.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Returns this item's accessible label.
    pub fn label(&self) -> &str {
        &self.label
    }
}

/// Composable headless listbox (`role="listbox"` / `role="option"`) or menu (`role="menu"` /
/// `role="menuitem"`) builder with zero prescribed visual chrome.
pub struct Listbox {
    key: String,
    container_role: &'static str,
    item_role: &'static str,
    label: Option<String>,
    orientation: Orientation,
    multiselectable: bool,
    wrap: bool,
    space_activates: bool,
    active: Option<ActiveTarget>,
    items: Vec<ListboxItem>,
    container: Option<El>,
    render_item: Option<RenderItem>,
    on_active: Option<ActiveCb>,
    on_active_id: Option<ActiveIdCb>,
    on_choose: Option<ChooseCb>,
    on_escape: Option<EscapeCb>,
    bind_key: Option<BindKey>,
    bind_press: Option<BindPress>,
}

impl Listbox {
    /// Creates a vertical headless listbox keyed `key`.
    ///
    /// Each option element is keyed `{key}-item-{id}` using its [`ListboxItem`] `id`, which must
    /// be unique within the listbox.
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            container_role: "listbox",
            item_role: "option",
            label: None,
            orientation: Orientation::Vertical,
            multiselectable: false,
            wrap: true,
            space_activates: true,
            active: None,
            items: Vec::new(),
            container: None,
            render_item: None,
            on_active: None,
            on_active_id: None,
            on_choose: None,
            on_escape: None,
            bind_key: None,
            bind_press: None,
        }
    }

    /// Switches ARIA roles from `listbox`/`option` to `menu`/`menuitem`.
    pub fn as_menu(mut self) -> Self {
        self.container_role = "menu";
        self.item_role = "menuitem";
        self
    }

    /// Accessible name for the listbox or menu.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = nonblank(label);
        self
    }

    /// Layout and navigation orientation (default [`Orientation::Vertical`]).
    pub fn orientation(mut self, orientation: Orientation) -> Self {
        self.orientation = orientation;
        self
    }

    /// Whether multiple options may be selected (`aria-multiselectable`).
    pub fn multiselectable(mut self, multi: bool) -> Self {
        self.multiselectable = multi;
        self
    }

    /// Whether arrow navigation wraps around the ends (default `true`).
    pub fn wrap(mut self, wrap: bool) -> Self {
        self.wrap = wrap;
        self
    }

    /// Whether `Space` activates the active item in addition to `Enter` (default `true`).
    pub fn space_activates(mut self, enabled: bool) -> Self {
        self.space_activates = enabled;
        self
    }

    /// Sets the currently active (highlighted / focused) item index.
    pub fn active(mut self, index: Option<usize>) -> Self {
        self.active = index.map(ActiveTarget::Index);
        self
    }

    /// Sets the currently active (highlighted / focused) item by its [`ListboxItem`] `id`.
    pub fn active_id(mut self, id: Option<&str>) -> Self {
        self.active = id.map(|s| ActiveTarget::Id(s.to_owned()));
        self
    }

    /// Appends one [`ListboxItem`].
    pub fn item(mut self, item: ListboxItem) -> Self {
        self.items.push(item);
        self
    }

    /// Appends multiple [`ListboxItem`]s.
    pub fn items(mut self, items: impl IntoIterator<Item = ListboxItem>) -> Self {
        self.items.extend(items);
        self
    }

    /// Supplies a custom container [`El`] (defaults to an unstyled `col()` for vertical or `row()`
    /// for horizontal).
    pub fn container(mut self, container: El) -> Self {
        self.container = Some(container);
        self
    }

    /// Render-prop slot invoked for every item with its [`ListboxItemState`].
    pub fn render_item(mut self, render: impl Fn(ListboxItemState<'_>) -> El + 'static) -> Self {
        self.render_item = Some(Box::new(render));
        self
    }

    /// Called when keyboard roving navigation moves the active index.
    pub fn on_active<S: 'static>(self, f: impl Fn(&mut S, usize) + 'static) -> Self {
        self.on_active_tx(move |s: &mut S, i, _: &mut Tx| f(s, i))
    }

    /// [`Self::on_active`] with [`Tx`].
    pub fn on_active_tx<S: 'static>(mut self, f: impl Fn(&mut S, usize, &mut Tx) + 'static) -> Self {
        self.ensure_state_binders::<S>();
        self.on_active = Some(Rc::new(move |s: &mut AnyState, i: usize, tx: &mut Tx| {
            if let Some(s) = s.downcast_mut::<S>() {
                f(s, i, tx);
            }
        }));
        self
    }

    /// Called with the item's `id` when keyboard roving navigation moves the active item.
    pub fn on_active_id<S: 'static>(self, f: impl Fn(&mut S, &str) + 'static) -> Self {
        self.on_active_id_tx(move |s: &mut S, id, _: &mut Tx| f(s, id))
    }

    /// [`Self::on_active_id`] with [`Tx`].
    pub fn on_active_id_tx<S: 'static>(mut self, f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self {
        self.ensure_state_binders::<S>();
        self.on_active_id = Some(Rc::new(move |s: &mut AnyState, id: &str, tx: &mut Tx| {
            if let Some(s) = s.downcast_mut::<S>() {
                f(s, id, tx);
            }
        }));
        self
    }

    /// Called when an enabled item is chosen via click, `Enter`, or `Space`.
    pub fn on_choose<S: 'static>(self, f: impl Fn(&mut S, usize, &str) + 'static) -> Self {
        self.on_choose_tx(move |s: &mut S, i, id, _: &mut Tx| f(s, i, id))
    }

    /// [`Self::on_choose`] with [`Tx`].
    pub fn on_choose_tx<S: 'static>(mut self, f: impl Fn(&mut S, usize, &str, &mut Tx) + 'static) -> Self {
        self.ensure_state_binders::<S>();
        self.on_choose = Some(Rc::new(move |s: &mut AnyState, i: usize, id: &str, tx: &mut Tx| {
            if let Some(s) = s.downcast_mut::<S>() {
                f(s, i, id, tx);
            }
        }));
        self
    }

    /// Called when `Escape` is pressed while focus is inside the listbox.
    pub fn on_escape<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.ensure_state_binders::<S>();
        self.on_escape = Some(Rc::new(move |s: &mut AnyState, tx: &mut Tx| {
            if let Some(s) = s.downcast_mut::<S>() {
                f(s, tx);
            }
        }));
        self
    }

    fn ensure_state_binders<S: 'static>(&mut self) {
        if self.bind_key.is_none() {
            self.bind_key = Some(Box::new(|e: El, f| {
                e.on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| f(s as &mut AnyState, ev, tx))
            }));
        }
        if self.bind_press.is_none() {
            self.bind_press = Some(Rc::new(|e: El, f| {
                e.on_press_tx(move |s: &mut S, tx: &mut Tx| f(s as &mut AnyState, tx))
            }));
        }
    }

    /// Builds the headless listbox or menu element.
    pub fn build(self) -> El {
        let count = self.items.len();
        let controlled_active = match self.active {
            Some(ActiveTarget::Index(i)) => Some(i),
            Some(ActiveTarget::Id(ref id)) => self.items.iter().position(|it| it.id == *id),
            None => None,
        }
        .filter(|&i| i < count && !self.items[i].disabled);
        let active_idx = controlled_active
            .or_else(|| self.items.iter().position(|it| it.selected && !it.disabled))
            .or_else(|| self.items.iter().position(|it| !it.disabled));

        let mut root = self.container.unwrap_or_else(|| match self.orientation {
            Orientation::Horizontal => row(),
            Orientation::Vertical => col(),
        });
        root = root
            .key(self.key.clone())
            .role(self.container_role)
            .orientation(self.orientation)
            .focus_group();
        if self.multiselectable {
            root = root.multiselectable(true);
        }
        if let Some(label) = self.label {
            root = root.label(label);
        }
        if let Some(idx) = active_idx {
            root = root.active_descendant(item_key(&self.key, &self.items[idx].id));
        }

        let nav_meta: Rc<[NavItem]> = self
            .items
            .iter()
            .map(|it| NavItem {
                id: it.id.clone(),
                key: item_key(&self.key, &it.id),
                label: it.label.clone(),
                disabled: it.disabled,
            })
            .collect();

        if let Some(bind_key) = self.bind_key {
            let axis = match self.orientation {
                Orientation::Horizontal => RovingAxis::Horizontal,
                Orientation::Vertical => RovingAxis::Vertical,
            };
            let wrap = self.wrap;
            let space_activates = self.space_activates;
            let on_active = self.on_active.clone();
            let on_active_id = self.on_active_id.clone();
            let on_choose = self.on_choose.clone();
            let on_escape = self.on_escape.clone();

            let handler = Rc::new(move |s: &mut AnyState, ev: &KeyEvent, tx: &mut Tx| -> bool {
                let current = controlled_active.or_else(|| {
                    tx.focused()
                        .and_then(|focused| nav_meta.iter().position(|it| it.key == focused))
                });
                let mut roving = RovingFocus::new()
                    .axis(axis)
                    .wrap(wrap)
                    .space_activates(space_activates)
                    .active(current);
                match roving.handle_key(
                    ev,
                    tx.key_direction(),
                    tx.clock(),
                    nav_meta.len(),
                    |i| nav_meta[i].label.as_str(),
                    |i| nav_meta[i].disabled,
                ) {
                    RovingOutcome::Moved(idx) => {
                        let key = nav_meta[idx].key.clone();
                        tx.focus(key.clone(), true);
                        tx.scroll_into_view(key);
                        if let Some(cb) = &on_active {
                            cb(s, idx, tx);
                        }
                        if let Some(cb) = &on_active_id {
                            cb(s, &nav_meta[idx].id, tx);
                        }
                        true
                    }
                    RovingOutcome::Activate(idx) => {
                        if let Some(cb) = &on_choose {
                            cb(s, idx, &nav_meta[idx].id, tx);
                            true
                        } else {
                            false
                        }
                    }
                    RovingOutcome::Escape => {
                        if let Some(cb) = &on_escape {
                            cb(s, tx);
                            true
                        } else {
                            false
                        }
                    }
                    RovingOutcome::Ignored => false,
                }
            });
            root = bind_key(root, handler);
        }

        let is_option = self.item_role == "option";
        for (i, item) in self.items.into_iter().enumerate() {
            let is_active = active_idx == Some(i);
            let visual = if let Some(render) = &self.render_item {
                render(ListboxItemState {
                    index: i,
                    id: &item.id,
                    label: &item.label,
                    active: is_active,
                    selected: item.selected,
                    disabled: item.disabled,
                })
            } else {
                item.visual.unwrap_or_else(el)
            };

            let mut row_el = visual
                .key(item_key(&self.key, &item.id))
                .role(self.item_role)
                .label(item.label)
                .position_in_set(i + 1, count)
                .focusable(!item.disabled)
                .disabled(item.disabled)
                .focus_selected(is_active);

            if is_option || item.selected {
                row_el = row_el.checked(item.selected);
            }
            if let Some(desc) = item.description {
                row_el = row_el.description(desc);
            }
            if !item.disabled
                && let (Some(bind_press), Some(on_choose)) = (&self.bind_press, &self.on_choose)
            {
                let cb = on_choose.clone();
                let id = item.id;
                row_el = bind_press(
                    row_el,
                    Rc::new(move |s: &mut AnyState, tx: &mut Tx| cb(s, i, &id, tx)),
                );
            }
            root = root.child(row_el);
        }

        root
    }
}

/// Composable headless menu (`role="menu"` / `role="menuitem"`) that can be rendered inline via
/// [`Menu::build`] or mounted as an anchored dropdown overlay via [`Menu::build_anchored`].
pub struct Menu {
    key: String,
    listbox: Listbox,
    trigger: Option<El>,
    open: bool,
    floating: FloatingPlacement,
    close: Option<Box<dyn FnOnce(Popover) -> Popover>>,
}

impl Menu {
    /// Creates a headless menu keyed `key`.
    ///
    /// Inline menus key options as `{key}-menu-item-{id}` and anchored menus as
    /// `{key}-content-item-{id}`; item ids must be unique within the menu.
    pub fn new(key: impl Into<String>) -> Self {
        let key = key.into();
        Self {
            listbox: Listbox::new(format!("{key}-menu")).as_menu(),
            key,
            trigger: None,
            open: false,
            floating: FloatingPlacement::new(Placement::BottomStart),
            close: None,
        }
    }

    /// Accessible name for the menu.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.listbox = self.listbox.label(label);
        self
    }

    /// Whether arrow navigation wraps around the ends (default `true`).
    pub fn wrap(mut self, wrap: bool) -> Self {
        self.listbox = self.listbox.wrap(wrap);
        self
    }

    /// Sets the active menu item index.
    pub fn active(mut self, index: Option<usize>) -> Self {
        self.listbox = self.listbox.active(index);
        self
    }

    /// Sets the active menu item by its [`MenuItem`] `id`.
    pub fn active_id(mut self, id: Option<&str>) -> Self {
        self.listbox = self.listbox.active_id(id);
        self
    }

    /// Appends one [`MenuItem`].
    pub fn item(mut self, item: MenuItem) -> Self {
        self.listbox = self.listbox.item(item);
        self
    }

    /// Appends multiple [`MenuItem`]s.
    pub fn items(mut self, items: impl IntoIterator<Item = MenuItem>) -> Self {
        self.listbox = self.listbox.items(items);
        self
    }

    /// Custom visual container [`El`] for the menu list.
    pub fn container(mut self, container: El) -> Self {
        self.listbox = self.listbox.container(container);
        self
    }

    /// Render-prop slot invoked for every menu item.
    pub fn render_item(mut self, render: impl Fn(ListboxItemState<'_>) -> El + 'static) -> Self {
        self.listbox = self.listbox.render_item(render);
        self
    }

    /// Custom trigger [`El`] for [`Self::build_anchored`].
    pub fn trigger(mut self, trigger: El) -> Self {
        self.trigger = Some(trigger);
        self
    }

    /// Controls open state for [`Self::build_anchored`].
    pub fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    /// Placement for [`Self::build_anchored`].
    pub fn placement(mut self, placement: Placement) -> Self {
        self.floating = FloatingPlacement::new(placement).gap(self.floating.gap_points());
        self
    }

    /// Full [`FloatingPlacement`] configuration for [`Self::build_anchored`].
    pub fn floating(mut self, floating: FloatingPlacement) -> Self {
        self.floating = floating;
        self
    }

    /// Called when keyboard roving moves the active menu item.
    pub fn on_active<S: 'static>(mut self, f: impl Fn(&mut S, usize) + 'static) -> Self {
        self.listbox = self.listbox.on_active(f);
        self
    }

    /// [`Self::on_active`] with [`Tx`].
    pub fn on_active_tx<S: 'static>(mut self, f: impl Fn(&mut S, usize, &mut Tx) + 'static) -> Self {
        self.listbox = self.listbox.on_active_tx(f);
        self
    }

    /// Called with the item's `id` when keyboard roving moves the active menu item.
    pub fn on_active_id<S: 'static>(mut self, f: impl Fn(&mut S, &str) + 'static) -> Self {
        self.listbox = self.listbox.on_active_id(f);
        self
    }

    /// [`Self::on_active_id`] with [`Tx`].
    pub fn on_active_id_tx<S: 'static>(mut self, f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self {
        self.listbox = self.listbox.on_active_id_tx(f);
        self
    }

    /// Called when an enabled menu item is chosen.
    pub fn on_choose<S: 'static>(mut self, f: impl Fn(&mut S, usize, &str) + 'static) -> Self {
        self.listbox = self.listbox.on_choose(f);
        self
    }

    /// [`Self::on_choose`] with [`Tx`].
    pub fn on_choose_tx<S: 'static>(mut self, f: impl Fn(&mut S, usize, &str, &mut Tx) + 'static) -> Self {
        self.listbox = self.listbox.on_choose_tx(f);
        self
    }

    /// Called when the anchored menu is dismissed via Escape or outside press.
    pub fn on_close<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        self.close = Some(Box::new(move |p: Popover| p.on_close(f)));
        self
    }

    /// [`Self::on_close`] with [`Tx`].
    pub fn on_close_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.close = Some(Box::new(move |p: Popover| p.on_close_tx(f)));
        self
    }

    /// Builds a standalone inline headless menu without a popover wrapper.
    pub fn build(self) -> El {
        self.listbox.build()
    }

    /// Builds the trigger in place and mounts the menu as an anchored modal overlay in `layer`
    /// while `open` is true.
    pub fn build_anchored(mut self, layer: &mut Vec<El>) -> El {
        self.listbox.key = crate::overlays::overlay::content_key(&self.key);
        let mut pop = Popover::new(self.key)
            .open(self.open)
            .floating(self.floating)
            .role("menu")
            .has_popup(Some(HasPopup::Menu))
            .modal(true);
        if let Some(t) = self.trigger {
            pop = pop.trigger(t);
        }
        if let Some(close) = self.close {
            pop = close(pop);
        }
        if self.open {
            pop = pop.content(self.listbox.build());
        }
        pop.build(layer)
    }
}
