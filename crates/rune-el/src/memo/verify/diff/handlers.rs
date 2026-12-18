//! Focus, input, cold-slot, and handler comparisons for debug `memo` stale-capture checks.

use std::sync::Arc;

use crate::el::{ElCold, FocusSpec, Handlers, InputSpec};

use super::{MemoDiff, diff, f32_eq, opt_box_eq, opt_f32_eq, snippet};

#[doc(hidden)] pub fn same_focus_semantic(a: &FocusSpec, b: &FocusSpec) -> bool {
    let FocusSpec {
        physical,
        focus_lost,
        enabled,
        opt_out,
        disabled,
        press_focus,
        autofocus,
        landmark_entry,
        tab_always,
        order,
        group,
        group_opt_out,
        group_axis,
        group_wrap,
        on_group_move,
        directional,
        selected,
        reveal_selected,
        selected_row,
        preserve_on_press,
        ring,
        ring_radius,
        within,
        ring_off,
        flat_within,
        within_keyboard,
        ring_for,
        ring_always,
        ring_except,
        default,
        press_on_return,
        press_on_space_release,
        highlight,
        fill,
        border,
        follows,
        return_to,
        below,
        hover_below,
        wheel_dismiss,
        set_value,
        step,
        step_limit,
        key_up,
        key,
        key_preview,
        caret_browsing,
        caret_on_pointer_focus,
        caret_row_stops,
    } = b;
    a.physical.is_some() == physical.is_some()
        && a.focus_lost.is_some() == focus_lost.is_some()
        && a.enabled == *enabled
        && a.opt_out == *opt_out
        && a.disabled == *disabled
        && a.press_focus == *press_focus
        && a.autofocus == *autofocus
        && a.landmark_entry == *landmark_entry
        && a.tab_always == *tab_always
        && a.order == *order
        && a.group == *group
        && a.group_opt_out == *group_opt_out
        && a.group_axis == *group_axis
        && a.group_wrap == *group_wrap
        && a.on_group_move.is_some() == on_group_move.is_some()
        && a.directional == *directional
        && a.selected == *selected
        && a.reveal_selected == *reveal_selected
        && a.selected_row == *selected_row
        && a.preserve_on_press == *preserve_on_press
        && a.ring == *ring
        && opt_f32_eq(a.ring_radius, *ring_radius)
        && a.within == *within
        && a.ring_off == *ring_off
        && a.flat_within == *flat_within
        && a.within_keyboard == *within_keyboard
        && a.ring_for == *ring_for
        && a.ring_always == *ring_always
        && a.ring_except == *ring_except
        && a.default == *default
        && a.press_on_return == *press_on_return
        && a.press_on_space_release == *press_on_space_release
        && a.highlight == *highlight
        && a.fill == *fill
        && a.border == *border
        && a.follows == *follows
        && a.return_to == *return_to
        && a.below == *below
        && a.hover_below == *hover_below
        && a.wheel_dismiss == *wheel_dismiss
        && a.set_value.is_some() == set_value.is_some()
        && a.step.is_some() == step.is_some()
        && a.step_limit.is_some() == step_limit.is_some()
        && a.key_up.is_some() == key_up.is_some()
        && a.key.is_some() == key.is_some()
        && a.key_preview.is_some() == key_preview.is_some()
        && a.caret_browsing == *caret_browsing
        && a.caret_on_pointer_focus == *caret_on_pointer_focus
        && a.caret_row_stops == *caret_row_stops
}

