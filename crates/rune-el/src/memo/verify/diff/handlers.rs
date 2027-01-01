//! Focus, input, cold-slot, and handler comparisons for debug `memo` stale-capture checks.

use std::sync::Arc;

use crate::el::{FocusSpec, Handlers, InputSpec};

use super::{MemoDiff, diff, field_dbg, field_opt_changed, field_opt_dbg, opt_f32_eq, snippet};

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
        tab_always, claims_menu_keys,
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
        && a.tab_always == *tab_always && a.claims_menu_keys == *claims_menu_keys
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
        || ia.decorations_with_preedit != ib.decorations_with_preedit
        || ia.decoration_strikes != ib.decoration_strikes
        || ia.decoration_double_strikes != ib.decoration_double_strikes
        || ia.decoration_double_underlines != ib.decoration_double_underlines
        || ia.decoration_overlines != ib.decoration_overlines
        || ia.decoration_lines != ib.decoration_lines
        || ia.decoration_span_boxes != ib.decoration_span_boxes
        || ia.highlights != ib.highlights
        || ia.line_fills != ib.line_fills
        || ia.line_widgets != ib.line_widgets
        || ia.line_layouts != ib.line_layouts
        || ia.no_wrap_ranges != ib.no_wrap_ranges
        || ia.span_styles != ib.span_styles
        || ia.rich_style != ib.rich_style
        || ia.code_block_style != ib.code_block_style
        || ia.inline_code_box != ib.inline_code_box
        || ia.field_menu_disabled != ib.field_menu_disabled
        || ia.spellcheck != ib.spellcheck
        || ia.spellcheck_skip != ib.spellcheck_skip
        || ia.reveal_caret_on_focus != ib.reveal_caret_on_focus
        || ia.select_all_on_focus != ib.select_all_on_focus
        || ia.drag_selection != ib.drag_selection
        || ia.accepts_text_drop != ib.accepts_text_drop
        || ia.indent_with_tab != ib.indent_with_tab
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
        || ia.private_input != ib.private_input
        || ia.writing_tools != ib.writing_tools
        || ia.adaptive_glyph.is_some() != ib.adaptive_glyph.is_some()
    {
        return Some(diff(path, "input", None));
    }
    None
}

