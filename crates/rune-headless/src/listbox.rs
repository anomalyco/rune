//! Composable headless [`Listbox`] and [`Menu`] primitives with full ARIA roles, disabled-aware
//! roving keyboard navigation, type-ahead, and render-prop / slot-based custom visuals.

use std::rc::Rc;

use rune::{El, HasPopup, Key, KeyHandler, Mods, Orientation, Tx, TxHandler, col, el, row};

use super::list_nav::{allows_list_mods, type_ahead_slot};
use super::menu::{MenuEntry, is_submenu_close_key, submenu_arrows};
use super::popover::{apply_opt, builder_setters, handler_pair_setters};
use super::roving::{RovingAxis, RovingFocus, RovingOutcome};
use super::tabs::{NavMeta, focused_nav_index, orientation_to_axis};
use crate::{ItemHandler, Notify, StrHandler, nonblank};

pub use crate::menu::Menu;

type RenderItem = Box<dyn Fn(ListboxItemState<'_>) -> El>;
pub(crate) type RenderSeparator = Box<dyn Fn() -> El>;
pub(crate) type RenderLabel = Box<dyn Fn(&str) -> El>;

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
    pub(crate) key: String,
    container_role: &'static str,
    item_role: &'static str,
    label: Option<String>,
    orientation: Orientation,
    multiselectable: bool,
    wrap: bool,
    space_activates: bool,
    require_active: bool,
    pub(crate) passive: bool,
    focus_group: bool,
    emit_orientation: bool,
    emit_position_in_set: bool,
    active: Option<ActiveTarget>,
    entries: Vec<MenuEntry<ListboxItem>>,
    container: Option<El>,
    render_item: Option<RenderItem>,
    pub(crate) render_separator: Option<RenderSeparator>,
    pub(crate) render_label: Option<RenderLabel>,
    on_active: Option<Notify<usize>>,
    on_active_id: Option<StrHandler>,
    on_choose: Option<ItemHandler>,
    pub(crate) on_escape: Option<TxHandler>,
    pub(crate) on_open_submenu: Option<ItemHandler>,
    pub(crate) on_close_submenu: Option<TxHandler>,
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

    pub(crate) fn new_inner(key: String) -> Self {
        Self {
            key,
            container_role: "listbox",
            item_role: "option",
            label: None,
            orientation: Orientation::Vertical,
            multiselectable: false,
            wrap: true,
            space_activates: true,
            require_active: false,
            passive: false,
            focus_group: true,
            emit_orientation: true,
            emit_position_in_set: true,
            active: None,
            entries: Vec::new(),
            container: None,
            render_item: None,
            render_separator: None,
            render_label: None,
            on_active: None,
            on_active_id: None,
            on_choose: None,
            on_escape: None,
            on_open_submenu: None,
            on_close_submenu: None,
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
        (some:
            on_active_handler => on_active: Notify<usize>,
            on_active_id_handler => on_active_id: StrHandler,
            on_choose_handler => on_choose: ItemHandler,
            on_escape_handler => on_escape: TxHandler
        )
        (boxed: render_item: impl Fn(ListboxItemState<'_>) -> El + 'static)
    );

    /// Whether `Enter` (and `Space` when [`Self::space_activates`] is enabled) requires an active
    /// highlighted item instead of falling back to the first enabled item (`false` by default).
    ///
    /// Also leaves all items unhighlighted (and omits `aria-activedescendant`) while no active
    /// item is set, so pull-down menus can pass `Enter` through to their trigger button.
    pub fn require_active(mut self, required: bool) -> Self {
        self.require_active = required;
        self
    }

    /// Enables passive / hover-opened ("glanced") keyboard mode (`false` by default).
    ///
    /// While no item is active, leaves all items unhighlighted and listens via
    /// [`El::key_layer_handler`] so only unmodified axis arrow keys engage selection; unrelated
    /// keys (`Enter`, `Space`, `Home`/`End`, `PageUp`/`PageDown`, type-ahead, and `Escape`) pass
    /// through to the focused element. Once an item is active, normal roving navigation applies.
    pub fn passive(mut self, passive: bool) -> Self {
        self.passive = passive;
        self
    }

    /// Appends one item to the listbox.
    pub fn item(mut self, item: ListboxItem) -> Self {
        self.entries.push(MenuEntry::item(item));
        self
    }

    /// Appends multiple items to the listbox.
    pub fn items(mut self, items: impl IntoIterator<Item = ListboxItem>) -> Self {
        self.entries.extend(items.into_iter().map(MenuEntry::item));
        self
    }

    pub(crate) fn push_entry(mut self, entry: MenuEntry<ListboxItem>) -> Self {
        self.entries.push(entry);
        self
    }

    pub(crate) fn extend_entries(
        mut self,
        entries: impl IntoIterator<Item = MenuEntry<ListboxItem>>,
    ) -> Self {
        self.entries.extend(entries);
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
        let mut meta_vec = Vec::new();
        let mut blocked_vec = Vec::new();
        let mut submenu_vec = Vec::new();
        let mut first_selected = None;
        let mut first_interactive = None;
        let mut first_enabled = None;
        for entry in &self.entries {
            let MenuEntry::Item(it) = entry else {
                continue;
            };
            let idx = meta_vec.len();
            if !it.disabled {
                if first_enabled.is_none() {
                    first_enabled = Some(idx);
                }
                if !it.aria_disabled && first_interactive.is_none() {
                    first_interactive = Some(idx);
                }
                if (it.selected || it.checked == Some(true)) && first_selected.is_none() {
                    first_selected = Some(idx);
                }
            }
            meta_vec.push(NavMeta {
                id: it.id.clone(),
                key: item_key(&self.key, &it.id),
                label: it.label.clone(),
                disabled: it.disabled,
                pinned: false,
            });
            blocked_vec.push(it.disabled || it.aria_disabled);
            submenu_vec.push(it.has_popup == Some(HasPopup::Menu));
        }
        let count = meta_vec.len();
        let controlled_active = Self::clamp_active(
            match self.active {
                Some(ActiveTarget::Index(i)) => Some(i),
                Some(ActiveTarget::Id(ref id)) => meta_vec.iter().position(|m| m.id == *id),
                None => None,
            },
            count,
            |i| meta_vec[i].disabled,
        );
        let active_idx = if self.require_active || self.passive {
            controlled_active
        } else {
            controlled_active
                .or(first_selected)
                .or(first_interactive)
                .or(first_enabled)
        };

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
            active_idx.map(|i| meta_vec[i].key.clone()) => active_descendant,
        );

        let nav_meta: Rc<[NavMeta]> = meta_vec.into();
        let blocked: Rc<[bool]> = blocked_vec.into();
        let has_submenu: Rc<[bool]> = submenu_vec.into();

        let has_callbacks = self.on_active.is_some()
            || self.on_active_id.is_some()
            || self.on_choose.is_some()
            || self.on_escape.is_some()
            || self.on_open_submenu.is_some()
            || self.on_close_submenu.is_some();
        if has_callbacks || (count > 0 && !self.key.is_empty()) {
            let axis = orientation_to_axis(self.orientation);
            let wrap = self.wrap;
            let space_activates = self.space_activates;
            let require_active = self.require_active;
            let passive = self.passive;
            let layer_meta = passive.then(|| Rc::clone(&nav_meta));
            let on_active = self.on_active.clone();
            let on_active_id = self.on_active_id.clone();
            let on_choose = self.on_choose.clone();
            let on_escape = self.on_escape.clone();
            let on_open_submenu = self.on_open_submenu.clone();
            let on_close_submenu = self.on_close_submenu.clone();
            let ta_slot = (count > 0).then(|| type_ahead_slot(&self.key));

            let handler = KeyHandler::from_erased(move |mut s, ev, tx| -> bool {
                let current = controlled_active.or_else(|| focused_nav_index(&nav_meta, tx));
                if passive && current.is_none() && !axis.matches_unmodified_arrow(ev) {
                    return false;
                }
                let dir = tx.key_direction();

                if let Some(cb) = &on_close_submenu
                    && (axis == RovingAxis::Vertical || ev.key == Key::Escape)
                    && is_submenu_close_key(ev, dir)
                {
                    if let Some(slot) = &ta_slot {
                        slot.borrow_mut().reset();
                    }
                    cb.call(s, tx);
                    return true;
                }

                if let Some(cb) = &on_open_submenu
                    && axis == RovingAxis::Vertical
                    && ev.mods == Mods::default()
                    && ev.key == submenu_arrows(dir).0
                    && let Some(idx) = current
                    && !blocked[idx]
                    && has_submenu[idx]
                {
                    if let Some(slot) = &ta_slot {
                        slot.borrow_mut().reset();
                    }
                    cb(s, idx, &nav_meta[idx].id, tx);
                    return true;
                }

                let now = tx.clock();
                let prior_ta = ta_slot
                    .as_ref()
                    .map(|slot| std::mem::take(&mut *slot.borrow_mut()))
                    .unwrap_or_default();
                let was_typing = prior_ta.is_active(now);
                let mut roving = RovingFocus::new()
                    .axis(axis)
                    .wrap(wrap)
                    .space_activates(space_activates)
                    .require_active(require_active || passive)
                    .type_ahead_enabled(true)
                    .active(current)
                    .with_type_ahead(prior_ta);
                let outcome = roving.handle_key(
                    ev,
                    dir,
                    now,
                    nav_meta.len(),
                    |i| nav_meta[i].label.as_str(),
                    |i| nav_meta[i].disabled,
                );
                if let Some(slot) = &ta_slot {
                    *slot.borrow_mut() = roving.into_type_ahead();
                }

                match outcome {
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
                        } else if has_submenu[idx]
                            && let Some(cb) = &on_open_submenu
                        {
                            cb(s, idx, &nav_meta[idx].id, tx);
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
                    RovingOutcome::Ignored => {
                        // Swallow unmatched continuations (including Space) while a prefix is live
                        // so the enclosing focus_group neither activates the focused row on Space
                        // nor restarts single-letter type-select on the trailing character.
                        let consumed_typing = was_typing
                            && allows_list_mods(ev.mods)
                            && !ev.mods.cmd
                            && matches!(&ev.key, Key::Text(t) if !t.trim().is_empty() || t == " ");
                        if consumed_typing {
                            tx.live_only();
                            true
                        } else {
                            false
                        }
                    }
                }
            });
            if let Some(layer_meta) = layer_meta {
                let layer_handler = handler.clone();
                let layer_key = self.key.clone();
                root = root.key_layer_handler(KeyHandler::from_erased(move |s, ev, tx| {
                    if focused_nav_index(&layer_meta, tx).is_some()
                        || tx.focused() == Some(layer_key.as_str())
                    {
                        return false;
                    }
                    layer_handler.call(s, ev, tx)
                }));
            }
            root = root.on_key_handler(handler);
        }

        // Defer `role("group")` until an item follows so empty labels never emit empty groups.
        enum PendingGroup {
            Label(usize, String, El),
            Active(El),
        }
        let flush = |root: El, pending: Option<PendingGroup>| match pending {
            Some(PendingGroup::Label(_, _, label_row)) => root.child(label_row),
            Some(PendingGroup::Active(g)) => root.child(g),
            None => root,
        };

        let mut group: Option<PendingGroup> = None;
        let mut item_idx = 0usize;
        for (entry_idx, entry) in self.entries.into_iter().enumerate() {
            match entry {
                MenuEntry::Item(mut item) => {
                    let i = item_idx;
                    item_idx += 1;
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
                    let is_submenu = item.has_popup == Some(HasPopup::Menu);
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
                    if !inactive {
                        let press_cb = if is_submenu {
                            self.on_open_submenu.as_ref().or(self.on_choose.as_ref())
                        } else {
                            self.on_choose.as_ref()
                        };
                        if let Some(cb) = press_cb {
                            let cb = cb.clone();
                            row_el = row_el.chain_on_press(TxHandler::from_erased(move |s, tx| {
                                cb(s, i, &id, tx);
                            }));
                        }
                    }
                    match group.take() {
                        Some(PendingGroup::Label(label_idx, name, label_row)) => {
                            let g = match self.orientation {
                                Orientation::Horizontal => row(),
                                Orientation::Vertical => col(),
                            }
                            .key(format!("{}-group-{label_idx}", self.key))
                            .role("group")
                            .label(name);
                            group = Some(PendingGroup::Active(g.child(label_row).child(row_el)));
                        }
                        Some(PendingGroup::Active(g)) => {
                            group = Some(PendingGroup::Active(g.child(row_el)));
                        }
                        None => root = root.child(row_el),
                    }
                }
                MenuEntry::Separator => {
                    root = flush(root, group.take());
                    let mut sep = self.render_separator.as_ref().map_or_else(el, |r| r());
                    if sep.key_ref().is_none() {
                        sep = sep.key(format!("{}-sep-{entry_idx}", self.key));
                    }
                    root = root.child(sep.role("separator"));
                }
                MenuEntry::Label(label) => {
                    root = flush(root, group.take());
                    let mut label_row = self.render_label.as_ref().map_or_else(el, |r| r(&label));
                    if label_row.key_ref().is_none() {
                        label_row = label_row.key(format!("{}-label-{entry_idx}", self.key));
                    }
                    group = Some(PendingGroup::Label(entry_idx, label, label_row.a11y_hidden()));
                }
                MenuEntry::Custom(custom) => {
                    root = flush(root, group.take());
                    root = root.child(custom);
                }
            }
        }
        flush(root, group)
    }
}