#[doc(hidden)] pub fn diff_input(
    a: &Option<Box<InputSpec>>,
    b: &Option<Box<InputSpec>>,
    secure: bool,
    path: &str,
) -> Option<MemoDiff> {
    let (ia, ib) = match (a, b) {
        (None, None) => return None,
        (Some(ia), Some(ib)) => (ia, ib),
        _ => return Some(diff(path, "input", None)),
    };
    if ia.edit.focused != ib.edit.focused {
        return Some(diff(
            path,
            "input focus",
            Some(format!("{} -> {}", ia.edit.focused, ib.edit.focused)),
        ));
    }
    if ia.edit.text != ib.edit.text {
        let detail = if secure {
            Some("[redacted] -> [redacted]".to_owned())
        } else {
            Some(format!(
                "{} -> {}",
                snippet(&ia.edit.text),
                snippet(&ib.edit.text)
            ))
        };
        return Some(diff(path, "input text", detail));
    }
    if ia.edit.anchor != ib.edit.anchor || ia.edit.focus != ib.edit.focus {
        return Some(diff(path, "input selection", None));
    }
    if ia.edit.is_secure() != ib.edit.is_secure()
        || ia.edit.is_revealed() != ib.edit.is_revealed()
        || ia.edit.preedit() != ib.edit.preedit()
    {
        return Some(diff(path, "input state", None));
    }
    if ia.animate_layout != ib.animate_layout
        || ia.placeholder != ib.placeholder
        || ia.placeholder_color != ib.placeholder_color
        || ia.placeholder_style != ib.placeholder_style
        || ia.caret != ib.caret
        || ia.selection != ib.selection
        || ia.single_line != ib.single_line
        || ia.input_budget != ib.input_budget
        || ia.placeholder_inked != ib.placeholder_inked
        || ia.caret_inked != ib.caret_inked
        || ia.caret_blink != ib.caret_blink
        || ia.caret_style != ib.caret_style
        || ia.selection_inked != ib.selection_inked
        || ia.model_flags != ib.model_flags
        || ia.revealed_override != ib.revealed_override
        || ia.line_home_end_override != ib.line_home_end_override
        || ia.return_inserts_newline_override != ib.return_inserts_newline_override
        || ia.concealed_override != ib.concealed_override
        || ia.replacements_override != ib.replacements_override
        || ia.byte_order_override != ib.byte_order_override
        || ia.viewport_text_fill != ib.viewport_text_fill
        || ia.decorations != ib.decorations
        || ia.decoration_strikes != ib.decoration_strikes
        || ia.decoration_double_strikes != ib.decoration_double_strikes
        || ia.decoration_double_underlines != ib.decoration_double_underlines
        || ia.decoration_overlines != ib.decoration_overlines
        || ia.decoration_lines != ib.decoration_lines
        || ia.highlights != ib.highlights
        || ia.line_fills != ib.line_fills
        || ia.line_widgets != ib.line_widgets
        || ia.line_layouts != ib.line_layouts
        || ia.no_wrap_ranges != ib.no_wrap_ranges
        || ia.span_styles != ib.span_styles
        || ia.rich_style != ib.rich_style
        || ia.code_block_style != ib.code_block_style
        || ia.field_menu_disabled != ib.field_menu_disabled
        || ia.spellcheck != ib.spellcheck
        || ia.spellcheck_skip != ib.spellcheck_skip
        || ia.reveal_caret_on_focus != ib.reveal_caret_on_focus
        || ia.select_all_on_focus != ib.select_all_on_focus
        || ia.drag_selection != ib.drag_selection
        || ia.accepts_text_drop != ib.accepts_text_drop
        || ia.coalesce_edits != ib.coalesce_edits
        || ia.multi_caret_click != ib.multi_caret_click
        || ia.read_only != ib.read_only
        || ia.local_only != ib.local_only
        || ia.secure != ib.secure
        || ia.selection_style != ib.selection_style
        || ia.input_mode != ib.input_mode
        || ia.enter_key_hint != ib.enter_key_hint
        || ia.autofill != ib.autofill
        || ia.autocapitalize != ib.autocapitalize
        || ia.autocorrect != ib.autocorrect
    {
        return Some(diff(path, "input", None));
    }
    None
}

#[doc(hidden)] pub fn same_el_cold_other(a: &ElCold, b: &ElCold) -> bool {
    let ElCold {
        rare,
        focus: _,
        memo: _,
        input: _,
        a11y: _,
        label: _,
        help: _,
        trace_name,
        trace_namespace,
        time_scale,
        scroll,
        scroll_axes,
        help_cut: _,
        help_open: _,
        help_side: _,
        selection_enabled,
        trailing_space_on_double_click,
        freeze_while_selected,
    } = b;
    a.trace_name == *trace_name
        && a.trace_namespace == *trace_namespace
        && a.scroll == *scroll
        && a.scroll_axes == *scroll_axes
        && f32_eq(a.time_scale, *time_scale)
        && a.selection_enabled == *selection_enabled
        && a.trailing_space_on_double_click == *trailing_space_on_double_click
        && a.freeze_while_selected == *freeze_while_selected
        && (crate::cold::Cold::ptr_eq(&a.rare, rare) || same_el_rare_other(&a.rare, rare))
}

