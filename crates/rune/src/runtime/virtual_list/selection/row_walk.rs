//! Collects selectable texts and `selection_copy` providers from built virtual rows.

use taffy::style::{Display, FlexDirection};

use super::{OffscreenText, Pins};
use crate::el::{El, SelectionCopy, TextSpec};

/// Collects selectable texts and `selection_copy` providers from an offscreen row `row_el`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn collect_virtual_row_selection(
    row_el: &El,
    list_path: &str,
    row_key: &str,
    row_index: usize,
    list_group: Option<&str>,
    list_inert: bool,
    list_selection_off: bool,
    texts: &mut Vec<OffscreenText>,
    copy_providers: &mut Vec<(String, SelectionCopy)>,
) {
    let mut order_in_row = 0usize;
    let row_path = crate::runtime::flatten::node_path(list_path, Some(row_key), 0);
    walk_row_el(
        row_el, list_path, row_key, row_index, &row_path, "",
        list_group, list_inert, list_selection_off, &mut order_in_row, texts, copy_providers,
    );
}

/// Collects one built row's selectable texts into `pins`. A row builder that panics before this
/// leaves everything collected before it in the state, as dev wrote straight into its list did.
#[allow(clippy::too_many_arguments)]
pub(crate) fn collect_row_into_pins(
    pins: &mut Pins,
    row_el: &El,
    list_path: &str,
    row_key: &str,
    row_index: usize,
    list_group: Option<&str>,
    list_inert: bool,
    list_selection_off: bool,
) {
    if let Some((texts, providers)) = pins.text_buffers() {
        collect_virtual_row_selection(
            row_el, list_path, row_key, row_index, list_group, list_inert, list_selection_off, texts, providers,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn walk_row_el<'a>(
    el: &'a El,
    list_path: &str,
    row_key: &str,
    row_index: usize,
    path: &'a str,
    rel_path: &str,
    parent_group: Option<&'a str>,
    parent_inert: bool,
    parent_selection_off: bool,
    order_in_row: &mut usize,
    texts: &mut Vec<OffscreenText>,
    copy_providers: &mut Vec<(String, SelectionCopy)>,
) {
    if el.vis.opacity <= 0.001
        || el.vis.cold.get().is_some_and(|c| c.layer_opacity <= 0.001)
        || el.cold.live.iter().any(|b| {
            b.property == crate::live::Property::Opacity
                && b.peek_f32().is_some_and(|v| v <= 0.001)
        })
    {
        return;
    }
    let inert = parent_inert || el.flags.has(crate::el::ElFlags::INERT);
    let selection_off = crate::el::selection_off(el.cold.selection_enabled, parent_selection_off);
    let group = if el.flags.has(crate::el::ElFlags::SELECTION_GROUP) { Some(path) } else { parent_group };
    if !inert && let Some(f) = el.handlers.get().and_then(|h| h.selection_copy.as_ref()) {
        copy_providers.push((path.to_owned(), f.clone()));
    }
    let is_row = el.style.display() == Display::Flex
        && matches!(el.style.flex_direction(), FlexDirection::Row | FlexDirection::RowReverse);
    let mut had_child_text = false;
    if !inert && !selection_off && el.cold.input.is_none() && let Some(t) = &el.text && t.selectable && !t.redacted {
        let mut spec = TextSpec::clone(t);
        if spec.positioned().is_none() {
            spec.apply_isolates();
            spec.apply_case();
        }
        texts.push(OffscreenText {
            list_path: list_path.to_owned(),
            row_key: row_key.to_owned(),
            row_index,
            order_in_row: *order_in_row,
            rel_path: rel_path.to_owned(),
            path: path.to_owned(),
            key: el.key.to_string_opt(),
            group_path: group.map(str::to_owned),
            spec,
            tab_before: false,
        });
        *order_in_row += 1;
        had_child_text = true;
    }
    for (i, child) in el.all_children().enumerate() {
        let child_path = crate::runtime::flatten::node_path(path, child.key.as_deref(), i);
        let child_rel = crate::runtime::flatten::node_path(rel_path, child.key.as_deref(), i);
        let before_len = texts.len();
        walk_row_el(
            child, list_path, row_key, row_index, &child_path, &child_rel,
            group, inert, selection_off, order_in_row, texts, copy_providers,
        );
        if texts.len() > before_len {
            if had_child_text {
                texts[before_len].tab_before = is_row;
            }
            had_child_text = true;
        }
    }
}
