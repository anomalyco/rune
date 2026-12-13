//! Collects selectable texts and `selection_copy` providers from built virtual rows,
//! expanding nested `RowSource` lists on demand when walking an unmounted outer row.

use taffy::style::{Display, FlexDirection};

use super::{MAX_VIRTUAL_COPY_ROWS, OffscreenText, Pins};
use crate::el::{El, SelectionCopy, TextSpec};

struct NestedWalk<'s> {
    state: crate::states::StatesRef<'s>,
    remaining_rows: usize,
    built_rows: usize,
    truncated: bool,
}

/// Collects selectable texts and `selection_copy` providers from an offscreen row `row_el`.
#[cfg(test)]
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
        list_group, list_inert, list_selection_off, &mut order_in_row, texts, copy_providers, None,
    );
}

/// Collects selectable texts and `selection_copy` providers from an offscreen row `row_el`,
/// expanding any nested `El::virtual_rows` `RowSource` inside it on demand using `state` up to
/// `max_nested_rows`. Returns `(nested_rows_built, truncated)`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn collect_virtual_row_selection_with_state(
    row_el: &El,
    list_path: &str,
    row_key: &str,
    row_index: usize,
    list_group: Option<&str>,
    list_inert: bool,
    list_selection_off: bool,
    state: crate::states::StatesRef<'_>,
    max_nested_rows: usize,
    texts: &mut Vec<OffscreenText>,
    copy_providers: &mut Vec<(String, SelectionCopy)>,
) -> (usize, bool) {
    let mut order_in_row = 0usize;
    let row_path = crate::runtime::flatten::node_path(list_path, Some(row_key), 0);
    let mut nested = NestedWalk {
        state,
        remaining_rows: max_nested_rows,
        built_rows: 0,
        truncated: false,
    };
    walk_row_el(
        row_el, list_path, row_key, row_index, &row_path, "",
        list_group, list_inert, list_selection_off, &mut order_in_row, texts, copy_providers,
        Some(&mut nested),
    );
    (nested.built_rows, nested.truncated)
}

/// Collects one built row's selectable texts into `pins`. A row builder that panics before this
/// leaves everything collected before it in the state, as dev wrote straight into its list did.
#[cfg(test)]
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

/// Like [`collect_row_into_pins`], also expanding nested `El::virtual_rows` sources on demand
/// using `state` (bounded by [`MAX_VIRTUAL_COPY_ROWS`]).
#[allow(clippy::too_many_arguments)]
pub(crate) fn collect_row_into_pins_with_state(
    pins: &mut Pins,
    row_el: &El,
    list_path: &str,
    row_key: &str,
    row_index: usize,
    list_group: Option<&str>,
    list_inert: bool,
    list_selection_off: bool,
    state: crate::states::StatesRef<'_>,
) {
    if let Some((texts, providers)) = pins.text_buffers() {
        let _ = collect_virtual_row_selection_with_state(
            row_el, list_path, row_key, row_index, list_group, list_inert, list_selection_off,
            state, MAX_VIRTUAL_COPY_ROWS, texts, providers,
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
    mut nested: Option<&mut NestedWalk<'_>>,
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
    if el.children.is_empty()
        && let Some(inner_rows) = el.cold.virtual_rows.as_ref()
        && let Some(nw) = nested.as_deref_mut()
    {
        let take = inner_rows.count.min(nw.remaining_rows);
        if take < inner_rows.count {
            nw.truncated = true;
        }
        let keys = inner_rows.collect_keys_range(nw.state, 0..take);
        for (inner_r, inner_key) in keys.iter().enumerate() {
            nw.remaining_rows = nw.remaining_rows.saturating_sub(1);
            nw.built_rows = nw.built_rows.saturating_add(1);
            let mut inner_row = inner_rows.build_row_unrecorded(nw.state, inner_r).key(inner_key.as_str());
            let child_path = crate::runtime::flatten::node_path(path, Some(inner_key.as_str()), inner_r);
            let child_rel = crate::runtime::flatten::node_path(rel_path, Some(inner_key.as_str()), inner_r);
            if !crate::input::key_diagnostics::clean(&inner_row) {
                let _ = crate::input::key_diagnostics::repair_at(&mut inner_row, &child_path);
            }
            let before_len = texts.len();
            walk_row_el(
                &inner_row, list_path, row_key, row_index, &child_path, &child_rel,
                group, inert, selection_off, order_in_row, texts, copy_providers, Some(&mut *nw),
            );
            if texts.len() > before_len {
                if had_child_text {
                    texts[before_len].tab_before = is_row;
                }
                had_child_text = true;
            }
        }
        return;
    }
    for (i, child) in el.all_children().enumerate() {
        let child_path = crate::runtime::flatten::node_path(path, child.key.as_deref(), i);
        let child_rel = crate::runtime::flatten::node_path(rel_path, child.key.as_deref(), i);
        let before_len = texts.len();
        walk_row_el(
            child, list_path, row_key, row_index, &child_path, &child_rel,
            group, inert, selection_off, order_in_row, texts, copy_providers, nested.as_deref_mut(),
        );
        if texts.len() > before_len {
            if had_child_text {
                texts[before_len].tab_before = is_row;
            }
            had_child_text = true;
        }
    }
}