fn same_el_rare_other(a: &crate::el::ElRare, b: &crate::el::ElRare) -> bool {
    let crate::el::ElRare {
        looping,
        loop_times,
        transition,
        motion,
        ride_bottom,
        role: _,
        live: _,
        above,
        above_boundary,
        portal: _,
        span_y_of,
        frame_motion,
        opacity_motion,
        lead,
        animated_changes,
        unmirrored,
        lang,
        width_leads,
        instant_entrances,
        mount_whole,
        option_as_alt,
        ime_purpose,
        window_drag_cold,
        transition_motion,
        transition_opacity_motion,
        enter_in_instant,
        matched,
        matched_motion,
        sticky,
        scroll_edges,
        growth,
        virtual_estimate,
        virtual_axis,
        virtual_grid,
        virtual_grid_full_rows,
        virtual_rows: _,
        virtual_rows_version,
        virtual_rows_prefix_version,
        virtual_rows_append_only,
        virtual_selection_skip_eager,
        virtual_overscan,
        virtual_keep_mounted_up_to,
        virtual_fill,
        virtual_row_heights,
        virtual_row_heights_version,
        virtual_row_estimates,
        virtual_row_estimates_version,
        virtual_row_set_pos,
        virtual_row_labels,
        virtual_sticky_headers,
        virtual_visible_inset,
        virtual_items,
        retained,
        retained_layer,
        glide,
        help_icons: _,
        help_cut_target: _,
        help_cut_rest: _,
        help_delay: _,
        help_anchor: _,
        large_content,
        material,
        native_view,
        aspect_fit,
        list_disc,
        wheel_scrolls,
        stick_bottom_stop,
        scroll_snap,
        on_path,
        data,
        expanded_memo: _,
        memo_identity: _,
        virtual_flat: _,
        scroll_source: _,
        virtual_source: _,
        virtual_append_source: _,
        virtual_items_source: _,
    } = b;
    opt_box_eq(&a.looping, looping)
        && a.loop_times == *loop_times
        && opt_box_eq(&a.transition, transition)
        && a.motion == *motion
        && a.ride_bottom == *ride_bottom
        && a.above == *above
        && a.above_boundary == *above_boundary
        && a.span_y_of == *span_y_of
        && opt_box_eq(&a.frame_motion, frame_motion)
        && opt_box_eq(&a.opacity_motion, opacity_motion)
        && a.lead == *lead
        && a.animated_changes == *animated_changes
        && a.unmirrored == *unmirrored
        && a.lang == *lang
        && a.width_leads == *width_leads
        && a.instant_entrances == *instant_entrances
        && a.mount_whole == *mount_whole
        && a.option_as_alt == *option_as_alt
        && a.ime_purpose == *ime_purpose
        && a.window_drag_cold == *window_drag_cold
        && opt_box_eq(&a.transition_motion, transition_motion)
        && opt_box_eq(&a.transition_opacity_motion, transition_opacity_motion)
        && a.enter_in_instant == *enter_in_instant
        && a.matched == *matched
        && opt_box_eq(&a.matched_motion, matched_motion)
        && opt_box_eq(&a.sticky, sticky)
        && a.scroll_edges == *scroll_edges
        && opt_box_eq(&a.growth, growth)
        && opt_f32_eq(a.virtual_estimate, *virtual_estimate)
        && a.virtual_axis == *virtual_axis
        && a.virtual_grid == *virtual_grid
        && a.virtual_grid_full_rows == *virtual_grid_full_rows
        && a.virtual_rows_version == *virtual_rows_version
        && a.virtual_rows_prefix_version == *virtual_rows_prefix_version
        && a.virtual_rows_append_only == *virtual_rows_append_only
        && a.virtual_selection_skip_eager == *virtual_selection_skip_eager
        && a.virtual_overscan == *virtual_overscan
        && a.virtual_keep_mounted_up_to == *virtual_keep_mounted_up_to
        && a.virtual_fill == *virtual_fill
        && a.virtual_row_heights.is_some() == virtual_row_heights.is_some()
        && a.virtual_row_heights_version == *virtual_row_heights_version
        && a.virtual_row_estimates.is_some() == virtual_row_estimates.is_some()
        && a.virtual_row_estimates_version == *virtual_row_estimates_version
        && a.virtual_row_set_pos.is_some() == virtual_row_set_pos.is_some()
        && a.virtual_row_labels.is_some() == virtual_row_labels.is_some()
        && a.virtual_sticky_headers == *virtual_sticky_headers
        && a.virtual_visible_inset == *virtual_visible_inset
        && a.virtual_items.is_some() == virtual_items.is_some()
        && a.retained.is_some() == retained.is_some()
        && match (&a.retained_layer, retained_layer) {
            (Some(x), Some(y)) => x.same_bits(y),
            (None, None) => true,
            _ => false,
        }
        && a.glide == *glide
        && opt_box_eq(&a.large_content, large_content)
        && a.material == *material
        && a.native_view == *native_view
        && f32_eq(a.aspect_fit, *aspect_fit)
        && a.list_disc == *list_disc
        && a.wheel_scrolls == *wheel_scrolls
        && a.stick_bottom_stop == *stick_bottom_stop
        && a.scroll_snap == *scroll_snap
        && a.on_path.is_some() == on_path.is_some()
        && crate::el::data::same_internal_el_data(&a.data, data)
}

