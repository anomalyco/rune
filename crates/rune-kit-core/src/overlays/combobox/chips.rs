//! Default multi-select trigger chrome: wrapping removable chips, custom chip slots, roving
//! keyboard navigation, and disclosure chevron.

use std::collections::HashMap;
use std::rc::Rc;

use rune::{El, Icon, TxHandler, el, icon, row, text};
use rune_headless::{
    ComboboxChipRemove, ComboboxChipState, ComboboxLabels, ComboboxOption, combobox_chip_key,
    resolve_combobox_multi_trigger_value, resolve_combobox_selected_labels,
};

use super::{ChipContentFn, ChipWithFn, ComboboxBind};
use crate::overlays::overlay::trigger_key;
use crate::{Kit, State};

const LINEAR_SCAN_LIMIT: usize = 64;

struct ResolvedMultiSelection<'a> {
    items: Vec<(&'a str, &'a str, Option<&'a ComboboxOption>)>,
    trigger_value: Option<String>,
    copy_value: Option<String>,
}

fn resolve_multi_selection<'a>(
    options: &'a [ComboboxOption],
    selected: &'a [String],
    selected_labels: Option<&'a [String]>,
    current_label: Option<&str>,
    need_copy_value: bool,
) -> ResolvedMultiSelection<'a> {
    if selected.len().saturating_mul(options.len()) <= LINEAR_SCAN_LIMIT {
        let trigger_value = resolve_combobox_multi_trigger_value(
            options,
            selected,
            selected_labels,
            current_label,
        );
        let items = if selected.is_empty() {
            Vec::new()
        } else {
            resolve_combobox_selected_labels(options, selected, selected_labels)
                .into_iter()
                .map(|(id, label)| (id, label, options.iter().find(|o| o.id == id)))
                .collect()
        };
        let copy_value = if need_copy_value && !selected.is_empty() {
            if current_label.is_some() {
                resolve_combobox_multi_trigger_value(options, selected, selected_labels, None)
            } else {
                trigger_value.clone()
            }
        } else {
            None
        };
        return ResolvedMultiSelection { items, trigger_value, copy_value };
    }
    let mut index: HashMap<&'a str, usize> = HashMap::with_capacity(options.len());
    for (idx, opt) in options.iter().enumerate() {
        index.entry(opt.id.as_str()).or_insert(idx);
    }
    let need_joined = current_label.is_none() || need_copy_value;
    let mut items = Vec::with_capacity(selected.len());
    let mut joined = String::new();
    for (i, id) in selected.iter().enumerate() {
        let option = index.get(id.as_str()).map(|&idx| &options[idx]);
        let label = selected_labels
            .and_then(|labels| labels.get(i))
            .map(String::as_str)
            .filter(|l| !l.is_empty())
            .or_else(|| option.map(|o| o.label.as_str()))
            .unwrap_or(id.as_str());
        if need_joined {
            if i > 0 {
                joined.push_str(", ");
            }
            joined.push_str(label);
        }
        items.push((id.as_str(), label, option));
    }
    let (trigger_value, copy_value) = match current_label {
        Some(explicit) => (
            Some(explicit.to_owned()),
            if need_copy_value { Some(joined) } else { None },
        ),
        None => {
            let copy = if need_copy_value { Some(joined.clone()) } else { None };
            (Some(joined), copy)
        }
    };
    ResolvedMultiSelection { items, trigger_value, copy_value }
}

pub(super) struct MultiTriggerSpec<'a> {
    pub(super) key: &'a str,
    pub(super) open: bool,
    pub(super) disabled: bool,
    pub(super) invalid: bool,
    pub(super) read_only: bool,
    pub(super) plain: bool,
    pub(super) chip_tab_stops: bool,
    pub(super) chip_hit_slop: Option<f32>,
    pub(super) fill: bool,
    pub(super) width: f32,
    pub(super) label: Option<&'a str>,
    pub(super) placeholder: &'a str,
    pub(super) current_label: Option<&'a str>,
    pub(super) focused_chip: Option<&'a str>,
    pub(super) labels: &'a ComboboxLabels,
    pub(super) options: &'a [ComboboxOption],
    pub(super) selected: &'a [String],
    pub(super) selected_labels: Option<&'a [String]>,
    pub(super) render_chip: Option<&'a ChipContentFn>,
    pub(super) render_chip_with: Option<&'a ChipWithFn>,
}

