//! WAI-ARIA `tree` / `treeitem` attribute helpers for headless trees.

use rune::El;

use crate::nonblank;

use super::TreeRow;

/// WAI-ARIA `treeitem` attribute descriptor (`level`, `expanded`, `selected`, `set_size`, `pos_in_set`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TreeItemAria<'a> {
    pub label: Option<&'a str>,
    /// 1-based ARIA `aria-level` (`depth + 1`).
    pub level: u32,
    /// `Some(open)` for a branch (`aria-expanded`), `None` for a leaf.
    pub expanded: Option<bool>,
    pub selected: bool,
    /// Optional explicit 1-based `(pos_in_set, set_size)`.
    pub pos_in_set: Option<(usize, usize)>,
}

impl<'a> TreeItemAria<'a> {
    /// Builds an ARIA descriptor from a [`TreeRow`] snapshot (`level = row.depth + 1`).
    pub fn from_row(row: &TreeRow<'_>) -> Self {
        Self {
            label: None,
            level: row.depth.saturating_add(1),
            expanded: row.expanded,
            selected: row.selected,
            pos_in_set: None,
        }
    }
    /// Sets `aria-label`.
    pub fn label(mut self, label: &'a str) -> Self {
        self.label = Some(label);
        self
    }
    /// Sets explicit 1-based `aria-posinset` and `aria-setsize`.
    pub fn position(mut self, pos_in_set: usize, set_size: usize) -> Self {
        self.pos_in_set = Some((pos_in_set, set_size));
        self
    }
    /// Sets `aria-checked` (`Some(true)` = checked, `Some(false)` = unchecked, `None` = mixed)
    /// and returns an extended [`TreeItemAriaExt`] builder without altering [`TreeItemAria`] fields.
    pub fn checked(self, state: Option<bool>) -> TreeItemAriaExt<'a> {
        TreeItemAriaExt::from(self).checked(state)
    }
    /// Sets `aria-controls` pointing at `target_key` (for example a collapsible child group).
    pub fn controls(self, target_key: &'a str) -> TreeItemAriaExt<'a> {
        TreeItemAriaExt::from(self).controls(target_key)
    }
    /// Sets whether this tree item is disabled (`aria-disabled` / `El::disabled`).
    pub fn disabled(self, disabled: bool) -> TreeItemAriaExt<'a> {
        TreeItemAriaExt::from(self).disabled(disabled)
    }
    /// Applies these WAI-ARIA attributes onto `el`.
    pub fn apply(self, el: El) -> El {
        aria_tree_item(el, self)
    }
}

/// Extended WAI-ARIA `treeitem` builder adding optional `checked`, `controls`, and `disabled`
/// state on top of [`TreeItemAria`] without breaking existing [`TreeItemAria`] struct literals.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TreeItemAriaExt<'a> {
    pub base: TreeItemAria<'a>,
    checked: Option<Option<bool>>,
    controls: Option<&'a str>,
    disabled: bool,
}

impl<'a> From<TreeItemAria<'a>> for TreeItemAriaExt<'a> {
    fn from(base: TreeItemAria<'a>) -> Self {
        Self {
            base,
            checked: None,
            controls: None,
            disabled: false,
        }
    }
}

impl<'a> TreeItemAriaExt<'a> {
    /// Builds an extended ARIA descriptor from a [`TreeRow`] snapshot, forwarding `row.is_disabled()`.
    pub fn from_row(row: &TreeRow<'_>) -> Self {
        Self::from(TreeItemAria::from_row(row)).disabled(row.is_disabled())
    }
    /// Sets `aria-label`.
    pub fn label(mut self, label: &'a str) -> Self {
        self.base.label = Some(label);
        self
    }
    /// Sets explicit 1-based `aria-posinset` and `aria-setsize`.
    pub fn position(mut self, pos_in_set: usize, set_size: usize) -> Self {
        self.base.pos_in_set = Some((pos_in_set, set_size));
        self
    }
    /// Sets `aria-checked` (`Some(true)` = checked, `Some(false)` = unchecked, `None` = mixed).
    pub fn checked(mut self, state: Option<bool>) -> Self {
        self.checked = Some(state);
        self
    }
    /// Sets `aria-controls` pointing at `target_key`.
    pub fn controls(mut self, target_key: &'a str) -> Self {
        self.controls = Some(target_key);
        self
    }
    /// Sets whether this tree item is disabled (`aria-disabled` / `El::disabled`).
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
    /// Applies these WAI-ARIA attributes onto `el`.
    pub fn apply(self, el: El) -> El {
        aria_tree_item_extra(el, self.base, self.checked, self.controls, self.disabled)
    }
}

/// Decorates `el` as a WAI-ARIA `treeitem` with optional tri-state `checked`, `controls`, and
/// `disabled` attributes in addition to [`aria_tree_item`].
pub fn aria_tree_item_extra(
    el: El,
    item: TreeItemAria<'_>,
    checked: Option<Option<bool>>,
    controls: Option<&str>,
    disabled: bool,
) -> El {
    let mut e = aria_tree_item(el, item);
    if let Some(state) = checked {
        e = match state {
            Some(on) => e.checked(on),
            None => e.checked_mixed(),
        };
    }
    if let Some(target) = controls.filter(|s| !s.is_empty()) {
        e = e.controls(target);
    }
    if disabled {
        e = e.disabled(true);
    }
    e
}

/// Decorates `el` as a focusable WAI-ARIA `tree` container with optional `label`,
/// `multiselectable`, and `aria-activedescendant`.
pub fn aria_tree(
    el: El,
    label: Option<&str>,
    multiselectable: bool,
    active_descendant: Option<&str>,
) -> El {
    let mut e = el.role("tree").focusable(true);
    if let Some(lbl) = label.and_then(nonblank) {
        e = e.label(lbl);
    }
    if multiselectable {
        e = e.multiselectable(true);
    }
    if let Some(id) = active_descendant.filter(|s| !s.is_empty()) {
        e = e.active_descendant(id);
    }
    e
}

/// Decorates `el` as a WAI-ARIA `treeitem` with `level`, `focus_selected`, optional `label`,
/// optional `expanded`, and optional `(pos_in_set, set_size)`.
pub fn aria_tree_item(el: El, item: TreeItemAria<'_>) -> El {
    let mut e = el.role("treeitem");
    if let Some(lbl) = item.label {
        e = e.label(lbl);
    }
    e = e.level(item.level).focus_selected(item.selected);
    if let Some(open) = item.expanded {
        e = e.expanded(open);
    }
    if let Some((pos, size)) = item.pos_in_set {
        e = e.position_in_set(pos, size);
    }
    e
}