#[doc(hidden)] pub fn diff_handlers(a: &Handlers, b: &Handlers, path: &str) -> Option<MemoDiff> {
    let Handlers {
        mid,
        on_press,
        on_secondary_press,
        on_hover,
        on_hover_change,
        press_scale,
        press_offset,
        cursor,
        no_disabled_cursor,
        press_on_down,
    } = b;
    if a.cursor != *cursor {
        return Some(diff(
            path,
            "cursor",
            Some(format!("{:?} -> {:?}", a.cursor, cursor)),
        ));
    }
    let hot_options = a.no_disabled_cursor == *no_disabled_cursor
        && [a.press_scale[0].to_bits(), a.press_scale[1].to_bits()]
            == [press_scale[0].to_bits(), press_scale[1].to_bits()]
        && a.press_offset == *press_offset
        && a.press_on_down == *press_on_down;
    if !hot_options {
        return Some(diff(path, "handler options", None));
    }
    let hot_presence = a.on_press.is_some() == on_press.is_some()
        && a.on_secondary_press.is_some() == on_secondary_press.is_some()
        && a.on_hover.is_some() == on_hover.is_some()
        && a.on_hover_change.is_some() == on_hover_change.is_some();
    if !hot_presence {
        return Some(diff(path, "handler presence", None));
    }
    if crate::cold::Cold::ptr_eq(&a.mid, mid) {
        return None;
    }
    diff_handlers_mid(&a.mid, mid, path)
}

fn diff_handlers_mid(
    a: &crate::el::HandlersMid,
    b: &crate::el::HandlersMid,
    path: &str,
) -> Option<MemoDiff> {
    let crate::el::HandlersMid {
        rare,
        on_double_press,
        on_middle_press,
        on_focus_change,
        on_focus_within_change,
        on_pressing_change,
        on_pointer_move,
        on_escape,
        on_layout,
        on_visible,
        hover_delay,
        hover_tracks_bounds,
        wheel_passes_below,
        on_layout_exact,
    } = b;
    let same_mid_options = a.hover_delay == *hover_delay
        && a.hover_tracks_bounds == *hover_tracks_bounds
        && a.wheel_passes_below == *wheel_passes_below
        && a.on_layout_exact == *on_layout_exact;
    if !same_mid_options {
        return Some(diff(path, "handler options", None));
    }
    let same_mid_presence = a.on_double_press.is_some() == on_double_press.is_some()
        && a.on_middle_press.is_some() == on_middle_press.is_some()
        && a.on_focus_change.is_some() == on_focus_change.is_some()
        && a.on_focus_within_change.is_some() == on_focus_within_change.is_some()
        && a.on_pressing_change.is_some() == on_pressing_change.is_some()
        && a.on_pointer_move.is_some() == on_pointer_move.is_some()
        && a.on_escape.is_some() == on_escape.is_some()
        && a.on_layout.is_some() == on_layout.is_some()
        && a.on_visible.is_some() == on_visible.is_some();
    if !same_mid_presence {
        return Some(diff(path, "handler presence", None));
    }
    if crate::cold::Cold::ptr_eq(&a.rare, rare) {
        return None;
    }
    diff_handlers_rare(&a.rare, rare, path)
}