pub(super) fn build_multi_trigger(
    spec: MultiTriggerSpec<'_>,
    k: &Kit,
    bind: &dyn ComboboxBind,
) -> El {
    let c = &k.c;
    let m = k.field_metrics();
    let show_invalid = spec.invalid && !spec.disabled;
    let read_only = spec.read_only && !spec.disabled;
    // Use effective `read_only` (not raw `spec.read_only`): `disabled` overrides `read_only` and
    // keeps the disabled remove `button` mounted inside the chip, so never nest `button` in it.
    let copy_button_role = read_only && spec.render_chip_with.is_none();
    let open = spec.open && !spec.disabled && !spec.read_only;
    let name = spec.label.unwrap_or(spec.placeholder);
    let resolved = resolve_multi_selection(
        spec.options,
        spec.selected,
        spec.selected_labels,
        spec.current_label,
        !spec.disabled,
    );
    let sm = k.select_metrics();
    let chevron: &'static Icon = if open { k.glyph.chevron_up } else { k.glyph.chevron_down };
    let touch = k.touch_controls();
    let mut chips = row()
        .key("chips")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .flex_wrap()
        .gap(if touch { 6.0 } else { 4.0 })
        .center_y();
    let selected_rc: Rc<[String]> = Rc::from(spec.selected);
    if spec.selected.is_empty() {
        chips = chips.child(
            text(spec.placeholder)
                .key("placeholder")
                .font(k.ty.ui_compact)
                .color(if show_invalid && k.invalid_text { c.danger.fg } else { k.field_placeholder_color() })
                .truncate()
                .a11y_hidden(),
        );
    } else {
        if !copy_button_role {
            chips = chips.role("list");
        }
        let base_chip_h = k.text_size(20.0);
        let chip_h = if touch { 38.0_f32.max(base_chip_h) } else { base_chip_h };
        let btn_s = k.text_size(16.0);
        let close_s = k.text_size(10.0);
        for (index, (id, label, option)) in resolved.items.into_iter().enumerate() {
            let focused = !spec.disabled && spec.focused_chip == Some(id);
            let chip_state = ComboboxChipState {
                index,
                id,
                label,
                option,
                focused,
                disabled: spec.disabled,
                read_only,
            };
            let remove_handle = ComboboxChipRemove::new(
                spec.key,
                id,
                spec.labels.remove_label(label),
                spec.labels.removed_announcement(label),
                spec.disabled || spec.read_only,
                bind.chip_remove_handler(id.to_owned()),
            );
            let mut chip = if let Some(render_with) = spec.render_chip_with {
                render_with(chip_state, remove_handle)
            } else {
                let inner = match spec.render_chip {
                    Some(render) => render(chip_state).a11y_hidden(),
                    None => text(label)
                        .key("label")
                        .font(k.ty.small_medium)
                        .color(c.text_base)
                        .shrink()
                        .truncate()
                        .a11y_hidden(),
                };
                let pill = row()
                    .min_h(chip_h)
                    .gap(2.0)
                    .center_y()
                    .radius(k.radius.sm)
                    .fill(c.layer_02)
                    .border(1.0, c.border_base);
                if read_only {
                    pill.px(if touch { 10.0 } else { 6.0 }).child(inner)
                } else {
                    let remove_visual = if touch {
                        let hit_s = k.touch_floor(btn_s);
                        let pad_y = ((hit_s - chip_h) * 0.5).max(0.0);
                        let mut vis = el()
                            .key("remove-visual")
                            .size(btn_s, btn_s)
                            .center()
                            .radius(k.radius.sm)
                            .a11y_hidden()
                            .child(icon(k.glyph.close, close_s).color(c.icon_muted).a11y_hidden());
                        if !spec.disabled {
                            vis = k.apply_hover_motion(vis.group_fill(c.hover));
                        }
                        el().size(hit_s, hit_s)
                            .my(-pad_y)
                            .center()
                            .radius(k.radius.sm)
                            .hover_group_pointer()
                            .child(vis)
                    } else {
                        let b = el()
                            .size(btn_s, btn_s)
                            .center()
                            .radius(k.radius.sm)
                            .child(icon(k.glyph.close, close_s).color(c.icon_muted).a11y_hidden());
                        if !spec.disabled { k.apply_hover_motion(b.hover(c.hover)) } else { b }
                    };
                    let remove_visual = if !spec.disabled {
                        let remove_slop = spec.chip_hit_slop.unwrap_or_else(|| {
                            if touch { 0.0 } else { ((24.0 - btn_s) * 0.5).max(0.0) }
                        });
                        remove_visual.hit_slop(remove_slop)
                    } else {
                        remove_visual
                    };
                    let remove_btn = remove_handle.bind(remove_visual);
                    pill.pl(if touch { 10.0 } else { 6.0 })
                        .pr(if touch { 0.0 } else { 2.0 })
                        .child(inner)
                        .child(remove_btn)
                }
            };
            chip = chip
                .key(combobox_chip_key(spec.key, id))
                .role(if copy_button_role { "button" } else { "listitem" })
                .label(label)
                .disabled(spec.disabled)
                .focusable(!spec.disabled)
                .tab_index(if !spec.disabled && spec.chip_tab_stops { 0 } else { -1 })
                .tab_always(!spec.disabled && spec.chip_tab_stops)
                .keyboard_focus_only();
            if !spec.disabled {
                if let Some(slop) = spec.chip_hit_slop {
                    chip = chip.hit_slop(slop);
                } else if !touch && spec.render_chip_with.is_none() {
                    chip = chip.hit_slop_xy(0.0, ((24.0 - chip_h) * 0.5).max(0.0));
                }
                chip = chip.focus_ring(1.5, 0.0, c.border_focus).focus_ring_always();
                if copy_button_role {
                    let copy_label = label.to_owned();
                    chip = chip.press_on_return().chain_on_press(TxHandler::any(move |tx| {
                        if !copy_label.is_empty() {
                            tx.copy(copy_label.as_str());
                        }
                    }));
                } else if !spec.read_only {
                    chip = bind.bind_trigger(chip, spec.selected.first().cloned(), spec.key.to_owned());
                }
                chip = bind.bind_chip(
                    chip,
                    spec.key.to_owned(),
                    Rc::clone(&selected_rc),
                    index,
                    id.to_owned(),
                    label.to_owned(),
                    spec.labels.clone(),
                    spec.read_only,
                );
            }
            chips = chips.child(chip);
        }
    }
    let chevron_el = el()
        .size(sm.chevron_box, sm.chevron_box)
        .center()
        .child(icon(chevron, sm.chevron).key("chevron").color(c.icon_muted))
        .a11y_hidden();
    let base = row().center_y();
    let mut t = if spec.fill { base.w_full().shrink() } else { base.w(spec.width) }
        .key(trigger_key(&[spec.key, "-value"].concat()))
        .min_h(m.height)
        .pl(if spec.selected.is_empty() { m.padding_x } else { (m.padding_x - 4.0).max(4.0) })
        .pr(6.0)
        .py(3.0)
        .gap(6.0)
        .role("combobox")
        .label(name)
        .disabled(spec.disabled)
        .focusable(!spec.disabled)
        .tab_always(!spec.disabled)
        .child(chips)
        .child(chevron_el);
    if show_invalid {
        t = t.invalid(true);
    }
    if read_only {
        t = t.read_only(true);
    }
    if !spec.disabled && !spec.selected.is_empty() {
        t = bind.bind_trigger_chip_key(
            t,
            spec.key.to_owned(),
            selected_rc,
            resolved.copy_value,
            read_only,
        );
    }
    if let Some(val) = resolved.trigger_value {
        t = t.a11y_value(val);
    }
    t = if open || spec.disabled {
        t.no_focus_ring()
    } else if let Some(highlight) = k.forced {
        t.focus_within_ring(2.0, 2.0, highlight)
    } else if show_invalid || spec.plain {
        t.no_focus_ring()
    } else {
        t.focus_within_ring(m.focus_width, m.focus_offset, c.border_focus).focus_within_flat()
    };
    let shell_state = if spec.disabled {
        State::Disabled
    } else if open {
        State::Hover
    } else {
        State::Rest
    };
    crate::controls::text_input::field_shell(k, t, spec.plain, shell_state, show_invalid, false)
}

