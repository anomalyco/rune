//! Paint-epoch equality for focus specs and the handler table: closures match by presence.

use super::*;

#[doc(hidden)] pub fn same_focus(
    a: &crate::cold::Cold<crate::el::FocusSpec>,
    b: &crate::cold::Cold<crate::el::FocusSpec>,
) -> bool {
    if crate::cold::Cold::ptr_eq(a, b) {
        return true;
    }
    let crate::el::FocusSpec {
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
    } = &**b;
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
        && opt_f32_bits(a.ring_radius, *ring_radius)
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

fn same_modal(a: &Option<crate::el::ModalSpec>, b: &Option<crate::el::ModalSpec>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => {
            let crate::el::ModalSpec {
                dismiss,
                outside,
                escape,
                wheel_outside,
                wheel_through,
                primary_repost,
                secondary_repost,
                scope,
                accessories,
            } = y;
            x.dismiss.is_some() == dismiss.is_some()
                && x.outside == *outside
                && x.escape == *escape
                && x.wheel_outside == *wheel_outside
                && x.wheel_through == *wheel_through
                && x.primary_repost == *primary_repost
                && x.secondary_repost == *secondary_repost
                && x.scope == *scope
                && x.accessories == *accessories
        }
        _ => false,
    }
}

fn same_gestures(
    a: &Option<Box<crate::input::canvas_input::CanvasInput>>,
    b: &Option<Box<crate::input::canvas_input::CanvasInput>>,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => {
            let crate::input::canvas_input::CanvasInput {
                wheel,
                magnify,
                rotate,
                smart_magnify,
                button,
                touch,
                gesture_arena,
                buttons,
            } = &**y;
            x.buttons == *buttons
                && x.wheel.is_some() == wheel.is_some()
                && x.magnify.is_some() == magnify.is_some()
                && x.rotate.is_some() == rotate.is_some()
                && x.smart_magnify.is_some() == smart_magnify.is_some()
                && x.button.is_some() == button.is_some()
                && x.touch.is_some() == touch.is_some()
                && x.gesture_arena.is_some() == gesture_arena.is_some()
        }
        _ => false,
    }
}

fn same_drop(a: &Option<Box<crate::el::DropSpec>>, b: &Option<Box<crate::el::DropSpec>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => {
            let crate::el::DropSpec {
                on_drop,
                on_drop_handles,
                on_drop_text,
                on_drop_offer,
                preview_uri_list_bytes,
                accepts,
                accepts_drag,
                feedback,
                on_hover,
                on_reject,
                on_reject_handles,
                on_reject_hover,
                on_move,
                on_hover_within,
                on_move_within,
            } = &**y;
            x.on_drop.is_some() == on_drop.is_some()
                && x.on_drop_handles.is_some() == on_drop_handles.is_some()
                && x.on_drop_text.is_some() == on_drop_text.is_some()
                && x.on_drop_offer.is_some() == on_drop_offer.is_some()
                && x.preview_uri_list_bytes == *preview_uri_list_bytes
                && x.accepts.is_some() == accepts.is_some()
                && x.accepts_drag.is_some() == accepts_drag.is_some()
                && x.feedback.is_some() == feedback.is_some()
                && x.on_hover.is_some() == on_hover.is_some()
                && x.on_reject.is_some() == on_reject.is_some()
                && x.on_reject_handles.is_some() == on_reject_handles.is_some()
                && x.on_reject_hover.is_some() == on_reject_hover.is_some()
                && x.on_move.is_some() == on_move.is_some()
                && x.on_hover_within.is_some() == on_hover_within.is_some()
                && x.on_move_within.is_some() == on_move_within.is_some()
        }
        _ => false,
    }
}

fn same_app_drag(
    a: &Option<Box<crate::app_drag::AppDragSourceSpec>>,
    b: &Option<Box<crate::app_drag::AppDragSourceSpec>>,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => {
            let crate::app_drag::AppDragSourceSpec {
                payload,
                preview,
                preview_el,
                on_start,
                on_end,
            } = &**y;
            x.payload.is_some() == payload.is_some()
                && x.preview == *preview
                && x.preview_el.is_some() == preview_el.is_some()
                && x.on_start.is_some() == on_start.is_some()
                && x.on_end.is_some() == on_end.is_some()
        }
        _ => false,
    }
}

fn same_app_drop(
    a: &Option<Box<crate::app_drag::AppDropSpec>>,
    b: &Option<Box<crate::app_drag::AppDropSpec>>,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => {
            let crate::app_drag::AppDropSpec {
                accepts,
                on_hover,
                drops,
            } = &**y;
            x.accepts.is_some() == accepts.is_some()
                && x.on_hover.is_some() == on_hover.is_some()
                && x.drops.same_shape(drops)
        }
        _ => false,
    }
}