fn diff_handlers_rare(
    a: &crate::el::HandlersRare,
    b: &crate::el::HandlersRare,
    path: &str,
) -> Option<MemoDiff> {
    let crate::el::HandlersRare {
        on_a11y_action,
        custom_a11y_actions,
        on_magic_tap,
        on_paste,
        on_window_focus,
        on_spellcheck,
        on_spellcheck_languages,
        modal,
        on_back_gesture,
        key_layer,
        key_layer_up,
        menu_bar_key,
        menu_shortcut,
        menu_shortcut_fallback,
        modified_presses,
        on_any_press,
        secondary_repost,
        pointer_lock,
        gestures,
        on_drag,
        drag_out,
        drag_threshold,
        click_slop,
        touch_at_once,
        touch_drag_axis,
        claims_drag_axis,
        edge_drags,
        long_press,
        system_context_menu,
        selection_menu,
        keymap,
        control_click_presses,
        on_drag_start,
        on_drag_end,
        drop,
        app_drag,
        app_drop,
        on_at_bottom,
        on_scroll_snap,
        on_growth_settled,
        on_anim_complete,
        on_far_from_bottom,
        on_near_top,
        on_visible_rows,
        on_fully_visible_rows,
        on_visible_rows_detail,
        on_screen_layout,
        on_drawn_layout,
        on_intersection,
        on_mount,
        on_unmount,
        drawn_rect,
        drawn_layout_width,
        reveal_caret,
        on_scroll_offset,
        on_scroll_offset_tx,
        selection_copy,
        selection_copy_html,
        virtual_document_copy,
        on_selection_change,
        local_only,
        sites: _,
    } = b;
    let same_options = a.local_only == *local_only
        && a.secondary_repost == *secondary_repost
        && a.drag_threshold == *drag_threshold
        && opt_f32_eq(a.click_slop, *click_slop)
        && a.touch_at_once == *touch_at_once
        && a.touch_drag_axis == *touch_drag_axis
        && a.claims_drag_axis == *claims_drag_axis
        && a.control_click_presses == *control_click_presses
        && match (&a.modal, modal) {
            (None, None) => true,
            (Some(ma), Some(mb)) => {
                ma.dismiss.is_some() == mb.dismiss.is_some()
                    && ma.outside == mb.outside
                    && ma.wheel_outside == mb.wheel_outside
                    && ma.secondary_repost == mb.secondary_repost
                    && ma.scope == mb.scope
            }
            _ => false,
        }
        && match (&a.custom_a11y_actions, custom_a11y_actions) {
            (None, None) => true,
            (Some(xa), Some(xb)) => {
                xa.len() == xb.len()
                    && xa
                        .iter()
                        .zip(xb.iter())
                        .all(|(x, y)| x.id == y.id && x.label == y.label)
            }
            _ => false,
        }
        && match (&a.modified_presses, modified_presses) {
            (None, None) => true,
            (Some(ma), Some(mb)) => {
                ma.len() == mb.len() && ma.iter().zip(mb.iter()).all(|(x, y)| x.mods == y.mods)
            }
            _ => false,
        }
        && a.on_paste.as_ref().map(|p| p.rich) == on_paste.as_ref().map(|p| p.rich)
        && a.on_spellcheck.as_ref().map(|(on, _)| *on) == on_spellcheck.as_ref().map(|(on, _)| *on)
        && a.on_far_from_bottom.as_ref().map(|(d, bas, _)| (d, bas))
            == on_far_from_bottom.as_ref().map(|(d, bas, _)| (d, bas))
        && opt_f32_eq(
            a.on_near_top.as_ref().map(|(d, _)| *d),
            on_near_top.as_ref().map(|(d, _)| *d),
        )
        && a.virtual_document_copy.as_ref().map(|v| v.revision)
            == virtual_document_copy.as_ref().map(|v| v.revision)
        && match (&a.drawn_rect, drawn_rect) {
            (None, None) => true,
            (Some(la), Some(lb)) => Arc::ptr_eq(&la.source, &lb.source),
            _ => false,
        }
        && match (&a.drawn_layout_width, drawn_layout_width) {
            (None, None) => true,
            (Some(la), Some(lb)) => Arc::ptr_eq(&la.source, &lb.source),
            _ => false,
        }
        && match (&a.reveal_caret, reveal_caret) {
            (None, None) => true,
            (Some(la), Some(lb)) => Arc::ptr_eq(&la.source, &lb.source),
            _ => false,
        }
        && a.gestures.as_ref().map(|g| &g.buttons) == gestures.as_ref().map(|g| &g.buttons)
        && a.app_drag.as_ref().map(|d| &d.preview) == app_drag.as_ref().map(|d| &d.preview)
        && match (&a.long_press, long_press) {
            (Some(la), Some(lb)) => {
                la.delay.map(f64::to_bits) == lb.delay.map(f64::to_bits)
                    && la.pointer_kinds == lb.pointer_kinds
            }
            _ => true,
        }
        && match (&a.app_drop, app_drop) {
            (None, None) => true,
            (Some(da), Some(db)) => da.drops.same_shape(&db.drops),
            _ => false,
        };
    if !same_options {
        return Some(diff(path, "handler options", None));
    }
    let same_presence = a.on_a11y_action.is_some() == on_a11y_action.is_some()
        && a.on_magic_tap.is_some() == on_magic_tap.is_some()
        && a.on_window_focus.is_some() == on_window_focus.is_some()
        && a.on_spellcheck_languages.is_some() == on_spellcheck_languages.is_some()
        && a.on_back_gesture.is_some() == on_back_gesture.is_some()
        && a.key_layer.is_some() == key_layer.is_some()
        && a.key_layer_up.is_some() == key_layer_up.is_some()
        && a.menu_bar_key.is_some() == menu_bar_key.is_some()
        && a.menu_shortcut.is_some() == menu_shortcut.is_some()
        && a.menu_shortcut_fallback.is_some() == menu_shortcut_fallback.is_some()
        && a.on_any_press.is_some() == on_any_press.is_some()
        && a.pointer_lock.is_some() == pointer_lock.is_some()
        && a.on_drag.is_some() == on_drag.is_some()
        && a.drag_out.is_some() == drag_out.is_some()
        && a.edge_drags.is_some() == edge_drags.is_some()
        && a.long_press.is_some() == long_press.is_some()
        && a.system_context_menu.is_some() == system_context_menu.is_some()
        && a.selection_menu.is_some() == selection_menu.is_some()
        && a.keymap.is_some() == keymap.is_some()
        && a.on_drag_start.is_some() == on_drag_start.is_some()
        && a.on_drag_end.is_some() == on_drag_end.is_some()
        && a.drop.is_some() == drop.is_some()
        && a.on_at_bottom.is_some() == on_at_bottom.is_some()
        && a.on_scroll_snap.is_some() == on_scroll_snap.is_some()
        && a.on_growth_settled.is_some() == on_growth_settled.is_some()
        && a.on_anim_complete.is_some() == on_anim_complete.is_some()
        && a.on_visible_rows.is_some() == on_visible_rows.is_some()
        && a.on_fully_visible_rows.is_some() == on_fully_visible_rows.is_some()
        && a.on_visible_rows_detail.is_some() == on_visible_rows_detail.is_some()
        && a.on_screen_layout.is_some() == on_screen_layout.is_some()
        && a.on_drawn_layout.is_some() == on_drawn_layout.is_some()
        && a.on_intersection.is_some() == on_intersection.is_some()
        && a.on_mount.is_some() == on_mount.is_some()
        && a.on_unmount.is_some() == on_unmount.is_some()
        && a.on_scroll_offset.is_some() == on_scroll_offset.is_some()
        && a.on_scroll_offset_tx.is_some() == on_scroll_offset_tx.is_some()
        && a.selection_copy.is_some() == selection_copy.is_some()
        && a.selection_copy_html.is_some() == selection_copy_html.is_some()
        && a.on_selection_change.is_some() == on_selection_change.is_some();
    if !same_presence {
        return Some(diff(path, "handler presence", None));
    }
    None
}