#[cfg(test)]
mod selection_index_tests {
    use rune_headless::{
        ComboboxOption, resolve_combobox_multi_trigger_value, resolve_combobox_selected_labels,
    };

    use super::{LINEAR_SCAN_LIMIT, resolve_multi_selection};

    fn assert_parity(
        options: &[ComboboxOption],
        selected: &[String],
        selected_labels: Option<&[String]>,
        current_label: Option<&str>,
        need_copy_value: bool,
    ) {
        let got = resolve_multi_selection(
            options,
            selected,
            selected_labels,
            current_label,
            need_copy_value,
        );
        let want_items: Vec<(&str, &str, Option<&ComboboxOption>)> = if selected.is_empty() {
            Vec::new()
        } else {
            resolve_combobox_selected_labels(options, selected, selected_labels)
                .into_iter()
                .map(|(id, label)| (id, label, options.iter().find(|o| o.id == id)))
                .collect()
        };
        let want_trigger = resolve_combobox_multi_trigger_value(
            options,
            selected,
            selected_labels,
            current_label,
        );
        let want_copy = if need_copy_value && !selected.is_empty() {
            resolve_combobox_multi_trigger_value(options, selected, selected_labels, None)
        } else {
            None
        };
        assert_eq!(got.items, want_items);
        assert_eq!(got.trigger_value, want_trigger);
        assert_eq!(got.copy_value, want_copy);
    }