#[doc(hidden)] pub fn same_handlers(
    a: &crate::cold::Cold<crate::el::Handlers>,
    b: &crate::cold::Cold<crate::el::Handlers>,
) -> bool {
    if crate::cold::Cold::ptr_eq(a, b) {
        return true;
    }
    let crate::el::Handlers {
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
    } = &**b;
    // Paint inspects which handlers exist and the non-closure settings beside them, never calling
    // handler closures, so closures match by presence.
    a.on_press.is_some() == on_press.is_some()
        && a.on_secondary_press.is_some() == on_secondary_press.is_some()
        && a.on_hover.is_some() == on_hover.is_some()
        && a.on_hover_change.is_some() == on_hover_change.is_some()
        && [a.press_scale[0].to_bits(), a.press_scale[1].to_bits()]
            == [press_scale[0].to_bits(), press_scale[1].to_bits()]
        && a.press_offset == *press_offset
        && a.cursor == *cursor
        && a.no_disabled_cursor == *no_disabled_cursor
        && a.press_on_down == *press_on_down
        && (crate::cold::Cold::ptr_eq(&a.mid, mid) || same_handlers_mid(&a.mid, mid))
}

fn same_handlers_mid(a: &crate::el::HandlersMid, b: &crate::el::HandlersMid) -> bool {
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
    a.on_double_press.is_some() == on_double_press.is_some()
        && a.on_middle_press.is_some() == on_middle_press.is_some()
        && a.on_focus_change.is_some() == on_focus_change.is_some()
        && a.on_focus_within_change.is_some() == on_focus_within_change.is_some()
        && a.on_pressing_change.is_some() == on_pressing_change.is_some()
        && a.on_pointer_move.is_some() == on_pointer_move.is_some()
        && a.on_escape.is_some() == on_escape.is_some()
        && a.on_layout.is_some() == on_layout.is_some()
        && a.on_visible.is_some() == on_visible.is_some()
        && a.hover_delay == *hover_delay
        && a.hover_tracks_bounds == *hover_tracks_bounds
        && a.wheel_passes_below == *wheel_passes_below
        && a.on_layout_exact == *on_layout_exact
        && (crate::cold::Cold::ptr_eq(&a.rare, rare) || same_handlers_rare(&a.rare, rare))
}

