//! Composable headless [`Listbox`] and [`Menu`] primitives with full ARIA roles, disabled-aware
//! roving keyboard navigation, type-ahead, and render-prop / slot-based custom visuals.

use std::rc::Rc;

use rune::{El, HasPopup, KeyHandler, Orientation, Tx, TxHandler, col, el, row};

use super::floating::FloatingPlacement;
use super::popover::{
    Popover, apply_opt, builder_setters, delegate_builder_methods, floating_builder_setters,
    handler_pair_setters, tx_handler_setters,
};
use super::roving::RovingOutcome;
use super::tabs::{NavMeta, focused_nav_index, orientation_to_axis, run_roving_key};
use crate::{ItemHandler, Notify, Placement, StrHandler, nonblank};

type RenderItem = Box<dyn Fn(ListboxItemState<'_>) -> El>;

enum ActiveTarget {
    Index(usize),
    Id(String),
}

fn item_key(list_key: &str, item_id: &str) -> String {
    [list_key, "-item-", item_id].concat()
}

/// Decorates `el` as a WAI-ARIA `listbox` container (`role="listbox"`) with focus-group routing,
/// optional accessible name, orientation, `aria-multiselectable`, and `aria-activedescendant`.
pub fn aria_listbox(
    el: El,
    label: Option<&str>,
    orientation: Option<Orientation>,
    multiselectable: bool,
    active_descendant: Option<&str>,
) -> El {
    let mut e = el.role("listbox").focus_group();
    if let Some(lbl) = label.and_then(nonblank) {
        e = e.label(lbl);
    }
    if let Some(o) = orientation {
        e = e.orientation(o);
    }
    if multiselectable {
        e = e.multiselectable(true);
    }
    if let Some(active) = active_descendant.and_then(nonblank) {
        e = e.active_descendant(active);
    }
    e
}

/// Decorates `el` as a WAI-ARIA `option` (`role="option"`), optionally omitting
/// `aria-posinset`/`aria-setsize` when `pos_in_set` is `None` (for virtualized or filtered lists).
///
/// `pos_in_set`, when `Some((pos, size))`, carries 1-based `(position, set_size)` values forwarded
/// to [`El::position_in_set`].
pub fn aria_option(
    el: El,
    label: Option<&str>,
    selected: bool,
    active: bool,
    disabled: bool,
    pos_in_set: Option<(usize, usize)>,
) -> El {
    let mut e = el
        .role("option")
        .checked(selected)
        .focus_selected(active)
        .disabled(disabled);
    if let Some(lbl) = label.and_then(nonblank) {
        e = e.label(lbl);
    }
    if let Some((pos, size)) = pos_in_set {
        e = e.position_in_set(pos, size);
    }
    e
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

#[derive(Default)]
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
    aria_disabled: bool,
    visual: Option<El>,
}

/// Alias for [`ListboxItem`] when authoring a headless [`Menu`].
pub type MenuItem = ListboxItem;

impl ListboxItem {
    /// Creates an item with a stable `id` and accessible `label`.
    ///
    /// `id` must be unique among items in the same [`Listbox`] or [`Menu`]: each option element is
    /// keyed `{key}-item-{id}` (duplicate ids are renamed by Rune's duplicate-key diagnostics).
    #[inline]
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self::new_inner(id.into(), label.into())
    }

    fn new_inner(id: String, label: String) -> Self {
        Self {
            id,
            label,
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
            aria_disabled: false,
            visual: None,
        }
    }

    builder_setters!(
        (nonblank: description, shortcut, help, controls)
        (set(bool): selected, disabled, aria_disabled)
        (some: expanded => expanded: bool, has_popup => has_popup: HasPopup, visual => visual: El)
        (get_str: id => id, label => label)
    );

    /// Marks the item as a checkable menu item (`role="menuitemcheckbox"`, `aria-checked`).
    pub fn checked(mut self, checked: bool) -> Self {
        self.role = Some("menuitemcheckbox");
        self.checked = Some(checked);
        self
    }

    /// Marks the item as a radio menu item (`role="menuitemradio"`, `aria-checked`).
    pub fn radio(mut self, checked: bool) -> Self {
        self.role = Some("menuitemradio");
        self.checked = Some(checked);
        self
    }

    fn apply_to(self, visual: El, wire: ItemWire) -> El {
        let role = self.role.unwrap_or(wire.default_role);
        let mut row_el = visual.role(role);
        apply_opt!(row_el; wire.key => key);
        if wire.preserve_blank_label {
            if let Some(name) = nonblank(self.label) {
                row_el = row_el.label(name);
            }
        } else {
            row_el = row_el.label(self.label);
        }
        if let Some((index, count)) = wire.position {
            row_el = row_el.position_in_set(index + 1, count);
        }
        if wire.focusable {
            row_el = row_el.focusable(!self.disabled);
        }
        row_el = if self.disabled {
            row_el.disabled(true)
        } else if self.aria_disabled {
            row_el.aria_disabled(true)
        } else {
            row_el.disabled(false)
        };
        row_el = row_el.focus_selected(wire.active);
        if let Some(checked) = self.checked {
            row_el = row_el.checked(checked);
        } else if wire.emit_aria_selected && (role == "option" || self.selected) {
            row_el = row_el.checked(self.selected);
        }
        apply_opt!(row_el;
            self.shortcut => shortcut_hint,
            self.help => help,
            self.description => description,
            self.expanded => expanded,
            self.has_popup => has_popup,
            self.controls => controls,
        );
        row_el
    }

    fn build_with_wire(mut self, wire: ItemWire) -> El {
        let v = self.visual.take().unwrap_or_else(el);
        self.apply_to(v, wire)
    }

    /// Wires a single non-focusable `option` row with optional 0-based `(index, count)` set
    /// metadata (`None` omits `aria-posinset`/`aria-setsize` for virtualized or filtered lists).
    pub fn build_option(self, position: Option<(usize, usize)>, active: bool) -> El {
        self.build_with_wire(ItemWire {
            default_role: "option",
            position,
            active,
            ..ItemWire::default()
        })
    }

    /// Like [`Self::build_option`], also emitting explicit `aria-selected` (`checked`) from
    /// [`Self::selected`] so option rows expose selected state independently of active focus.
    pub fn build_option_selected(self, position: Option<(usize, usize)>, active: bool) -> El {
        self.build_with_wire(ItemWire {
            default_role: "option",
            position,
            active,
            emit_aria_selected: true,
            ..ItemWire::default()
        })
    }

    /// Wires a single non-focusable `option` row for virtualized listboxes whose keys are stamped
    /// by `El::virtual_rows` and whose focus remains in an external field.
    pub fn build_virtual_option(self, index: usize, count: usize, active: bool) -> El {
        self.build_option(Some((index, count)), active)
    }

    /// Like [`Self::build_virtual_option`], also emitting explicit `aria-selected` (`checked`)
    /// from [`Self::selected`] so multi-select option rows expose checked/selected state
    /// independently of the active keyboard highlight.
    pub fn build_virtual_option_selected(self, index: usize, count: usize, active: bool) -> El {
        self.build_option_selected(Some((index, count)), active)
    }

    /// Wires a single focusable `menuitem` (or checkable/radio override) keyed `key`.
    pub fn build_menu_item(self, key: String, active: bool) -> El {
        self.build_with_wire(ItemWire {
            default_role: "menuitem",
            key: Some(key),
            focusable: true,
            active,
            ..ItemWire::default()
        })
    }

    /// Wires a single focusable `menuitem` preserving its existing key and non-empty label when
    /// this item's label is blank (for menubar triggers).
    pub fn build_menu_item_unkeyed(self, active: bool) -> El {
        self.build_with_wire(ItemWire {
            default_role: "menuitem",
            focusable: true,
            active,
            preserve_blank_label: true,
            ..ItemWire::default()
        })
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
    emit_position_in_set: bool,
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
    #[inline]
    pub fn new(key: impl Into<String>) -> Self {
        Self::new_inner(key.into())
    }

    fn new_inner(key: String) -> Self {
        Self {
            key,
            container_role: "listbox",
            item_role: "option",
            label: None,
            orientation: Orientation::Vertical,
            multiselectable: false,
            wrap: true,
            space_activates: true,
            focus_group: true,
            emit_orientation: true,
            emit_position_in_set: true,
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

    /// Returns `active` only when it is in bounds and refers to an enabled item.
    pub fn clamp_active(
        active: Option<usize>,
        count: usize,
        is_disabled: impl Fn(usize) -> bool,
    ) -> Option<usize> {
        active.filter(|&i| i < count && !is_disabled(i))
    }

    builder_setters!(
        (set(bool): focus_group, emit_orientation, emit_position_in_set, multiselectable, wrap, space_activates)
        (set(Orientation): orientation)
        (nonblank: label)
        (some(El): container)
        (push: item, items => items: ListboxItem)
        (some:
            on_active_handler => on_active: Notify<usize>,
            on_active_id_handler => on_active_id: StrHandler,
            on_choose_handler => on_choose: ItemHandler,
            on_escape_handler => on_escape: TxHandler
        )
        (boxed: render_item: impl Fn(ListboxItemState<'_>) -> El + 'static)
    );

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

    handler_pair_setters!(cast:
        on_active, on_active_tx => on_active_handler(i: usize);
        on_active_id, on_active_id_tx => on_active_id_handler(id: &str);
        on_choose, on_choose_tx => on_choose_handler(i: usize, id: &str);
    );

    /// Called when `Escape` is pressed while focus is inside the listbox.
    pub fn on_escape<S: 'static>(self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_escape_handler(TxHandler::from_erased(move |s, tx| {
            if let Some(s) = s.cast::<S>() {
                f(s, tx);
            }
        }))
    }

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
            .or_else(|| self.items.iter().position(|it| !it.disabled && !it.aria_disabled))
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
        apply_opt!(root;
            self.label => label,
            active_idx.map(|i| item_key(&self.key, &self.items[i].id)) => active_descendant,
        );

        let nav_meta: Rc<[NavMeta]> = self
            .items
            .iter()
            .map(|it| NavMeta {
                id: it.id.clone(),
                key: item_key(&self.key, &it.id),
                label: it.label.clone(),
                disabled: it.disabled,
                pinned: false,
            })
            .collect();

        let blocked: Rc<[bool]> = self
            .items
            .iter()
            .map(|it| it.disabled || it.aria_disabled)
            .collect();

        let has_callbacks = self.on_active.is_some()
            || self.on_active_id.is_some()
            || self.on_choose.is_some()
            || self.on_escape.is_some();
        if has_callbacks || (!self.items.is_empty() && !self.key.is_empty()) {
            let axis = orientation_to_axis(self.orientation);
            let wrap = self.wrap;
            let space_activates = self.space_activates;
            let on_active = self.on_active.clone();
            let on_active_id = self.on_active_id.clone();
            let on_choose = self.on_choose.clone();
            let on_escape = self.on_escape.clone();

            let handler = KeyHandler::from_erased(move |mut s, ev, tx| -> bool {
                let current = controlled_active.or_else(|| focused_nav_index(&nav_meta, tx));
                match run_roving_key(
                    &nav_meta,
                    current,
                    axis,
                    wrap,
                    space_activates,
                    true,
                    ev,
                    tx,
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
                        if blocked[idx] {
                            true
                        } else if let Some(cb) = &on_choose {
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
                    disabled: item.disabled || item.aria_disabled,
                })
            } else {
                item.visual.take().unwrap_or_else(el)
            };

            let id = item.id.clone();
            let inactive = item.disabled || item.aria_disabled;
            let mut row_el = item.apply_to(
                visual,
                ItemWire {
                    default_role: self.item_role,
                    key: Some(item_key(&self.key, &id)),
                    position: self.emit_position_in_set.then_some((i, count)),
                    focusable: true,
                    active: is_active,
                    emit_aria_selected: true,
                    preserve_blank_label: false,
                },
            );
            if !inactive && let Some(on_choose) = &self.on_choose {
                let cb = on_choose.clone();
                row_el = row_el.chain_on_press(TxHandler::from_erased(move |s, tx| {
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
    #[inline]
    pub fn new(key: impl Into<String>) -> Self {
        Self::new_inner(key.into())
    }

    fn new_inner(key: String) -> Self {
        Self {
            listbox: Listbox::new_inner([key.as_str(), "-menu"].concat()).as_menu(),
            key,
            trigger: None,
            open: false,
            floating: FloatingPlacement::new(Placement::BottomStart),
            close: None,
        }
    }

    delegate_builder_methods!(
        listbox => "Listbox";
        ((bool): wrap, emit_orientation, emit_position_in_set)
        (label(label: impl Into<String>))
        (active(index: Option<usize>))
        (active_id(id: Option<&str>))
        (item(item: MenuItem))
        (items(items: impl IntoIterator<Item = MenuItem>))
        (container(container: El))
        (render_item(render: impl Fn(ListboxItemState<'_>) -> El + 'static))
        (on_active<S: 'static>(f: impl Fn(&mut S, usize) + 'static))
        (on_active_tx<S: 'static>(f: impl Fn(&mut S, usize, &mut Tx) + 'static))
        (on_active_handler(handler: Notify<usize>))
        (on_active_id<S: 'static>(f: impl Fn(&mut S, &str) + 'static))
        (on_active_id_tx<S: 'static>(f: impl Fn(&mut S, &str, &mut Tx) + 'static))
        (on_active_id_handler(handler: StrHandler))
        (on_choose<S: 'static>(f: impl Fn(&mut S, usize, &str) + 'static))
        (on_choose_tx<S: 'static>(f: impl Fn(&mut S, usize, &str, &mut Tx) + 'static))
        (on_choose_handler(handler: ItemHandler))
        (on_escape_handler(handler: TxHandler))
        (build() -> El)
    );

    floating_builder_setters!(trigger: trigger);
    floating_builder_setters!(placement: floating);
    builder_setters!((set(bool): open) (some: on_close_handler => close: TxHandler));
    tx_handler_setters!(
        on_close,
        on_close_tx,
        on_close_handler,
        "Called when the anchored menu is dismissed via Escape or outside press."
    );

    /// Wires `expanded`, `has_popup(Menu)`, and (while `open` is `true`) `controls` onto a menu
    /// trigger element.
    ///
    /// Keeps `self.listbox.key` (`{key}-menu` by default) for inline menus and split-overlay
    /// callers such as `rune-kit-core`. When passed to [`Self::build_anchored`], `Popover`
    /// replaces `controls` (single `Option<Box<str>>`) with `{key}-content` while open.
    pub fn wire_trigger(&self, trigger: El) -> El {
        let t = trigger
            .expanded(self.open)
            .has_popup(HasPopup::Menu)
            .press_on_return();
        if self.open { t.controls(self.listbox.key.clone()) } else { t }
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
        apply_opt!(pop; self.trigger => trigger, self.close => on_close_handler);
        if self.open {
            pop = pop.content(self.listbox.build());
        }
        pop.build(layer)
    }
}
