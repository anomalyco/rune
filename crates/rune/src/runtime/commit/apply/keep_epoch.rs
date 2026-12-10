//! Preserving paint epochs across view rebuilds for nodes that would paint identically.
//!
//! Flattening assigns every newly built `Node` a fresh `epoch`, which makes `PaintKeep` repaint
//! everything outside a reused `memo` on every commit. Comparing each rebuilt node with the
//! previous commit's node of the same `NodeId` and carrying the old `epoch` forward when every
//! field that affects paint or hit-testing matches lets `PaintKeep` copy unchanged chrome without
//! requiring manual `memo` wrappers.

use std::rc::Rc;

use super::*;

#[inline]
fn opt_rc_eq<T: ?Sized>(a: &Option<Rc<T>>, b: &Option<Rc<T>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => Rc::ptr_eq(x, y),
        _ => false,
    }
}

#[inline]
fn opt_rc_addr_eq<T: ?Sized>(a: &Option<Rc<T>>, b: &Option<Rc<T>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => std::ptr::addr_eq(Rc::as_ptr(x), Rc::as_ptr(y)),
        _ => false,
    }
}

#[inline]
fn opt_box_eq<T: PartialEq>(a: &Option<Box<T>>, b: &Option<Box<T>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => **x == **y,
        _ => false,
    }
}

#[inline]
fn opt_f32_bits(a: Option<f32>, b: Option<f32>) -> bool {
    a.map(f32::to_bits) == b.map(f32::to_bits)
}

#[inline]
fn opt_pixels_eq(a: &Option<crate::pixels::Pixels>, b: &Option<crate::pixels::Pixels>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(pa), Some(pb)) => std::sync::Arc::ptr_eq(&pa.source, &pb.source),
        _ => false,
    }
}

fn same_bare_icon(a: &Option<Box<crate::text::BareIcon>>, b: &Option<Box<crate::text::BareIcon>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => {
            let crate::text::BareIcon { size, gap, radius, image, replace, label, help } = y.as_ref();
            x.size.to_bits() == size.to_bits()
                && x.gap.to_bits() == gap.to_bits()
                && x.radius.to_bits() == radius.to_bits()
                && opt_pixels_eq(&x.image, image)
                && x.replace == *replace
                && x.label == *label
                && x.help == *help
        }
        _ => false,
    }
}

fn same_pill(a: &crate::text::PillChip, b: &crate::text::PillChip) -> bool {
    let crate::text::PillChip {
        start, end, icon, icon_anim_rate, icon_playback, image, bg, fg, ring, radius, pad_x, margin_x, bare,
    } = b;
    a.start == *start
        && a.end == *end
        && match (a.icon, *icon) {
            (None, None) => true,
            (Some(ia), Some(ib)) => std::ptr::eq(ia, ib),
            _ => false,
        }
        && a.icon_anim_rate == *icon_anim_rate
        && a.icon_playback == *icon_playback
        && opt_pixels_eq(&a.image, image)
        && a.bg == *bg
        && a.fg == *fg
        && a.ring == *ring
        && opt_f32_bits(a.radius, *radius)
        && opt_f32_bits(a.pad_x, *pad_x)
        && opt_f32_bits(a.margin_x, *margin_x)
        && same_bare_icon(&a.bare, bare)
}

fn same_text_help(a: &crate::el::TextHelp, b: &crate::el::TextHelp) -> bool {
    a.start == b.start
        && a.end == b.end
        && a.text == b.text
        && a.side == b.side
        && a.delay.map(f64::to_bits) == b.delay.map(f64::to_bits)
}

