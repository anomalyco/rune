//! Composable headless [`Listbox`] and [`Menu`] primitives with full ARIA roles, disabled-aware
//! roving keyboard navigation, type-ahead, and render-prop / slot-based custom visuals.

use std::rc::Rc;

use rune::{El, HasPopup, KeyHandler, Orientation, Tx, TxHandler, col, el, row};

use super::floating::FloatingPlacement;
use super::popover::Popover;
use super::roving::{RovingAxis, RovingFocus, RovingOutcome};
use crate::{ItemHandler, Notify, Placement, StrHandler, nonblank};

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

struct ItemWire {
    default_role: &'static str,
    key: Option<String>,
    position: Option<(usize, usize)>,
    focusable: bool,
    active: bool,
    emit_aria_selected: bool,
    preserve_blank_label: bool,
}

/// One option or menu item inside a headless [`Listbox`] or [`Menu`].
pub struct ListboxItem {
    id: String,
    label: String,
    description: Option<String>,
    role: Option<&'static str>,
    checked: Option<bool>,
    expanded: Option<bool>,
    shortcut: Option<String>,
    help: Option<String>,
    has_popup: Option<HasPopup>,
    controls: Option<String>,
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
            role: None,
            checked: None,
            expanded: None,
            shortcut: None,
            help: None,
            has_popup: None,
            controls: None,
            selected: false,
            disabled: false,
            visual: None,
        }
    }

    /// Optional accessible description (`aria-description`).
    pub fn description(mut self, desc: impl Into<String>) -> Self { self.description = nonblank(desc); self }
    /// Marks the item selected (`aria-selected` on `option`, `aria-checked` on checkable menus).
    pub fn selected(mut self, selected: bool) -> Self { self.selected = selected; self }
    /// Marks the item as a checkable menu item (`role="menuitemcheckbox"`, `aria-checked`).
    pub fn checked(mut self, checked: bool) -> Self { self.role = Some("menuitemcheckbox"); self.checked = Some(checked); self }
    /// Marks the item as a radio menu item (`role="menuitemradio"`, `aria-checked`).
    pub fn radio(mut self, checked: bool) -> Self { self.role = Some("menuitemradio"); self.checked = Some(checked); self }
    /// Marks the item as a submenu or popup trigger (`aria-expanded`).
    pub fn expanded(mut self, expanded: bool) -> Self { self.expanded = Some(expanded); self }
    /// Accessible keyboard shortcut hint (`aria-keyshortcuts`). Blank values are ignored.
    pub fn shortcut(mut self, shortcut: impl Into<String>) -> Self { self.shortcut = nonblank(shortcut); self }
    /// Hover tooltip text ([`El::help`]); supplies fallback description when [`Self::description`] is unset.
    pub fn help(mut self, help: impl Into<String>) -> Self { self.help = nonblank(help); self }
    /// Sets `aria-haspopup` for items that open a submenu or dropdown popup.
    pub fn has_popup(mut self, popup: HasPopup) -> Self { self.has_popup = Some(popup); self }
    /// Sets `aria-controls` to the key of the menu or popup controlled by this item.
    pub fn controls(mut self, target: impl Into<String>) -> Self { self.controls = nonblank(target); self }
    /// Disables the item: skips it during keyboard navigation and suppresses activation.
    pub fn disabled(mut self, disabled: bool) -> Self { self.disabled = disabled; self }
    /// Supplies a custom visual [`El`] for this item (used when [`Listbox::render_item`] is unset).
    pub fn visual(mut self, visual: El) -> Self { self.visual = Some(visual); self }
    /// Returns this item's stable identifier.
    pub fn id(&self) -> &str { &self.id }
    /// Returns this item's accessible label.
    pub fn label(&self) -> &str { &self.label }

    fn apply_to(self, visual: El, wire: ItemWire) -> El {
        let role = self.role.unwrap_or(wire.default_role);
        let mut row_el = visual.role(role);
        if let Some(key) = wire.key { row_el = row_el.key(key); }
        if wire.preserve_blank_label {
            if let Some(name) = nonblank(self.label) { row_el = row_el.label(name); }
        } else {
            row_el = row_el.label(self.label);
        }
        if let Some((index, count)) = wire.position { row_el = row_el.position_in_set(index + 1, count); }
        if wire.focusable { row_el = row_el.focusable(!self.disabled); }
        row_el = row_el.disabled(self.disabled).focus_selected(wire.active);
        if let Some(checked) = self.checked {
            row_el = row_el.checked(checked);
        } else if wire.emit_aria_selected && (role == "option" || self.selected) {
            row_el = row_el.checked(self.selected);
        }
        if let Some(shortcut) = self.shortcut { row_el = row_el.shortcut_hint(shortcut); }
        if let Some(help) = self.help { row_el = row_el.help(help); }
        if let Some(desc) = self.description { row_el = row_el.description(desc); }
        if let Some(expanded) = self.expanded { row_el = row_el.expanded(expanded); }
        if let Some(popup) = self.has_popup { row_el = row_el.has_popup(popup); }
        if let Some(controls) = self.controls { row_el = row_el.controls(controls); }
        row_el
    }

    /// Wires a single non-focusable `option` row for virtualized listboxes whose keys are stamped
    /// by `El::virtual_rows` and whose focus remains in an external field.
    pub fn build_virtual_option(mut self, index: usize, count: usize, active: bool) -> El {
        let v = self.visual.take().unwrap_or_else(el);
        self.apply_to(v, ItemWire { default_role: "option", key: None, position: Some((index, count)), focusable: false, active, emit_aria_selected: false, preserve_blank_label: false })
    }

    /// Wires a single focusable `menuitem` (or checkable/radio override) keyed `key`.
    pub fn build_menu_item(mut self, key: String, active: bool) -> El {
        let v = self.visual.take().unwrap_or_else(el);
        self.apply_to(v, ItemWire { default_role: "menuitem", key: Some(key), position: None, focusable: true, active, emit_aria_selected: false, preserve_blank_label: false })
    }

    /// Wires a single focusable `menuitem` preserving its existing key and non-empty label when
    /// this item's label is blank (for menubar triggers).
    pub fn build_menu_item_unkeyed(mut self, active: bool) -> El {
        let v = self.visual.take().unwrap_or_else(el);
        self.apply_to(v, ItemWire { default_role: "menuitem", key: None, position: None, focusable: true, active, emit_aria_selected: false, preserve_blank_label: true })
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
    focus_group: bool,
    emit_orientation: bool,
    active: Option<ActiveTarget>,
    items: Vec<ListboxItem>,
    container: Option<El>,
    render_item: Option<RenderItem>,
    on_active: Option<Notify<usize>>,
    on_active_id: Option<StrHandler>,
    on_choose: Option<ItemHandler>,
    on_escape: Option<TxHandler>,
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
            focus_group: true,
            emit_orientation: true,
            active: None,
            items: Vec::new(),
            container: None,
            render_item: None,
            on_active: None,
            on_active_id: None,
            on_choose: None,
            on_escape: None,
        }
    }

    /// Switches ARIA roles from `listbox`/`option` to `menu`/`menuitem`.
    pub fn as_menu(mut self) -> Self {
        self.container_role = "menu";
        self.item_role = "menuitem";
        self
    }

    /// Switches the container role to `menubar` with horizontal `menuitem` rows.
    pub fn as_menubar(mut self) -> Self {
        self.container_role = "menubar";
        self.item_role = "menuitem";
        self.orientation = Orientation::Horizontal;
        self
    }

    /// Whether the container calls `El::focus_group()` (default `true`).
    pub fn focus_group(mut self, enabled: bool) -> Self { self.focus_group = enabled; self }
    /// Whether the container emits an accessibility orientation attribute (default `true`).
    pub fn emit_orientation(mut self, emit: bool) -> Self { self.emit_orientation = emit; self }
    /// Returns `active` only when it is in bounds and refers to an enabled item.
    pub fn clamp_active(active: Option<usize>, count: usize, is_disabled: impl Fn(usize) -> bool) -> Option<usize> {
        active.filter(|&i| i < count && !is_disabled(i))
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
    pub fn on_active_tx<S: 'static>(self, f: impl Fn(&mut S, usize, &mut Tx) + 'static) -> Self {
        self.on_active_handler(Rc::new(move |s, i, tx| { if let Some(s) = s.cast::<S>() { f(s, i, tx); } }))
    }
    /// Installs a pre-erased [`Notify<usize>`] invoked when keyboard roving changes active index.
    pub fn on_active_handler(mut self, handler: Notify<usize>) -> Self { self.on_active = Some(handler); self }
    /// Called with the item's `id` when keyboard roving navigation moves the active item.
    pub fn on_active_id<S: 'static>(self, f: impl Fn(&mut S, &str) + 'static) -> Self {
        self.on_active_id_tx(move |s: &mut S, id, _: &mut Tx| f(s, id))
    }
    /// [`Self::on_active_id`] with [`Tx`].
    pub fn on_active_id_tx<S: 'static>(self, f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self {
        self.on_active_id_handler(Rc::new(move |s, id, tx| { if let Some(s) = s.cast::<S>() { f(s, id, tx); } }))
    }
    /// Installs a pre-erased [`StrHandler`] invoked when keyboard roving changes active item id.
    pub fn on_active_id_handler(mut self, handler: StrHandler) -> Self { self.on_active_id = Some(handler); self }
    /// Called when an enabled item is chosen via click, `Enter`, or `Space`.
    pub fn on_choose<S: 'static>(self, f: impl Fn(&mut S, usize, &str) + 'static) -> Self {
        self.on_choose_tx(move |s: &mut S, i, id, _: &mut Tx| f(s, i, id))
    }
    /// [`Self::on_choose`] with [`Tx`]. Chains after any press handler already on an item visual.
    pub fn on_choose_tx<S: 'static>(self, f: impl Fn(&mut S, usize, &str, &mut Tx) + 'static) -> Self {
        self.on_choose_handler(Rc::new(move |s, i, id, tx| { if let Some(s) = s.cast::<S>() { f(s, i, id, tx); } }))
    }
    /// Installs a pre-erased [`ItemHandler`] invoked when an enabled item is chosen, chaining
    /// after any press handler already attached to an item visual.
    pub fn on_choose_handler(mut self, handler: ItemHandler) -> Self { self.on_choose = Some(handler); self }
    /// Called when `Escape` is pressed while focus is inside the listbox.
    pub fn on_escape<S: 'static>(self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_escape_handler(TxHandler::from_erased(move |s, tx| { if let Some(s) = s.cast::<S>() { f(s, tx); } }))
    }
    /// Installs a pre-erased [`TxHandler`] invoked when `Escape` is pressed inside the listbox.
    pub fn on_escape_handler(mut self, handler: TxHandler) -> Self { self.on_escape = Some(handler); self }

    /// Builds the headless listbox or menu element.
    pub fn build(self) -> El {
        let count = self.items.len();
        let controlled_active = Self::clamp_active(
            match self.active {
                Some(ActiveTarget::Index(i)) => Some(i),
                Some(ActiveTarget::Id(ref id)) => self.items.iter().position(|it| it.id == *id),
                None => None,
            },
            count,
            |i| self.items[i].disabled,
        );
        let active_idx = controlled_active
            .or_else(|| {
                self.items
                    .iter()
                    .position(|it| (it.selected || it.checked == Some(true)) && !it.disabled)
            })
            .or_else(|| self.items.iter().position(|it| !it.disabled));

        let mut root = self.container.unwrap_or_else(|| match self.orientation {
            Orientation::Horizontal => row(),
            Orientation::Vertical => col(),
        });
        root = root.key(self.key.clone()).role(self.container_role);
        if self.emit_orientation {
            root = root.orientation(self.orientation);
        }
        if self.focus_group {
            root = root.focus_group();
        }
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

        let has_callbacks = self.on_active.is_some()
            || self.on_active_id.is_some()
            || self.on_choose.is_some()
            || self.on_escape.is_some();
        if has_callbacks || (!self.items.is_empty() && !self.key.is_empty()) {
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

            let handler = KeyHandler::from_erased(move |mut s, ev, tx| -> bool {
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
                            cb(s.reborrow(), idx, tx);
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
                            cb.call(s, tx);
                            true
                        } else {
                            false
                        }
                    }
                    RovingOutcome::Ignored => false,
                }
            });
            root = root.on_key_handler(handler);
        }

        for (i, mut item) in self.items.into_iter().enumerate() {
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
                item.visual.take().unwrap_or_else(el)
            };

            let id = item.id.clone();
            let disabled = item.disabled;
            let mut row_el = item.apply_to(visual, ItemWire {
                default_role: self.item_role,
                key: Some(item_key(&self.key, &id)),
                position: Some((i, count)),
                focusable: true,
                active: is_active,
                emit_aria_selected: true,
                preserve_blank_label: false,
            });
            if !disabled
                && let Some(on_choose) = &self.on_choose
            {
                let cb = on_choose.clone();
                row_el = row_el.chain_on_press_handler(TxHandler::from_erased(move |s, tx| {
                    cb(s, i, &id, tx);
                }));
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
    close: Option<TxHandler>,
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
    pub fn on_active_tx<S: 'static>(mut self, f: impl Fn(&mut S, usize, &mut Tx) + 'static) -> Self { self.listbox = self.listbox.on_active_tx(f); self }
    /// Installs a pre-erased [`Notify<usize>`] invoked when keyboard roving moves active index.
    pub fn on_active_handler(mut self, handler: Notify<usize>) -> Self { self.listbox = self.listbox.on_active_handler(handler); self }
    /// Called with the item's `id` when keyboard roving moves the active menu item.
    pub fn on_active_id<S: 'static>(mut self, f: impl Fn(&mut S, &str) + 'static) -> Self { self.listbox = self.listbox.on_active_id(f); self }
    /// [`Self::on_active_id`] with [`Tx`].
    pub fn on_active_id_tx<S: 'static>(mut self, f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self { self.listbox = self.listbox.on_active_id_tx(f); self }
    /// Installs a pre-erased [`StrHandler`] invoked when keyboard roving moves active item id.
    pub fn on_active_id_handler(mut self, handler: StrHandler) -> Self { self.listbox = self.listbox.on_active_id_handler(handler); self }
    /// Called when an enabled menu item is chosen.
    pub fn on_choose<S: 'static>(mut self, f: impl Fn(&mut S, usize, &str) + 'static) -> Self { self.listbox = self.listbox.on_choose(f); self }
    /// [`Self::on_choose`] with [`Tx`].
    pub fn on_choose_tx<S: 'static>(mut self, f: impl Fn(&mut S, usize, &str, &mut Tx) + 'static) -> Self { self.listbox = self.listbox.on_choose_tx(f); self }
    /// Installs a pre-erased [`ItemHandler`] invoked when an enabled menu item is chosen.
    pub fn on_choose_handler(mut self, handler: ItemHandler) -> Self { self.listbox = self.listbox.on_choose_handler(handler); self }
    /// Installs a pre-erased [`TxHandler`] invoked when `Escape` is pressed inside an inline menu.
    pub fn on_escape_handler(mut self, handler: TxHandler) -> Self { self.listbox = self.listbox.on_escape_handler(handler); self }
    /// Called when the anchored menu is dismissed via Escape or outside press.
    pub fn on_close<S: 'static>(self, f: impl Fn(&mut S) + 'static) -> Self { self.on_close_handler(TxHandler::new(move |s: &mut S, _: &mut Tx| f(s))) }
    /// [`Self::on_close`] with [`Tx`].
    pub fn on_close_tx<S: 'static>(self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self { self.on_close_handler(TxHandler::new(f)) }
    /// Installs a pre-erased [`TxHandler`] invoked when the anchored menu is dismissed.
    pub fn on_close_handler(mut self, handler: TxHandler) -> Self { self.close = Some(handler); self }

    /// Whether the menu container emits an accessibility orientation attribute (default `true`).
    pub fn emit_orientation(mut self, emit: bool) -> Self { self.listbox = self.listbox.emit_orientation(emit); self }
    /// Wires `expanded`, `has_popup(Menu)`, and `controls` onto a menu trigger element.
    pub fn wire_trigger(&self, trigger: El) -> El {
        trigger.expanded(self.open).has_popup(HasPopup::Menu).controls(self.listbox.key.clone())
    }

    /// Builds a standalone inline headless menu without a popover wrapper.
    pub fn build(self) -> El {
        self.listbox.build()
    }

    /// Builds the trigger in place and mounts the menu as an anchored modal overlay in `layer`
    /// while `open` is true.
    pub fn build_anchored(mut self, layer: &mut Vec<El>) -> El {
        self.listbox.key = crate::content_key(&self.key);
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
            pop = pop.on_close_handler(close);
        }
        if self.open {
            pop = pop.content(self.listbox.build());
        }
        pop.build(layer)
    }
}