    fn make_options(n: usize) -> Vec<ComboboxOption> {
        (0..n).map(|i| ComboboxOption::new(format!("id-{i}"), format!("Label {i}"))).collect()
    }

    fn owned(items: &[&str]) -> Vec<String> {
        items.iter().copied().map(str::to_owned).collect()
    }

    #[test]
    fn linear_and_indexed_paths_match_reference_across_thresholds() {
        assert_eq!(LINEAR_SCAN_LIMIT, 64);
        for (k, n) in [(0, 0), (0, 100), (100, 0), (8, 8), (8, 9), (9, 8), (1, 65), (65, 1)] {
            let options = make_options(n);
            let selected: Vec<String> = (0..k).map(|i| format!("id-{i}")).collect();
            for current_label in [None, Some(""), Some("Summary")] {
                for need_copy in [false, true] {
                    assert_parity(&options, &selected, None, current_label, need_copy);
                }
            }
        }
    }

    #[test]
    fn indexed_path_preserves_first_match_fallbacks_and_duplicates() {
        // 10 options x 9 selected = 90 > LINEAR_SCAN_LIMIT (64).
        let mut options = make_options(7);
        options.push(ComboboxOption::new("dup", "First Dup").detail("first"));
        options.push(ComboboxOption::new("dup", "Second Dup").detail("second"));
        options.push(ComboboxOption::new("empty-lbl", ""));
        let selected = owned(&[
            "dup",
            "missing",
            "empty-lbl",
            "id-0",
            "dup",
            "id-1",
            "",
            "id-2",
            "id-3",
        ]);
        let labels = owned(&[
            "",
            "Override Missing",
            "Override Empty",
            "Override First",
            "Second Dup Override",
            "",
        ]);
        for selected_labels in [None, Some(labels.as_slice())] {
            for current_label in [None, Some(""), Some("9 chosen")] {
                for need_copy in [false, true] {
                    assert_parity(&options, &selected, selected_labels, current_label, need_copy);
                }
            }
        }
        let got = resolve_multi_selection(&options, &selected, None, Some("9 chosen"), true);
        assert_eq!(got.items[0].1, "First Dup");
        assert_eq!(got.items[0].2.map(|o| o.detail.as_str()), Some("first"));
        assert_eq!(got.items[1], ("missing", "missing", None));
        assert_eq!(got.items[2].1, "");
        assert_eq!(got.items[2].2.map(|o| o.id.as_str()), Some("empty-lbl"));
        assert_eq!(got.items[6], ("", "", None));
        assert_eq!(got.trigger_value.as_deref(), Some("9 chosen"));
        assert_eq!(
            got.copy_value.as_deref(),
            Some("First Dup, missing, , Label 0, First Dup, Label 1, , Label 2, Label 3")
        );

        // 4 options x 5 selected = 20 <= LINEAR_SCAN_LIMIT (64) matches the indexed prefix.
        let small_options = [
            ComboboxOption::new("dup", "First Dup").detail("first"),
            ComboboxOption::new("dup", "Second Dup").detail("second"),
            ComboboxOption::new("empty-lbl", ""),
            ComboboxOption::new("id-0", "Label 0"),
        ];
        let small_selected = owned(&["dup", "missing", "empty-lbl", "id-0", "dup"]);
        let small = resolve_multi_selection(&small_options, &small_selected, None, None, true);
        assert_eq!(small.items.as_slice(), &got.items[..5]);
    }
}
