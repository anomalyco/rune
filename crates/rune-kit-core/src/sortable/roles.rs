//! Accessibility role configuration and wrapper/content a11y helpers for
//! [`SortableList`](super::SortableList).

use rune::{El, TxHandler};


use crate::Kit;

/// Controls the accessibility roles emitted by [`SortableList`](super::SortableList) on its
/// container and item slots.
///
/// By default ([`Self::List`]), `SortableList` emits `role("list")` on its container and
/// `role("listitem")` on each item slot. When embedding a sortable list inside a host widget whose
/// rows carry their own ARIA role (such as `menuitemcheckbox` inside a `menu`, `option` inside a
/// `listbox`, `row` inside a `grid`, or `tab` inside a `tablist`), choose [`Self::Host`] so
/// `SortableList` marks its internal layout wrappers `role("none")` and lets each row's content
/// keep its own role, accessible name, and selection state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SortableItemRole {
    /// Standard list (`"list"` container, `"listitem"` item slots; default).
    #[default]
    List,
    /// Flattened hierarchical tree (`"tree"` container, `"treeitem"` item slots).
    Tree,
    /// Host-owned roles: internal wrappers (`list`, built-in scroll wrappers, `body`, `slot`,
    /// `inner`) carry `role("none")` so AccessKit omits them and places each item's content
    /// directly under the enclosing host container (or [`SortableGroup`](super::SortableGroup)'s
    /// `role("group")`).
    Host,
    /// Explicit `(container, item)` roles. `None` marks the corresponding wrapper `role("none")`;
    /// `item: None` transfers item metadata and handle-less interaction onto the row's content
    /// element, matching [`Self::Host`].
    Custom {
        container: Option<&'static str>,
        item: Option<&'static str>,
    },
}

impl SortableItemRole {
    /// Accessible role for the list container, or `None` when transparent (`role("none")`).
    #[inline]
    pub(crate) const fn container_role(self) -> Option<&'static str> {
        match self {
            Self::List => Some("list"),
            Self::Tree => Some("tree"),
            Self::Host => None,
            Self::Custom { container, .. } => container,
        }
    }

    /// Accessible role for each item slot, or `None` when the row's own content owns the role.
    #[inline]
    pub(crate) const fn item_role(self) -> Option<&'static str> {
        match self {
            Self::List => Some("listitem"),
            Self::Tree => Some("treeitem"),
            Self::Host => None,
            Self::Custom { item, .. } => item,
        }
    }

    /// Returns `true` when item slots are transparent (`role("none")`) and each row's content
    /// owns its accessible role, metadata, and handle-less reorder wiring.
    #[inline]
    pub(crate) const fn uses_host_item(self) -> bool {
        self.item_role().is_none()
    }

    /// Returns `true` when internal body wrappers should carry `role("none")` so AccessKit does
    /// not interpose a `Role::Group` between containers and items.
    #[inline]
    pub(crate) const fn transparent_body(self) -> bool {
        matches!(self, Self::Host | Self::Custom { .. })
    }

    /// Returns `true` when the list container itself is omitted (`role("none")`) so neither the
    /// list container nor built-in scroll wrappers should emit a container role or take focus.
    #[inline]
    pub(crate) const fn omits_container(self) -> bool {
        self.container_role().is_none()
    }

    /// Returns `true` when built-in scroll host/viewport wrappers should carry `role("none")` so
    /// host containers own the rows directly.
    #[inline]
    pub(crate) const fn transparent_scroll_wrappers(self) -> bool {
        self.omits_container()
    }
}

/// Accessible metadata carried by one [`SortableItem`](super::SortableItem).
pub(crate) struct ItemA11yMeta {
    pub label: String,
    pub description: Option<String>,
    pub selected: bool,
    pub level: Option<u32>,
    pub expanded: Option<bool>,
    pub position_in_set: Option<(usize, usize)>,
    pub fallback_pos: (usize, usize),
}

/// Fallback element key assigned to a handle-less host-role item's content element when the caller
/// did not set an explicit [`El::key`], so keyboard moves can restore focus onto it.
pub(crate) fn host_item_key(list_key: &str, item_id: &str) -> String {
    format!("{list_key}-host-item-{item_id}")
}

/// Applies container role and optional accessible label to the outer list element.
pub(crate) fn apply_container_a11y(list: El, item_role: SortableItemRole, label: Option<&str>) -> El {
    match item_role.container_role() {
        Some(role) => {
            let list = list.role(role);
            match label {
                Some(text) => list.label(text.to_owned()),
                None => list,
            }
        }
        None => list.role("none"),
    }
}

/// Marks an internal layout wrapper `role("none")` when `transparent` is `true`.
#[inline]
pub(crate) fn apply_wrapper_role(el: El, transparent: bool) -> El {
    if transparent { el.role("none") } else { el }
}

/// Applies slot-level accessibility role and metadata when `item_role` owns the item role, or
/// marks `slot` `role("none")` without metadata when the host row owns it.
pub(crate) fn apply_slot_a11y(mut slot: El, item_role: SortableItemRole, meta: ItemA11yMeta) -> El {
    let Some(role) = item_role.item_role() else {
        return slot.role("none");
    };
    let (pos, size) = meta.position_in_set.unwrap_or(meta.fallback_pos);
    slot = slot.role(role).label(meta.label).focus_selected(meta.selected).position_in_set(pos, size);
    if let Some(desc) = meta.description {
        slot = slot.description(desc);
    }
    if let Some(level) = meta.level {
        slot = slot.level(level);
    }
    if let Some(open) = meta.expanded {
        slot = slot.expanded(open);
    }
    slot
}

/// Stamps item metadata directly onto a host-role row's content element while preserving the
/// host element's own role, explicit label, and unselected/managed selection state.
pub(crate) fn apply_host_content_a11y(mut content: El, meta: ItemA11yMeta) -> El {
    let (pos, size) = meta.position_in_set.unwrap_or(meta.fallback_pos);
    content = content.position_in_set(pos, size);
    if content.label_ref().is_none() && !meta.label.trim().is_empty() {
        content = content.label(meta.label);
    }
    if meta.selected {
        content = content.focus_selected(true);
    }
    if let Some(desc) = meta.description {
        content = content.description(desc);
    }
    if let Some(level) = meta.level {
        content = content.level(level);
    }
    if let Some(open) = meta.expanded {
        content = content.expanded(open);
    }
    content
}

/// Chains optional `SortableItem::on_press` / `on_double_press` directly onto a host-role row's
/// content element without clobbering its existing press handler or role, and applies the kit
/// focus ring when the row is focusable via `on_press` or handle-less keyboard reordering.
pub(crate) fn attach_host_press_handlers_color(
    mut content: El,
    on_press: Option<TxHandler>,
    on_double_press: Option<TxHandler>,
    kbd_focusable: bool,
    border_focus: rune::Color,
) -> El {
    let has_press = on_press.is_some();
    if let Some(h) = on_press {
        content = content.focusable(true).press_on_return().chain_on_press(h);
    }
    if let Some(h) = on_double_press {
        content = content.on_double_press(h);
    }
    if has_press || kbd_focusable {
        content = super::items::apply_slot_focus_ring_color(content, border_focus);
    }
    content
}

pub(crate) fn attach_host_press_handlers(
    content: El,
    on_press: Option<TxHandler>,
    on_double_press: Option<TxHandler>,
    kbd_focusable: bool,
    k: &Kit,
) -> El {
    attach_host_press_handlers_color(content, on_press, on_double_press, kbd_focusable, k.c.border_focus)
}