#[doc(hidden)] pub fn diff_handlers(
    a: &Handlers,
    b: &Handlers,
    secure: bool,
    path: &str,
) -> Option<MemoDiff> {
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
    let hot_diff = (|| -> Option<String> {
        cmp_eq!(a.no_disabled_cursor, no_disabled_cursor, "no_disabled_cursor");
        if [a.press_scale[0].to_bits(), a.press_scale[1].to_bits()]
            != [press_scale[0].to_bits(), press_scale[1].to_bits()]
        {
            return Some(field_dbg("press_scale", &a.press_scale, press_scale));
        }
        cmp_opt_eq!(a.press_offset, press_offset, "press_offset");
        cmp_eq!(a.press_on_down, press_on_down, "press_on_down");
        None
    })();
    if let Some(detail) = hot_diff {
        return Some(diff(path, "handler options", Some(detail)));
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
    diff_handlers_mid(&a.mid, mid, secure, path)
}

fn diff_handlers_mid(
    a: &crate::el::HandlersMid,
    b: &crate::el::HandlersMid,
    secure: bool,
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
    let mid_diff = (|| -> Option<String> {
        cmp_eq!(a.hover_delay, hover_delay, "hover_delay");
        cmp_eq!(a.hover_tracks_bounds, hover_tracks_bounds, "hover_tracks_bounds");
        cmp_eq!(a.wheel_passes_below, wheel_passes_below, "wheel_passes_below");
        cmp_eq!(a.on_layout_exact, on_layout_exact, "on_layout_exact");
        None
    })();
    if let Some(detail) = mid_diff {
        return Some(diff(path, "handler options", Some(detail)));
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
    diff_handlers_rare(&a.rare, rare, secure, path)
}

fn diff_handlers_rare(
    a: &crate::el::HandlersRare,
    b: &crate::el::HandlersRare,
    secure: bool,
    path: &str,
) -> Option<MemoDiff> {
    let crate::el::HandlersRare {
        on_a11y_action,
        on_a11y_text_action,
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
        on_press_within,
        on_layout_bounds,
        keeps_press_from_within,
        secondary_repost,
        pointer_lock,
        gestures,
        on_drag,
        drag_out,
        drag_threshold,
        click_slop,
        hit_slop,
        touch_at_once,
        touch_drag_axis,
        claims_drag_axis,
        claims_drag_axis_ratio,
        edge_drags,
        long_press,
        system_context_menu,
        selection_menu,
        keymap,
        control_click_presses,
        on_drag_start,
        on_drag_action,
        on_drag_end,
        drop,
        app_drag,
        app_drop,
        on_at_bottom,
        on_scroll_snap,
        on_growth_settled,
        on_anim_complete,
        on_sequence_end,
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
        on_scroll_end,
        on_scroll_end_tx,
        selection_copy,
        selection_copy_html,
        selection_drag_image,
        virtual_document_copy,
        on_selection_change,
        local_only,
        sites: _,
    } = b;
    let rare_diff = (|| -> Option<String> {
        cmp_opt_eq!(a.local_only, local_only, "local_only");
        cmp_eq!(a.secondary_repost, secondary_repost, "secondary_repost");
        cmp_eq!(a.keeps_press_from_within, keeps_press_from_within, "keeps_press_from_within");
        cmp_opt_eq!(a.drag_threshold, drag_threshold, "drag_threshold");
        cmp_opt_f32!(a.click_slop, click_slop, "click_slop");
        cmp_eq!(a.hit_slop, hit_slop, "hit_slop");
        cmp_eq!(a.touch_at_once, touch_at_once, "touch_at_once");
        cmp_opt_eq!(a.touch_drag_axis, touch_drag_axis, "touch_drag_axis");
        cmp_opt_eq!(a.claims_drag_axis, claims_drag_axis, "claims_drag_axis");
        cmp_opt_f32!(a.claims_drag_axis_ratio, claims_drag_axis_ratio, "claims_drag_axis_ratio");
        cmp_eq!(a.control_click_presses, control_click_presses, "control_click_presses");
        match (&a.modal, modal) {
            (None, None) => {}
            (Some(ma), Some(mb)) => {
                if ma.dismiss.is_some() != mb.dismiss.is_some() {
                    return Some(field_opt_changed(
                        "modal.dismiss",
                        ma.dismiss.is_some(),
                        mb.dismiss.is_some(),
                    ));
                }
                cmp_eq!(ma.outside, &mb.outside, "modal.outside");
                cmp_eq!(ma.wheel_outside, &mb.wheel_outside, "modal.wheel_outside");
                cmp_eq!(ma.wheel_through, &mb.wheel_through, "modal.wheel_through");
                cmp_eq!(ma.primary_repost, &mb.primary_repost, "modal.primary_repost");
                cmp_opt_eq!(ma.secondary_repost, &mb.secondary_repost, "modal.secondary_repost");
                cmp_opt_str!(ma.scope, &mb.scope, "modal.scope", secure);
                if ma.accessories != mb.accessories {
                    return Some(if secure {
                        "modal.accessories changed".to_owned()
                    } else {
                        format!("modal.accessories {:?} -> {:?}", ma.accessories, mb.accessories)
                    });
                }
            }
            _ => return Some(field_opt_changed("modal", a.modal.is_some(), modal.is_some())),
        }
        match (&a.custom_a11y_actions, custom_a11y_actions) {
            (None, None) => {}
            (Some(xa), Some(xb)) => {
                if xa.len() != xb.len() {
                    return Some(format!(
                        "custom_a11y_actions {} -> {} entries",
                        xa.len(),
                        xb.len()
                    ));
                }
                for (i, (x, y)) in xa.iter().zip(xb.iter()).enumerate() {
                    if x.id != y.id {
                        return Some(if secure {
                            format!("custom_a11y_actions[{i}].id [redacted] -> [redacted]")
                        } else {
                            format!(
                                "custom_a11y_actions[{i}].id {} -> {}",
                                snippet(&x.id),
                                snippet(&y.id)
                            )
                        });
                    }
                    if x.label != y.label {
                        return Some(if secure {
                            format!("custom_a11y_actions[{i}].label [redacted] -> [redacted]")
                        } else {
                            format!(
                                "custom_a11y_actions[{i}].label {} -> {}",
                                snippet(&x.label),
                                snippet(&y.label)
                            )
                        });
                    }
                }
            }
            _ => {
                return Some(field_opt_changed(
                    "custom_a11y_actions",
                    a.custom_a11y_actions.is_some(),
                    custom_a11y_actions.is_some(),
                ));
            }
        }
        match (&a.modified_presses, modified_presses) {
            (None, None) => {}
            (Some(ma), Some(mb)) => {
                if ma.len() != mb.len() {
                    return Some(format!("modified_presses {} -> {} entries", ma.len(), mb.len()));
                }
                for (i, (x, y)) in ma.iter().zip(mb.iter()).enumerate() {
                    if x.mods != y.mods {
                        return Some(field_dbg(
                            &format!("modified_presses[{i}].mods"),
                            &x.mods,
                            &y.mods,
                        ));
                    }
                }
            }
            _ => {
                return Some(field_opt_changed(
                    "modified_presses",
                    a.modified_presses.is_some(),
                    modified_presses.is_some(),
                ));
            }
        }
        let (pa, pb) = (a.on_paste.as_ref().map(|p| p.rich), on_paste.as_ref().map(|p| p.rich));
        cmp_opt_eq!(pa, &pb, "on_paste.rich");
        let (sa, sb) = (
            a.on_spellcheck.as_ref().map(|(on, _)| *on),
            on_spellcheck.as_ref().map(|(on, _)| *on),
        );
        cmp_opt_eq!(sa, &sb, "on_spellcheck");
        let (fa, fb) = (
            a.on_far_from_bottom.as_ref().map(|(d, bas, _)| (d, bas)),
            on_far_from_bottom.as_ref().map(|(d, bas, _)| (d, bas)),
        );
        cmp_opt_eq!(fa, &fb, "on_far_from_bottom", secure);
        let (na, nb) = (
            a.on_near_top.as_ref().map(|(d, _)| *d),
            on_near_top.as_ref().map(|(d, _)| *d),
        );
        cmp_opt_f32!(na, &nb, "on_near_top");
        let (va, vb) = (
            a.virtual_document_copy.as_ref().map(|v| v.revision),
            virtual_document_copy.as_ref().map(|v| v.revision),
        );
        cmp_opt_eq!(va, &vb, "virtual_document_copy.revision");
        let same_drawn = match (&a.drawn_rect, drawn_rect) {
            (None, None) => true,
            (Some(la), Some(lb)) => Arc::ptr_eq(&la.source, &lb.source),
            _ => false,
        };
        if !same_drawn {
            return Some(field_opt_changed(
                "drawn_rect",
                a.drawn_rect.is_some(),
                drawn_rect.is_some(),
            ));
        }
        let same_width = match (&a.drawn_layout_width, drawn_layout_width) {
            (None, None) => true,
            (Some(la), Some(lb)) => Arc::ptr_eq(&la.source, &lb.source),
            _ => false,
        };
        if !same_width {
            return Some(field_opt_changed(
                "drawn_layout_width",
                a.drawn_layout_width.is_some(),
                drawn_layout_width.is_some(),
            ));
        }
        let same_caret = match (&a.reveal_caret, reveal_caret) {
            (None, None) => true,
            (Some(la), Some(lb)) => Arc::ptr_eq(&la.source, &lb.source),
            _ => false,
        };
        if !same_caret {
            return Some(field_opt_changed(
                "reveal_caret",
                a.reveal_caret.is_some(),
                reveal_caret.is_some(),
            ));
        }
        if a.gestures.as_ref().map(|g| &g.buttons) != gestures.as_ref().map(|g| &g.buttons) {
            return Some(field_opt_changed(
                "gestures.buttons",
                a.gestures.is_some(),
                gestures.is_some(),
            ));
        }
        if a.app_drag.as_ref().map(|d| &d.preview) != app_drag.as_ref().map(|d| &d.preview) {
            return Some(field_opt_changed(
                "app_drag.preview",
                a.app_drag.is_some(),
                app_drag.is_some(),
            ));
        }
        if let (Some(la), Some(lb)) = (&a.long_press, long_press) {
            if la.delay.map(f64::to_bits) != lb.delay.map(f64::to_bits) {
                return Some(field_opt_dbg("long_press.delay", &la.delay, &lb.delay));
            }
            cmp_eq!(la.pointer_kinds, &lb.pointer_kinds, "long_press.pointer_kinds");
        }
        let same_drop = match (&a.app_drop, app_drop) {
            (None, None) => true,
            (Some(da), Some(db)) => da.drops.same_shape(&db.drops),
            _ => false,
        };
        if !same_drop {
            return Some(field_opt_changed("app_drop", a.app_drop.is_some(), app_drop.is_some()));
        }
        None
    })();
    if let Some(detail) = rare_diff {
        return Some(diff(path, "handler options", Some(detail)));
    }
    let same_presence = a.on_a11y_action.is_some() == on_a11y_action.is_some()
        && a.on_a11y_text_action.is_some() == on_a11y_text_action.is_some()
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
        && a.on_press_within.is_some() == on_press_within.is_some()
        && a.on_layout_bounds.is_some() == on_layout_bounds.is_some()
        && a.pointer_lock.is_some() == pointer_lock.is_some()
        && a.on_drag.is_some() == on_drag.is_some()
        && a.drag_out.is_some() == drag_out.is_some()
        && a.edge_drags.is_some() == edge_drags.is_some()
        && a.long_press.is_some() == long_press.is_some()
        && a.system_context_menu.is_some() == system_context_menu.is_some()
        && a.selection_menu.is_some() == selection_menu.is_some()
        && a.keymap.is_some() == keymap.is_some()
        && a.on_drag_start.is_some() == on_drag_start.is_some()
        && a.on_drag_action.is_some() == on_drag_action.is_some()
        && a.on_drag_end.is_some() == on_drag_end.is_some()
        && a.drop.is_some() == drop.is_some()
        && a.on_at_bottom.is_some() == on_at_bottom.is_some()
        && a.on_scroll_snap.is_some() == on_scroll_snap.is_some()
        && a.on_growth_settled.is_some() == on_growth_settled.is_some()
        && a.on_anim_complete.is_some() == on_anim_complete.is_some()
        && a.on_sequence_end.is_some() == on_sequence_end.is_some()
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
        && a.on_scroll_end.is_some() == on_scroll_end.is_some()
        && a.on_scroll_end_tx.is_some() == on_scroll_end_tx.is_some()
        && a.selection_copy.is_some() == selection_copy.is_some()
        && a.selection_copy_html.is_some() == selection_copy_html.is_some()
        && a.selection_drag_image.is_some() == selection_drag_image.is_some()
        && a.on_selection_change.is_some() == on_selection_change.is_some();
    if !same_presence {
        return Some(diff(path, "handler presence", None));
    }
    None
}