fn same_text_rare(a: &crate::cold::Cold<crate::el::TextRare>, b: &crate::cold::Cold<crate::el::TextRare>) -> bool {
    if crate::cold::Cold::ptr_eq(a, b) {
        return a.live.is_none() && a.advance_in.is_none();
    }
    let crate::el::TextRare {
        source, live, live_reflow,
        #[cfg(debug_assertions)]
        live_source: _,
        positioned, links, helps, on_link, on_link_secondary, on_link_hover, advance_in,
        caret, caret_style, selection_style, uncopied, rings,
        hanging_indent, line_layouts, middle_truncate, strikes, double_strikes,
        double_underlines, overlines, text_decorations, span_boxes, no_wrap_ranges, case_ranges, concealed, replacements,
        source_uncopied, a11y_replacements, source_a11y_replacements,
        span_styles, font_features, line_height_mode, text_columns, inline_boxes, inline_anchors, trailing_last_line, line_widgets,
        highlights, line_fills, blocks, soft_breaks, pills, isolates, pill_colors, rich_style,
        text_stroke, text_shadows, code_block_style, text_gradient,
    } = &**b;
    // LiveText and run-measured cells never preserve epochs across rebuilds.
    opt_box_eq(&a.source, source)
        && a.live.is_none() && live.is_none()
        && a.live_reflow == *live_reflow
        && a.advance_in.is_none() && advance_in.is_none()
        && match (&a.positioned, positioned) {
            (None, None) => true,
            (Some(pa), Some(pb)) => pa.id() == pb.id() && pa.view_box_size() == pb.view_box_size(),
            _ => false,
        }
        && a.links == *links
        && a.helps.len() == helps.len()
        && a.helps.iter().zip(helps).all(|(x, y)| same_text_help(x, y))
        && a.on_link.is_some() == on_link.is_some()
        && a.on_link_secondary.is_some() == on_link_secondary.is_some()
        && a.on_link_hover.is_some() == on_link_hover.is_some()
        && a.caret == *caret
        && a.caret_style.map(crate::CaretStyle::bits) == caret_style.map(crate::CaretStyle::bits)
        && a.selection_style == *selection_style
        && a.uncopied == *uncopied
        && a.rings == *rings
        && a.hanging_indent == *hanging_indent
        && a.line_layouts.len() == line_layouts.len()
        && a.line_layouts.iter().zip(line_layouts).all(|(x, y)| x.hash_bits() == y.hash_bits())
        && a.middle_truncate == *middle_truncate
        && a.strikes == *strikes
        && a.double_strikes == *double_strikes
        && a.double_underlines == *double_underlines
        && a.overlines == *overlines
        && a.text_decorations == *text_decorations
        && a.span_boxes == *span_boxes
        && a.no_wrap_ranges == *no_wrap_ranges
        && a.case_ranges == *case_ranges
        && a.concealed == *concealed
        && a.replacements == *replacements
        && a.source_uncopied == *source_uncopied
        && a.a11y_replacements == *a11y_replacements
        && a.source_a11y_replacements == *source_a11y_replacements
        && a.span_styles == *span_styles
        && a.font_features == *font_features
        && a.line_height_mode == *line_height_mode
        && a.text_columns.hash_bits() == text_columns.hash_bits()
        && a.inline_boxes == *inline_boxes
        && a.inline_anchors == *inline_anchors
        && a.trailing_last_line == *trailing_last_line
        && a.line_widgets == *line_widgets
        && a.highlights == *highlights
        && a.line_fills == *line_fills
        && a.blocks == *blocks
        && a.soft_breaks == *soft_breaks
        && a.pills.len() == pills.len()
        && a.pills.iter().zip(pills).all(|(x, y)| same_pill(x, y))
        && a.isolates == *isolates
        && a.pill_colors == *pill_colors
        && a.rich_style == *rich_style
        && a.text_stroke == *text_stroke
        && a.text_shadows == *text_shadows
        && a.code_block_style == *code_block_style
        && opt_box_eq(&a.text_gradient, text_gradient)
}

fn same_text_cold(a: &crate::cold::Cold<crate::el::TextCold>, b: &crate::cold::Cold<crate::el::TextCold>) -> bool {
    if crate::cold::Cold::ptr_eq(a, b) {
        return a.live.is_none();
    }
    let crate::el::TextCold {
        rare, selection, copy_prefix, span_radius, text_indent, fade_em,
        copy_breaks, align_y, mono_tab_columns, link_cursor, secure_revealed,
    } = &**b;
    a.selection == *selection
        && a.copy_prefix == *copy_prefix
        && a.span_radius.to_bits() == span_radius.to_bits()
        && a.text_indent.to_bits() == text_indent.to_bits()
        && a.fade_em.to_bits() == fade_em.to_bits()
        && a.copy_breaks == *copy_breaks
        && a.align_y == *align_y
        && a.mono_tab_columns == *mono_tab_columns
        && a.link_cursor == *link_cursor
        && a.secure_revealed == *secure_revealed
        && same_text_rare(&a.rare, rare)
}

