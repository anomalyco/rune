//! Exhaustive `Handlers` and `HandlersRare` identity comparisons for `memo` subtree reuse.

use std::rc::Rc;

use super::{opt_rc_eq, same_app_drag, same_app_drop, same_drop, same_gestures};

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
    opt_rc_eq(&a.on_press, on_press)
        && opt_rc_eq(&a.on_secondary_press, on_secondary_press)
        && opt_rc_eq(&a.on_hover, on_hover)
        && opt_rc_eq(&a.on_hover_change, on_hover_change)
        && a.press_scale == *press_scale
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
    opt_rc_eq(&a.on_double_press, on_double_press)
        && opt_rc_eq(&a.on_middle_press, on_middle_press)
        && opt_rc_eq(&a.on_focus_change, on_focus_change)
        && opt_rc_eq(&a.on_focus_within_change, on_focus_within_change)
        && opt_rc_eq(&a.on_pressing_change, on_pressing_change)
        && opt_rc_eq(&a.on_pointer_move, on_pointer_move)
        && opt_rc_eq(&a.on_escape, on_escape)
        && opt_rc_eq(&a.on_layout, on_layout)
        && opt_rc_eq(&a.on_visible, on_visible)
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
    a.modal.is_none()
        && modal.is_none()
        && opt_rc_eq(&a.on_back_gesture, on_back_gesture)
        && opt_rc_eq(&a.key_layer, key_layer)
        && opt_rc_eq(&a.key_layer_up, key_layer_up)
        && opt_rc_eq(&a.menu_bar_key, menu_bar_key)
        && opt_rc_eq(&a.menu_shortcut, menu_shortcut)
        && opt_rc_eq(&a.menu_shortcut_fallback, menu_shortcut_fallback)
        && opt_rc_eq(&a.on_a11y_action, on_a11y_action)
        && opt_rc_eq(&a.on_a11y_text_action, on_a11y_text_action)
        && opt_rc_eq(&a.on_magic_tap, on_magic_tap)
        && match (&a.custom_a11y_actions, custom_a11y_actions) {
            (None, None) => true,
            (Some(xa), Some(xb)) => {
                xa.len() == xb.len()
                    && xa.iter().zip(xb.iter()).all(|(x, y)| {
                        x.id == y.id && x.label == y.label && Rc::ptr_eq(&x.handler, &y.handler)
                    })
            }
            _ => false,
        }
        && match (&a.on_paste, on_paste) {
            (None, None) => true,
            (Some(pa), Some(pb)) => pa.rich == pb.rich && Rc::ptr_eq(&pa.call, &pb.call),
            _ => false,
        }
        && opt_rc_eq(&a.on_window_focus, on_window_focus)
        && match (&a.on_spellcheck, on_spellcheck) {
            (None, None) => true,
            (Some((on_a, fa)), Some((on_b, fb))) => on_a == on_b && Rc::ptr_eq(fa, fb),
            _ => false,
        }
        && opt_rc_eq(&a.on_spellcheck_languages, on_spellcheck_languages)
        && match (&a.modified_presses, modified_presses) {
            (None, None) => true,
            (Some(ma), Some(mb)) => {
                ma.len() == mb.len()
                    && ma
                        .iter()
                        .zip(mb.iter())
                        .all(|(x, y)| x.mods == y.mods && Rc::ptr_eq(&x.handler, &y.handler))
            }
            _ => false,
        }
        && opt_rc_eq(&a.on_any_press, on_any_press)
        && opt_rc_eq(&a.on_press_within, on_press_within)
        && opt_rc_eq(&a.on_layout_bounds, on_layout_bounds)
        && a.keeps_press_from_within == *keeps_press_from_within
        && a.secondary_repost == *secondary_repost
        && opt_rc_eq(&a.pointer_lock, pointer_lock)
        && same_gestures(&a.gestures, gestures)
        && opt_rc_eq(&a.on_drag, on_drag)
        && opt_rc_eq(&a.drag_out, drag_out)
        && a.drag_threshold == *drag_threshold
        && a.click_slop.map(f32::to_bits) == click_slop.map(f32::to_bits)
        && a.hit_slop.map(f32::to_bits) == hit_slop.map(f32::to_bits)
        && a.touch_at_once == *touch_at_once
        && a.touch_drag_axis == *touch_drag_axis
        && a.claims_drag_axis == *claims_drag_axis
        && a.claims_drag_axis_ratio.map(f32::to_bits) == claims_drag_axis_ratio.map(f32::to_bits)
        && match (&a.edge_drags, edge_drags) {
            (None, None) => true,
            (Some(ea), Some(eb)) => ea.same(eb),
            _ => false,
        }
        && match (&a.long_press, long_press) {
            (None, None) => true,
            (Some(la), Some(lb)) => la.same(lb),
            _ => false,
        }
        && match (&a.system_context_menu, system_context_menu) {
            (None, None) => true,
            (Some(sa), Some(sb)) => sa.same(sb),
            _ => false,
        }
        && match (&a.selection_menu, selection_menu) {
            (None, None) => true,
            (Some(sa), Some(sb)) => sa.same(sb),
            _ => false,
        }
        && match (&a.keymap, keymap) {
            (None, None) => true,
            (Some(ka), Some(kb)) => ka.same(kb),
            _ => false,
        }
        && a.control_click_presses == *control_click_presses
        && opt_rc_eq(&a.on_drag_start, on_drag_start)
        && opt_rc_eq(&a.on_drag_action, on_drag_action)
        && opt_rc_eq(&a.on_drag_end, on_drag_end)
        && same_drop(&a.drop, drop)
        && same_app_drag(&a.app_drag, app_drag)
        && same_app_drop(&a.app_drop, app_drop)
        && opt_rc_eq(&a.on_at_bottom, on_at_bottom)
        && opt_rc_eq(&a.on_scroll_snap, on_scroll_snap)
        && opt_rc_eq(&a.on_growth_settled, on_growth_settled)
        && opt_rc_eq(&a.on_anim_complete, on_anim_complete)
        && opt_rc_eq(&a.on_sequence_end, on_sequence_end)
        && match (&a.on_far_from_bottom, on_far_from_bottom) {
            (None, None) => true,
            (Some((da, ba, fa)), Some((db, bb, fb))) => da == db && ba == bb && Rc::ptr_eq(fa, fb),
            _ => false,
        }
        && match (&a.on_near_top, on_near_top) {
            (None, None) => true,
            (Some((da, fa)), Some((db, fb))) => da == db && Rc::ptr_eq(fa, fb),
            _ => false,
        }
        && opt_rc_eq(&a.on_visible_rows, on_visible_rows)
        && opt_rc_eq(&a.on_fully_visible_rows, on_fully_visible_rows)
        && opt_rc_eq(&a.on_visible_rows_detail, on_visible_rows_detail)
        && opt_rc_eq(&a.on_screen_layout, on_screen_layout)
        && opt_rc_eq(&a.on_drawn_layout, on_drawn_layout)
        && match (&a.on_intersection, on_intersection) {
            (None, None) => true,
            (Some(ia), Some(ib)) => ia.same(ib),
            _ => false,
        }
        && opt_rc_eq(&a.on_mount, on_mount)
        && opt_rc_eq(&a.on_unmount, on_unmount)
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
        && opt_rc_eq(&a.on_scroll_offset, on_scroll_offset)
        && opt_rc_eq(&a.on_scroll_offset_tx, on_scroll_offset_tx)
        && opt_rc_eq(&a.on_scroll_end, on_scroll_end)
        && opt_rc_eq(&a.on_scroll_end_tx, on_scroll_end_tx)
        && opt_rc_eq(&a.selection_copy, selection_copy)
        && opt_rc_eq(&a.selection_copy_html, selection_copy_html)
        && opt_rc_eq(&a.selection_drag_image, selection_drag_image)
        && match (&a.virtual_document_copy, virtual_document_copy) {
            (None, None) => true,
            (Some(va), Some(vb)) => va.revision == vb.revision && Rc::ptr_eq(&va.call, &vb.call),
            _ => false,
        }
        && opt_rc_eq(&a.on_selection_change, on_selection_change)
        && a.local_only == *local_only
}