fn same_handlers_rare(a: &crate::el::HandlersRare, b: &crate::el::HandlersRare) -> bool {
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
        #[cfg(debug_assertions)]
            sites: _,
    } = b;
    a.on_a11y_action.is_some() == on_a11y_action.is_some()
        && a.on_a11y_text_action.is_some() == on_a11y_text_action.is_some()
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
        && a.on_magic_tap.is_some() == on_magic_tap.is_some()
        && a.on_paste.as_ref().map(|p| p.rich) == on_paste.as_ref().map(|p| p.rich)
        && a.on_window_focus.is_some() == on_window_focus.is_some()
        && a.on_spellcheck.as_ref().map(|(on, _)| *on) == on_spellcheck.as_ref().map(|(on, _)| *on)
        && a.on_spellcheck_languages.is_some() == on_spellcheck_languages.is_some()
        && same_modal(&a.modal, modal)
        && a.on_back_gesture.is_some() == on_back_gesture.is_some()
        && a.key_layer.is_some() == key_layer.is_some()
        && a.key_layer_up.is_some() == key_layer_up.is_some()
        && a.menu_bar_key.is_some() == menu_bar_key.is_some()
        && a.menu_shortcut.is_some() == menu_shortcut.is_some()
        && a.menu_shortcut_fallback.is_some() == menu_shortcut_fallback.is_some()
        && match (&a.modified_presses, modified_presses) {
            (None, None) => true,
            (Some(ma), Some(mb)) => {
                ma.len() == mb.len() && ma.iter().zip(mb.iter()).all(|(x, y)| x.mods == y.mods)
            }
            _ => false,
        }
        && a.on_any_press.is_some() == on_any_press.is_some()
        && a.on_press_within.is_some() == on_press_within.is_some()
        && a.on_layout_bounds.is_some() == on_layout_bounds.is_some()
        && a.keeps_press_from_within == *keeps_press_from_within
        && a.secondary_repost == *secondary_repost
        && a.pointer_lock.is_some() == pointer_lock.is_some()
        && same_gestures(&a.gestures, gestures)
        && a.on_drag.is_some() == on_drag.is_some()
        && a.drag_out.is_some() == drag_out.is_some()
        && opt_f32_bits(a.drag_threshold, *drag_threshold)
        && opt_f32_bits(a.click_slop, *click_slop)
        && a.hit_slop.map(f32::to_bits) == hit_slop.map(f32::to_bits)
        && a.touch_at_once == *touch_at_once
        && a.touch_drag_axis == *touch_drag_axis
        && a.claims_drag_axis == *claims_drag_axis
        && opt_f32_bits(a.claims_drag_axis_ratio, *claims_drag_axis_ratio)
        && match (&a.edge_drags, edge_drags) {
            (None, None) => true,
            (Some(ea), Some(eb)) => ea.0.iter().zip(eb.0.iter()).all(|(x, y)| {
                opt_f32_bits(x.as_ref().map(|(w, _)| *w), y.as_ref().map(|(w, _)| *w))
            }),
            _ => false,
        }
        && match (&a.long_press, long_press) {
            (None, None) => true,
            (Some(la), Some(lb)) => la.same_shape(lb),
            _ => false,
        }
        && a.system_context_menu.is_some() == system_context_menu.is_some()
        && a.selection_menu.is_some() == selection_menu.is_some()
        && match (&a.keymap, keymap) {
            (None, None) => true,
            (Some(ka), Some(kb)) => ka.same_shape(kb),
            _ => false,
        }
        && a.control_click_presses == *control_click_presses
        && a.on_drag_start.is_some() == on_drag_start.is_some()
        && a.on_drag_action.is_some() == on_drag_action.is_some()
        && a.on_drag_end.is_some() == on_drag_end.is_some()
        && same_drop(&a.drop, drop)
        && same_app_drag(&a.app_drag, app_drag)
        && same_app_drop(&a.app_drop, app_drop)
        && a.on_at_bottom.is_some() == on_at_bottom.is_some()
        && a.on_scroll_snap.is_some() == on_scroll_snap.is_some()
        && a.on_growth_settled.is_some() == on_growth_settled.is_some()
        && a.on_anim_complete.is_some() == on_anim_complete.is_some()
        && a.on_sequence_end.is_some() == on_sequence_end.is_some()
        && match (&a.on_far_from_bottom, on_far_from_bottom) {
            (None, None) => true,
            (Some((da, ba, _)), Some((db, bb, _))) => da.to_bits() == db.to_bits() && ba == bb,
            _ => false,
        }
        && match (&a.on_near_top, on_near_top) {
            (None, None) => true,
            (Some((da, _)), Some((db, _))) => da.to_bits() == db.to_bits(),
            _ => false,
        }
        && a.on_visible_rows.is_some() == on_visible_rows.is_some()
        && a.on_fully_visible_rows.is_some() == on_fully_visible_rows.is_some()
        && a.on_visible_rows_detail.is_some() == on_visible_rows_detail.is_some()
        && a.on_screen_layout.is_some() == on_screen_layout.is_some()
        && a.on_drawn_layout.is_some() == on_drawn_layout.is_some()
        && match (&a.on_intersection, on_intersection) {
            (None, None) => true,
            (Some(ia), Some(ib)) => ia.same_spec(ib),
            _ => false,
        }
        && a.on_mount.is_some() == on_mount.is_some()
        && a.on_unmount.is_some() == on_unmount.is_some()
        && match (&a.drawn_rect, drawn_rect) {
            (None, None) => true,
            (Some(la), Some(lb)) => std::sync::Arc::ptr_eq(&la.source, &lb.source),
            _ => false,
        }
        && match (&a.drawn_layout_width, drawn_layout_width) {
            (None, None) => true,
            (Some(la), Some(lb)) => std::sync::Arc::ptr_eq(&la.source, &lb.source),
            _ => false,
        }
        && match (&a.reveal_caret, reveal_caret) {
            (None, None) => true,
            (Some(la), Some(lb)) => std::sync::Arc::ptr_eq(&la.source, &lb.source),
            _ => false,
        }
        && a.on_scroll_offset.is_some() == on_scroll_offset.is_some()
        && a.on_scroll_offset_tx.is_some() == on_scroll_offset_tx.is_some()
        && a.on_scroll_end.is_some() == on_scroll_end.is_some()
        && a.on_scroll_end_tx.is_some() == on_scroll_end_tx.is_some()
        && a.selection_copy.is_some() == selection_copy.is_some()
        && a.selection_copy_html.is_some() == selection_copy_html.is_some()
        && a.selection_drag_image.is_some() == selection_drag_image.is_some()
        && a.virtual_document_copy.as_ref().map(|v| v.revision)
            == virtual_document_copy.as_ref().map(|v| v.revision)
        && a.on_selection_change.is_some() == on_selection_change.is_some()
        && a.local_only == *local_only
}