fn same_text_spec(a: &crate::cold::SharedBox<TextSpec>, b: &crate::cold::SharedBox<TextSpec>) -> bool {
    if crate::cold::SharedBox::ptr_eq(a, b) {
        return a.cold.live.is_none();
    }
    let TextSpec {
        content, spans, style_ref, cold, shape_key, color, shape_scale, reveal, max_lines, flags,
        align, wrap, truncate, truncate_fade, justify, selectable, redacted, exact_lines, by_line,
        reveal_unit,
    } = &**b;
    let _ = style_ref;
    a.flags == *flags
        && a.shape_scale == *shape_scale
        && a.shape_key == *shape_key
        && a.color == *color
        && (TextSpec::style_ptr_eq(a, b) || a.style == b.style)
        && a.max_lines == *max_lines
        && a.reveal.to_bits() == reveal.to_bits()
        && a.reveal_unit == *reveal_unit
        && a.align == *align
        && a.wrap == *wrap
        && a.truncate == *truncate
        && a.truncate_fade == *truncate_fade
        && a.justify == *justify
        && a.selectable == *selectable
        && a.redacted == *redacted
        && a.exact_lines == *exact_lines
        && a.by_line == *by_line
        && a.content == *content
        && a.spans == *spans
        && same_text_cold(&a.cold, cold)
}

fn same_focus(a: &crate::cold::Cold<crate::el::FocusSpec>, b: &crate::cold::Cold<crate::el::FocusSpec>) -> bool {
    if crate::cold::Cold::ptr_eq(a, b) {
        return true;
    }
    let crate::el::FocusSpec {
        physical, focus_lost, enabled, opt_out, disabled, press_focus, autofocus, tab_always, order, group,
        directional, selected, reveal_selected, selected_row, preserve_on_press, ring, ring_radius,
        within, ring_off, flat_within, within_keyboard, ring_for, ring_always, ring_except, default, press_on_return, highlight,
        fill, border, follows, return_to, below, hover_below, wheel_dismiss, set_value, step,
        step_limit, key_up, key, key_preview, caret_browsing, caret_row_stops,
    } = &**b;
    a.physical.is_some() == physical.is_some()
        && a.focus_lost.is_some() == focus_lost.is_some()
        && a.enabled == *enabled
        && a.opt_out == *opt_out
        && a.disabled == *disabled
        && a.press_focus == *press_focus
        && a.autofocus == *autofocus
        && a.tab_always == *tab_always
        && a.order == *order
        && a.group == *group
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
        && a.caret_row_stops == *caret_row_stops
}

fn same_modal(a: &Option<crate::el::ModalSpec>, b: &Option<crate::el::ModalSpec>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => {
            let crate::el::ModalSpec { dismiss, outside, wheel_outside, secondary_repost, scope } = y;
            x.dismiss.is_some() == dismiss.is_some()
                && x.outside == *outside
                && x.wheel_outside == *wheel_outside
                && x.secondary_repost == *secondary_repost
                && x.scope == *scope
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
            let crate::input::canvas_input::CanvasInput { wheel, magnify, rotate, smart_magnify, button, touch, gesture_arena, buttons } = &**y;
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
                on_drop, on_drop_handles, on_drop_text, accepts, accepts_drag, feedback, on_hover,
                on_reject, on_reject_handles, on_reject_hover, on_move, on_hover_within, on_move_within,
            } = &**y;
            x.on_drop.is_some() == on_drop.is_some()
                && x.on_drop_handles.is_some() == on_drop_handles.is_some()
                && x.on_drop_text.is_some() == on_drop_text.is_some()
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
            let crate::app_drag::AppDragSourceSpec { payload, preview, preview_el, on_start, on_end } = &**y;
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
            let crate::app_drag::AppDropSpec { required_type, accepts, on_hover, on_drop } = &**y;
            x.required_type == *required_type
                && x.accepts.is_some() == accepts.is_some()
                && x.on_hover.is_some() == on_hover.is_some()
                && x.on_drop.is_some() == on_drop.is_some()
        }
        _ => false,
    }
}

fn same_handlers(a: &crate::cold::Cold<crate::el::Handlers>, b: &crate::cold::Cold<crate::el::Handlers>) -> bool {
    if crate::cold::Cold::ptr_eq(a, b) {
        return true;
    }
    let crate::el::Handlers {
        on_a11y_action, custom_a11y_actions, on_paste, on_window_focus, on_spellcheck,
        on_spellcheck_languages, modal, on_escape, key_layer, key_layer_up, menu_bar_key, on_press, on_double_press,
        on_secondary_press, on_middle_press, on_any_press, on_hover, on_hover_change, on_focus_change,
        on_focus_within_change, hover_delay, hover_tracks_bounds, wheel_passes_below, on_pointer_move, pointer_lock,
        gestures, on_drag, drag_out, drag_threshold, click_slop, touch_at_once, touch_drag_axis, claims_drag_axis,
        edge_drags, long_press, keymap, press_on_down, control_click_presses, on_drag_start, on_drag_end, drop, app_drag, app_drop, on_at_bottom, on_scroll_snap,
        on_growth_settled, on_anim_complete, on_far_from_bottom, on_visible_rows, on_layout, on_screen_layout,
        on_drawn_layout, on_visible, on_intersection, on_mount, drawn_rect, reveal_caret, on_scroll_offset, selection_copy,
        selection_copy_html, virtual_document_copy, on_selection_change, cursor, no_disabled_cursor, press_scale, press_offset, local_only,
        #[cfg(debug_assertions)]
        sites: _,
    } = &**b;
    // Paint inspects which handlers exist and the non-closure settings beside them, never calling
    // handler closures, so closures match by presence.
    a.on_a11y_action.is_some() == on_a11y_action.is_some()
        && match (&a.custom_a11y_actions, custom_a11y_actions) {
            (None, None) => true,
            (Some(xa), Some(xb)) => xa.len() == xb.len()
                && xa.iter().zip(xb.iter()).all(|(x, y)| x.id == y.id && x.label == y.label),
            _ => false,
        }
        && a.on_paste.as_ref().map(|p| p.rich) == on_paste.as_ref().map(|p| p.rich)
        && a.on_window_focus.is_some() == on_window_focus.is_some()
        && a.on_spellcheck.as_ref().map(|(on, _)| *on) == on_spellcheck.as_ref().map(|(on, _)| *on)
        && a.on_spellcheck_languages.is_some() == on_spellcheck_languages.is_some()
        && same_modal(&a.modal, modal)
        && a.on_escape.is_some() == on_escape.is_some()
        && a.key_layer.is_some() == key_layer.is_some()
        && a.key_layer_up.is_some() == key_layer_up.is_some()
        && a.menu_bar_key.is_some() == menu_bar_key.is_some()
        && a.on_press.is_some() == on_press.is_some()
        && a.on_double_press.is_some() == on_double_press.is_some()
        && a.on_secondary_press.is_some() == on_secondary_press.is_some()
        && a.on_middle_press.is_some() == on_middle_press.is_some()
        && a.on_any_press.is_some() == on_any_press.is_some()
        && a.on_hover.is_some() == on_hover.is_some()
        && a.on_hover_change.is_some() == on_hover_change.is_some()
        && a.on_focus_change.is_some() == on_focus_change.is_some()
        && a.on_focus_within_change.is_some() == on_focus_within_change.is_some()
        && a.hover_delay == *hover_delay
        && a.hover_tracks_bounds == *hover_tracks_bounds
        && a.wheel_passes_below == *wheel_passes_below
        && a.on_pointer_move.is_some() == on_pointer_move.is_some()
        && a.pointer_lock.is_some() == pointer_lock.is_some()
        && same_gestures(&a.gestures, gestures)
        && a.on_drag.is_some() == on_drag.is_some()
        && a.drag_out.is_some() == drag_out.is_some()
        && opt_f32_bits(a.drag_threshold, *drag_threshold)
        && opt_f32_bits(a.click_slop, *click_slop)
        && a.touch_at_once == *touch_at_once
        && a.touch_drag_axis == *touch_drag_axis
        && a.claims_drag_axis == *claims_drag_axis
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
        && match (&a.keymap, keymap) {
            (None, None) => true,
            (Some(ka), Some(kb)) => ka.same_shape(kb),
            _ => false,
        }
        && a.press_on_down == *press_on_down
        && a.control_click_presses == *control_click_presses
        && a.on_drag_start.is_some() == on_drag_start.is_some()
        && a.on_drag_end.is_some() == on_drag_end.is_some()
        && same_drop(&a.drop, drop)
        && same_app_drag(&a.app_drag, app_drag)
        && same_app_drop(&a.app_drop, app_drop)
        && a.on_at_bottom.is_some() == on_at_bottom.is_some()
        && a.on_scroll_snap.is_some() == on_scroll_snap.is_some()
        && a.on_growth_settled.is_some() == on_growth_settled.is_some()
        && a.on_anim_complete.is_some() == on_anim_complete.is_some()
        && match (&a.on_far_from_bottom, on_far_from_bottom) {
            (None, None) => true,
            (Some((da, ba, _)), Some((db, bb, _))) => da.to_bits() == db.to_bits() && ba == bb,
            _ => false,
        }
        && a.on_visible_rows.is_some() == on_visible_rows.is_some()
        && a.on_layout.is_some() == on_layout.is_some()
        && a.on_screen_layout.is_some() == on_screen_layout.is_some()
        && a.on_drawn_layout.is_some() == on_drawn_layout.is_some()
        && a.on_visible.is_some() == on_visible.is_some()
        && match (&a.on_intersection, on_intersection) {
            (None, None) => true,
            (Some(ia), Some(ib)) => ia.same_spec(ib),
            _ => false,
        }
        && a.on_mount.is_some() == on_mount.is_some()
        && match (&a.drawn_rect, drawn_rect) {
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
        && a.selection_copy.is_some() == selection_copy.is_some()
        && a.selection_copy_html.is_some() == selection_copy_html.is_some()
        && a.virtual_document_copy.as_ref().map(|v| v.revision)
            == virtual_document_copy.as_ref().map(|v| v.revision)
        && a.on_selection_change.is_some() == on_selection_change.is_some()
        && a.cursor == *cursor
        && a.no_disabled_cursor == *no_disabled_cursor
        && opt_f32_bits(a.press_scale, *press_scale)
        && a.press_offset == *press_offset
        && a.local_only == *local_only
}

fn same_node_rare(
    a: &crate::cold::Cold<crate::runtime::types::NodeRare>,
    b: &crate::cold::Cold<crate::runtime::types::NodeRare>,
) -> bool {
    if crate::cold::Cold::ptr_eq(a, b) {
        return a.input.is_none() && a.live.is_empty() && a.live_placeholder.is_none();
    }
    let crate::runtime::types::NodeRare {
        custom_role, input, trace_name, trace_namespace, ride_bottom, live, run_layout,
        tabular_layout, live_text_seen, live_placeholder, looping, loop_times, frame_motion,
        opacity_motion, lead, transition_motion, transition_opacity_motion, enter_in_instant,
        matched, matched_motion, above, above_boundary, portal, span_y_of, resolved_anchor,
        scroll_edges, wheel_scrolls, stick_bottom_stop, scroll_snap, sticky, growth, glide,
        pixel_aspect, aspect_fit, material, native_view, help_icons, help_cut_target,
        help_cut_rest, help_delay, help_anchor, data, retained_layer, scroll_chrome,
        #[cfg(debug_assertions)]
        scroll_source: _,
    } = &**b;
    // Text inputs, live bindings, and latched LiveText placeholders never count as the same.
    a.input.is_none()
        && input.is_none()
        && a.live.is_empty()
        && live.is_empty()
        && a.live_placeholder.is_none()
        && live_placeholder.is_none()
        && a.custom_role == *custom_role
        && a.trace_name == *trace_name
        && a.trace_namespace == *trace_namespace
        && opt_f32_bits(a.ride_bottom, *ride_bottom)
        && opt_rc_eq(&a.run_layout, run_layout)
        && opt_rc_eq(&a.tabular_layout, tabular_layout)
        && a.live_text_seen == *live_text_seen
        && opt_box_eq(&a.looping, looping)
        && a.loop_times == *loop_times
        && opt_box_eq(&a.frame_motion, frame_motion)
        && opt_box_eq(&a.opacity_motion, opacity_motion)
        && a.lead == *lead
        && opt_box_eq(&a.transition_motion, transition_motion)
        && opt_box_eq(&a.transition_opacity_motion, transition_opacity_motion)
        && a.enter_in_instant == *enter_in_instant
        && a.matched == *matched
        && opt_box_eq(&a.matched_motion, matched_motion)
        && a.above == *above
        && a.above_boundary == *above_boundary
        && opt_box_eq(&a.portal, portal)
        && a.span_y_of == *span_y_of
        && a.resolved_anchor == *resolved_anchor
        && a.scroll_edges == *scroll_edges
        && a.wheel_scrolls == *wheel_scrolls
        && a.stick_bottom_stop == *stick_bottom_stop
        && opt_box_eq(&a.scroll_snap, scroll_snap)
        && opt_box_eq(&a.sticky, sticky)
        && opt_box_eq(&a.growth, growth)
        && a.glide == *glide
        && opt_f32_bits(a.pixel_aspect, *pixel_aspect)
        && a.aspect_fit == *aspect_fit
        && a.material == *material
        && a.native_view == *native_view
        && a.help_icons == *help_icons
        && a.help_cut_target == *help_cut_target
        && a.help_cut_rest == *help_cut_rest
        && a.help_delay.map(f64::to_bits) == help_delay.map(f64::to_bits)
        && a.help_anchor == *help_anchor
        && a.data.len() == data.len()
        && a.data.iter().zip(data).all(|(x, y)| std::sync::Arc::ptr_eq(x, y))
        && match (&a.retained_layer, retained_layer) {
            (Some(x), Some(y)) => x.same_bits(y),
            (None, None) => true,
            _ => false,
        }
        && opt_rc_addr_eq(&a.scroll_chrome, scroll_chrome)
}

fn same_node_cold(a: &crate::cold::Cold<NodeCold>, b: &crate::cold::Cold<NodeCold>) -> bool {
    if crate::cold::Cold::ptr_eq(a, b) {
        return a.rare.get().is_none_or(|r| {
            r.input.is_none() && r.live.is_empty() && r.live_placeholder.is_none()
        });
    }
    let NodeCold {
        rare, elided, label, a11y, memo: _, help, focus, transition, static_scale, time_scale,
        scroll, scroll_axes, help_cut, help_open, help_side, trailing_space_on_double_click,
    } = &**b;
    a.elided == *elided
        && a.static_scale.to_bits() == static_scale.to_bits()
        && a.time_scale.to_bits() == time_scale.to_bits()
        && same_focus(&a.focus, focus)
        && a.label == *label
        && opt_box_eq(&a.transition, transition)
        && a.scroll == *scroll
        && a.scroll_axes == *scroll_axes
        && a.a11y == *a11y
        && a.help == *help
        && a.help_cut == *help_cut
        && a.help_side == *help_side
        && a.help_open == *help_open
        && a.trailing_space_on_double_click == *trailing_space_on_double_click
        && same_node_rare(&a.rare, rare)
}

fn same_node(
    old: &Node,
    new: &Node,
    released_layout: Option<crate::text::LayoutId>,
    text: &TextSystem,
) -> bool {
    let Node {
        id, path: _, key, text_node,
        handlers, cold, vis, hover_within, target: _, local, inset, motion,
        taffy: _, epoch: _, flags, parent_idx: _, role_tag, vis_flags, hidden, inert, selection_off, flow,
    } = new;

    // Moved stubs and text inputs never count as unchanged.
    if old.is_moved_stub() || new.is_moved_stub() || old.input.is_some() || cold.input.is_some() {
        return false;
    }

    // Cheap scalar checks first to reject changed nodes without touching cold allocations.
    if old.id != *id
        || old.role_tag != *role_tag
        || !old.flags.same_for_epoch(*flags)
        || old.vis_flags != *vis_flags
        || old.hidden != *hidden
        || old.inert != *inert
        || old.selection_off != *selection_off
        || old.flow != *flow
        || old.local.w.to_bits() != local.w.to_bits()
        || old.local.h.to_bits() != local.h.to_bits()
        || old.inset.map(f32::to_bits) != inset.map(f32::to_bits)
        || old.text_epoch() != text_node.as_deref().map_or(0, |t| t.epoch)
        || old.motion != *motion
        || old.key != *key
    {
        return false;
    }

    let same_hover_within = match (&old.hover_within, hover_within) {
        (None, None) => true,
        (Some(x), Some(y)) => Rc::ptr_eq(x, y) || **x == **y,
        _ => false,
    };
    if !same_hover_within {
        return false;
    }

    // Text layout identity: a rebuilt text matches only when it kept the exact same cached
    // single-layout `LayoutId` (paragraph-split layouts never match).
    let old_layout_id = released_layout.or_else(|| {
        old.text_layout()
            .and_then(TextLayout::single)
            .and_then(|l| text.layout_id(l))
    });
    let new_layout = text_node.as_deref().and_then(|t| t.layout.as_ref());
    let same_layout = match new_layout {
        None => old_layout_id.is_none() && old.text_layout().is_none(),
        Some(TextLayout::Paragraphs(_) | TextLayout::Columns(_) | TextLayout::Custom(_)) => false,
        Some(TextLayout::Single(l)) => old_layout_id.is_some() && text.layout_id(l) == old_layout_id,
    };
    if !same_layout {
        return false;
    }

    let same_text = match (old.text(), text_node.as_deref().map(|t| &t.spec)) {
        (None, None) => true,
        (Some(a), Some(b)) => same_text_spec(a, b),
        _ => false,
    };
    if !same_text {
        return false;
    }

    memo_reuse::same_visual(&old.vis, vis)
        && same_handlers(&old.handlers, handlers)
        && same_node_cold(&old.cold, cold)
}

#[inline]
fn is_line_widget_parent(n: &Node) -> bool {
    n.text().is_some_and(|t| !t.cold.line_widgets.is_empty())
}

/// Gives each rebuilt node in `nodes` the previous commit's `epoch` when its corresponding node in
/// `old_nodes` would paint and hit-test identically, skipping `same_path` reused memo spans whose
/// slots are either `moved_stub`s, unchanged-epoch clones, or inputs that never keep their epoch.
#[allow(clippy::too_many_arguments)]
pub(super) fn preserve_unchanged_epochs(
    old_nodes: &[Node],
    nodes: &mut [Node],
    reused: &[memo_reuse::ReusedSpan],
    spans_scratch: &mut Vec<(usize, usize)>,
    node_index: &NodeIndex,
    released_layouts: &[Option<(NodeId, crate::text::LayoutId)>],
    text: &TextSystem,
) {
    memo_reuse::for_each_outside_old_spans(old_nodes.len(), nodes.len(), reused, false, spans_scratch, |oi| {
        let old = &old_nodes[oi];
        if old.is_moved_stub() {
            return;
        }
        let Some(&ni) = node_index.get(&old.id) else {
            return;
        };
        if ni >= nodes.len() || nodes[ni].epoch == old.epoch {
            return;
        }
        // `register_node_hits` promotes direct children of a text node with `line_widgets` into
        // hit targets, so a child cannot keep its epoch if its parent toggled `line_widgets`.
        let new_lw = nodes[ni].parent().and_then(|p| nodes.get(p)).is_some_and(is_line_widget_parent);
        let old_lw = old.parent().and_then(|p| old_nodes.get(p)).is_some_and(|p| {
            if p.is_moved_stub() {
                new_lw
            } else {
                is_line_widget_parent(p)
            }
        });
        if old_lw != new_lw {
            return;
        }
        let released = released_layouts
            .get(oi)
            .copied()
            .flatten()
            .filter(|&(id, _)| id == old.id)
            .map(|(_, lid)| lid);
        if same_node(old, &nodes[ni], released, text) {
            nodes[ni].epoch = old.epoch;
            nodes[ni].clear_repainted();
        }
    });
}
