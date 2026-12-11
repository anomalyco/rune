//! Structural equality predicates for memoized `El` placeholders, visuals, cold state and handlers.
use super::*;

fn opt_rc_eq<T: ?Sized>(a: &Option<Rc<T>>, b: &Option<Rc<T>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => Rc::ptr_eq(x, y),
        _ => false,
    }
}

fn opt_box_eq<T: PartialEq>(a: &Option<Box<T>>, b: &Option<Box<T>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => **x == **y,
        _ => false,
    }
}

fn same_visual_cold(a: &crate::el::VisualCold, b: &crate::el::VisualCold) -> bool {
    let crate::el::VisualCold {
        rare, icon, clip, hover_fill, press_fill, group_opacity, clip_radius,
        clip_axes, clip_in_scroll, clip_fade_while_moving, clip_to_content,
        icon_inked, icon_one_color, hover_alone, mirror_rtl,
    } = b;
    a.clip == *clip
        && a.clip_axes == *clip_axes
        && a.clip_radius == *clip_radius
        && a.clip_in_scroll == *clip_in_scroll
        && a.clip_fade_while_moving == *clip_fade_while_moving
        && a.clip_to_content == *clip_to_content
        && match (&a.icon, icon) {
            (None, None) => true,
            (Some((ia, ca)), Some((ib, cb))) => ia.same_identity(ib) && ca == cb,
            _ => false,
        }
        && a.icon_inked == *icon_inked
        && a.icon_one_color == *icon_one_color
        && a.group_opacity == *group_opacity
        && a.hover_fill == *hover_fill
        && a.press_fill == *press_fill
        && a.hover_alone == *hover_alone
        && a.mirror_rtl == *mirror_rtl
        && (crate::cold::Cold::ptr_eq(&a.rare, rare) || same_visual_rare(&a.rare, rare))
}

fn same_visual_rare(a: &crate::el::VisualRare, b: &crate::el::VisualRare) -> bool {
    let crate::el::VisualRare {
        #[cfg(feature = "media")] surface,
        surface_place, border_bottom, border_sides, border_layout, border_dash, border_dash_phase, shadows, alpha_cast, shadow_outside, blur_motion,
        clip_corners, cutouts, icon_stroke_scale, icon_anim_rate, icon_playback, gradient, radial, outline, shape, shape_builder,
        grid, dot_cycle, pixels, pixels_fit, pixels_wrap, pixels_tint, web_image, image_filter, image_menu, effect, shader, backdrop_blur, backdrop_color_matrix, hover_motion, hover_motion_default, hover_within, press_motion,
        group_color, group_fill, group_border, hover_share, hover_pointer_only, group_focus, group_motion, icon_turn, cache_key, offset_motion, scale_motion,
        origin, rotate_motion, rotate_y_motion, rotate_x_motion, child_exit, child_exit_motion, child_exit_opacity_motion, enter_delay, exit_delay, motion_intent, instant_motion, flight_crop, flight_in_place,
        hold_landing, row_face, press_color, hover_border, press_border, brightness, hover_brightness, press_brightness, hover_scale, group_scale, hover_radius, group_radius, brightness_motion, color_matrix, ignores_invert_colors, blend_mode, paint_contain, motion_snaps, hairline, no_offset_snap, growth_card, offset, paint_alpha, layer_opacity, blur, rotate, rotate_y, rotate_x, perspective, slant, affine, transform_3d, mask, motion_blur, mark, paint_order, screen_units, screen_box,
    } = b;
    ({
        #[cfg(feature = "media")]
        match (&a.surface, surface) {
            (None, None) => true,
            (Some((sa, fa)), Some((sb, fb))) => sa.key() == sb.key() && fa == fb,
            _ => false,
        }
        #[cfg(not(feature = "media"))]
        { true }
    }) && a.surface_place == *surface_place && a.border_bottom == *border_bottom && a.border_sides == *border_sides && a.border_layout == *border_layout && a.border_dash == *border_dash
        && a.border_dash_phase == *border_dash_phase && a.shadows == *shadows && a.alpha_cast == *alpha_cast && a.shadow_outside == *shadow_outside
        && opt_box_eq(&a.blur_motion, blur_motion) && a.clip_corners == *clip_corners && a.cutouts == *cutouts
        && a.icon_stroke_scale == *icon_stroke_scale && a.icon_anim_rate == *icon_anim_rate && a.icon_playback == *icon_playback
        && opt_box_eq(&a.gradient, gradient) && opt_box_eq(&a.radial, radial)
        && a.outline == *outline && opt_rc_eq(&a.shape, shape)
        && match (&a.shape_builder, shape_builder) {
            (None, None) => true,
            (Some(sa), Some(sb)) => crate::el::ShapeBuilder::same_for_reuse(sa, sb),
            _ => false,
        }
        // A grid built again from the same rows is the same grid.
        && match (&a.grid, grid) {
            (None, None) => true,
            (Some(x), Some(y)) => Rc::ptr_eq(x, y) || (x.cols == y.cols && x.cell == y.cell && x.caret == y.caret && x.rows.len() == y.rows.len() && x.rows.iter().zip(&y.rows).all(|(p, q)| Rc::ptr_eq(p, q))),
            _ => false,
        }
        && match (&a.pixels, pixels) {
            (None, None) => true,
            (Some(pa), Some(pb)) => Arc::ptr_eq(&pa.source, &pb.source),
            _ => false,
        }
        && opt_box_eq(&a.dot_cycle, dot_cycle)
        && a.pixels_fit == *pixels_fit && a.pixels_wrap == *pixels_wrap && a.pixels_tint == *pixels_tint && opt_rc_eq(&a.web_image, web_image) && a.image_filter == *image_filter && opt_rc_eq(&a.image_menu, image_menu) && a.effect == *effect && a.backdrop_blur == *backdrop_blur && opt_box_eq(&a.backdrop_color_matrix, backdrop_color_matrix)
        && match (&a.hover_motion, hover_motion) {
            (None, None) => true,
            (Some(x), Some(y)) => Rc::ptr_eq(x, y) || **x == **y,
            _ => false,
        }
        && a.hover_motion_default == *hover_motion_default
        && match (&a.hover_within, hover_within) {
            (None, None) => true,
            (Some(x), Some(y)) => Rc::ptr_eq(x, y) || **x == **y,
            _ => false,
        }
        && match (&a.press_motion, press_motion) {
            (None, None) => true,
            (Some(x), Some(y)) => Rc::ptr_eq(x, y) || **x == **y,
            _ => false,
        }
        && a.group_color == *group_color && a.group_fill == *group_fill && a.group_border == *group_border && a.hover_share == *hover_share
        && a.hover_pointer_only == *hover_pointer_only && a.group_focus == *group_focus
        && match (&a.group_motion, group_motion) {
            (None, None) => true,
            (Some(x), Some(y)) => Rc::ptr_eq(x, y) || **x == **y,
            _ => false,
        }
        && a.icon_turn == *icon_turn && a.cache_key == *cache_key
        && opt_box_eq(&a.offset_motion, offset_motion) && opt_box_eq(&a.scale_motion, scale_motion)
        && a.origin == *origin && opt_box_eq(&a.rotate_motion, rotate_motion) && opt_box_eq(&a.rotate_y_motion, rotate_y_motion) && opt_box_eq(&a.rotate_x_motion, rotate_x_motion)
        && opt_box_eq(&a.child_exit, child_exit) && opt_box_eq(&a.child_exit_motion, child_exit_motion) && opt_box_eq(&a.child_exit_opacity_motion, child_exit_opacity_motion) && a.enter_delay == *enter_delay && a.exit_delay == *exit_delay
        && a.motion_intent == *motion_intent && a.instant_motion == *instant_motion
        && a.flight_crop == *flight_crop
        && a.flight_in_place == *flight_in_place
        && a.row_face == *row_face && a.hold_landing == *hold_landing && a.press_color == *press_color
        && a.hover_border == *hover_border && a.press_border == *press_border
        && a.brightness == *brightness && a.hover_brightness == *hover_brightness && a.press_brightness == *press_brightness
        && a.hover_scale == *hover_scale && a.group_scale == *group_scale
        && a.hover_radius == *hover_radius && a.group_radius == *group_radius
        && opt_box_eq(&a.brightness_motion, brightness_motion)
        && opt_box_eq(&a.color_matrix, color_matrix) && a.ignores_invert_colors == *ignores_invert_colors && a.blend_mode == *blend_mode
        && a.paint_contain == *paint_contain && a.motion_snaps == *motion_snaps && a.hairline == *hairline && a.no_offset_snap == *no_offset_snap && a.growth_card == *growth_card
        && a.offset == *offset && a.paint_alpha == *paint_alpha && a.layer_opacity == *layer_opacity
        && (opt_rc_eq(&a.shader, shader) || a.shader == *shader)
        && a.blur == *blur && a.rotate == *rotate && a.rotate_y == *rotate_y && a.rotate_x == *rotate_x && a.perspective == *perspective && a.slant == *slant && opt_box_eq(&a.affine, affine) && opt_box_eq(&a.transform_3d, transform_3d) && opt_box_eq(&a.mask, mask) && opt_box_eq(&a.motion_blur, motion_blur) && a.mark == *mark && a.paint_order == *paint_order && a.screen_units == *screen_units && a.screen_box == *screen_box
}

pub(crate) fn same_visual(a: &Visual, b: &Visual) -> bool {
    let Visual { fill, radius, opacity, cold } = b;
    a.fill == *fill && a.radius.to_bits() == radius.to_bits() && a.opacity == *opacity
        && (crate::el::VisualColdSlot::extra_ptr_eq(&a.cold, cold)
            || (*a.box_paint() == *b.box_paint()
                && (crate::el::VisualColdSlot::cold_ptr_eq(&a.cold, cold) || same_visual_cold(&a.cold, cold))))
}

fn same_el_cold(a: &crate::el::ElCold, b: &crate::el::ElCold, expanded_virtual_root: bool) -> bool {
    let crate::el::ElCold {
        rare, focus, memo: _, input, transition, a11y, label, help, motion, time_scale, scroll,
        scroll_axes, help_cut, help_open, help_side, selection_enabled,
        trailing_space_on_double_click, freeze_while_selected,
    } = b;
    crate::cold::Cold::ptr_eq(&a.focus, focus)
        && a.input.is_none()
        && input.is_none()
        && opt_box_eq(&a.transition, transition)
        && a.a11y == *a11y
        && a.label == *label
        && a.help == *help
        && a.motion == *motion
        && a.time_scale == *time_scale
        && a.scroll == *scroll
        && a.scroll_axes == *scroll_axes
        && a.help_cut == *help_cut
        && a.help_open == *help_open
        && a.help_side == *help_side
        && a.selection_enabled == *selection_enabled
        && a.trailing_space_on_double_click == *trailing_space_on_double_click
        && a.freeze_while_selected == *freeze_while_selected
        && (crate::cold::Cold::ptr_eq(&a.rare, rare) || same_el_rare(&a.rare, rare, expanded_virtual_root))
}

fn same_el_rare(a: &crate::el::ElRare, b: &crate::el::ElRare, expanded_virtual_root: bool) -> bool {
    let crate::el::ElRare {
        looping, loop_times, trace_name, trace_namespace, ride_bottom, role, live, above, above_boundary, portal, span_y_of, frame_motion, opacity_motion, lead,
        animated_changes, instant_entrances, option_as_alt, ime_purpose, window_resize, transition_motion, transition_opacity_motion, enter_in_instant, matched, matched_motion, sticky, scroll_edges, growth, virtual_estimate, virtual_axis, virtual_grid, virtual_grid_full_rows, virtual_rows,
        virtual_rows_version, virtual_rows_append_only, virtual_selection_skip_eager, virtual_overscan, virtual_row_heights, virtual_row_heights_version, virtual_row_estimates, virtual_row_estimates_version, virtual_row_set_pos, virtual_row_labels, virtual_sticky_headers, virtual_visible_inset, virtual_items, retained, retained_layer, glide, help_icons, help_cut_target, help_cut_rest, help_delay, help_anchor, large_content, material, native_view, aspect_fit, list_disc, wheel_scrolls, stick_bottom_stop, scroll_snap, on_path, data,
        expanded_memo: _,
        memo_identity: _,
        virtual_flat: _,
        #[cfg(debug_assertions)]
        scroll_source: _,
        #[cfg(debug_assertions)]
        virtual_source: _,
        #[cfg(debug_assertions)]
        virtual_append_source: _,
        #[cfg(debug_assertions)]
        virtual_items_source: _,
    } = b;
    opt_box_eq(&a.looping, looping)
        && a.loop_times == *loop_times
        && a.trace_name == *trace_name
        && a.trace_namespace == *trace_namespace
        && a.ride_bottom.map(f32::to_bits) == ride_bottom.map(f32::to_bits)
        && a.role == *role
        && a.live.is_empty()
        && live.is_empty()
        && a.above == *above
        && a.above_boundary == *above_boundary
        && a.portal.is_none()
        && portal.is_none()
        && a.span_y_of == *span_y_of
        && opt_box_eq(&a.frame_motion, frame_motion)
        && opt_box_eq(&a.opacity_motion, opacity_motion)
        && a.lead == *lead
        && a.animated_changes == *animated_changes
        && a.instant_entrances == *instant_entrances
        && a.option_as_alt == *option_as_alt
        && a.ime_purpose == *ime_purpose
        && a.window_resize == *window_resize
        && opt_box_eq(&a.transition_motion, transition_motion)
        && opt_box_eq(&a.transition_opacity_motion, transition_opacity_motion)
        && a.enter_in_instant == *enter_in_instant
        && a.matched == *matched
        && opt_box_eq(&a.matched_motion, matched_motion)
        && opt_box_eq(&a.sticky, sticky)
        && a.scroll_edges == *scroll_edges
        && opt_box_eq(&a.growth, growth)
        && a.virtual_estimate == *virtual_estimate
        && a.virtual_axis == *virtual_axis
        && a.virtual_grid == *virtual_grid
        && a.virtual_grid_full_rows == *virtual_grid_full_rows
        && (opt_rc_eq(&a.virtual_rows, virtual_rows) || (expanded_virtual_root && a.virtual_rows.is_none() && virtual_rows.is_some()))
        && a.virtual_rows_version == *virtual_rows_version
        && a.virtual_rows_append_only == *virtual_rows_append_only
        && a.virtual_selection_skip_eager == *virtual_selection_skip_eager
        && a.virtual_overscan == *virtual_overscan
        && match (&a.virtual_row_heights, virtual_row_heights) {
            (Some(x), Some(y)) => x.ptr_eq(y),
            (None, None) => true,
            _ => false,
        }
        && a.virtual_row_heights_version == *virtual_row_heights_version
        && match (&a.virtual_row_estimates, virtual_row_estimates) {
            (Some(x), Some(y)) => x.ptr_eq(y),
            (None, None) => true,
            _ => false,
        }
        && a.virtual_row_estimates_version == *virtual_row_estimates_version
        && match (&a.virtual_row_set_pos, virtual_row_set_pos) {
            (Some(x), Some(y)) => x.ptr_eq(y),
            (None, None) => true,
            _ => false,
        }
        && match (&a.virtual_row_labels, virtual_row_labels) {
            (Some(x), Some(y)) => x.ptr_eq(y),
            (None, None) => true,
            _ => false,
        }
        && a.virtual_sticky_headers == *virtual_sticky_headers
        && a.virtual_visible_inset == *virtual_visible_inset
        && opt_rc_eq(&a.virtual_items, virtual_items)
        && opt_rc_eq(&a.retained, retained)
        && match (&a.retained_layer, retained_layer) {
            (Some(x), Some(y)) => x.same_bits(y),
            (None, None) => true,
            _ => false,
        }
        && a.glide == *glide
        && a.help_icons == *help_icons
        && a.help_cut_target == *help_cut_target
        && a.help_cut_rest == *help_cut_rest
        && a.help_delay.map(f64::to_bits) == help_delay.map(f64::to_bits)
        && a.help_anchor == *help_anchor
        && opt_box_eq(&a.large_content, large_content)
        && a.list_disc == *list_disc
        && a.material == *material
        && a.native_view == *native_view
        && a.aspect_fit == *aspect_fit
        && a.wheel_scrolls == *wheel_scrolls
        && a.stick_bottom_stop == *stick_bottom_stop
        && a.scroll_snap == *scroll_snap
        && opt_rc_eq(&a.on_path, on_path)
        && a.data.len() == data.len()
        && a.data.iter().zip(data).all(|(x, y)| std::sync::Arc::ptr_eq(x, y))
}

fn same_gesture_arena(
    a: &Option<Box<crate::input::canvas_input::GestureArenaSpec>>,
    b: &Option<Box<crate::input::canvas_input::GestureArenaSpec>>,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => Rc::ptr_eq(&x.setup, &y.setup) && Rc::ptr_eq(&x.handler, &y.handler),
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
            x.buttons == *buttons && opt_rc_eq(&x.wheel, wheel) && opt_rc_eq(&x.magnify, magnify)
                && opt_rc_eq(&x.rotate, rotate) && opt_rc_eq(&x.smart_magnify, smart_magnify) && opt_rc_eq(&x.button, button) && opt_rc_eq(&x.touch, touch)
                && same_gesture_arena(&x.gesture_arena, gesture_arena)
        }
        _ => false,
    }
}

fn same_drop(
    a: &Option<Box<crate::el::DropSpec>>,
    b: &Option<Box<crate::el::DropSpec>>,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => {
            let crate::el::DropSpec {
                on_drop,
                on_drop_handles,
                on_drop_text,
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
            } = x.as_ref();
            opt_rc_eq(on_drop, &y.on_drop)
                && opt_rc_eq(on_drop_handles, &y.on_drop_handles)
                && opt_rc_eq(on_drop_text, &y.on_drop_text)
                && opt_rc_eq(accepts, &y.accepts)
                && opt_rc_eq(accepts_drag, &y.accepts_drag)
                && opt_rc_eq(feedback, &y.feedback)
                && opt_rc_eq(on_hover, &y.on_hover)
                && opt_rc_eq(on_reject, &y.on_reject)
                && opt_rc_eq(on_reject_handles, &y.on_reject_handles)
                && opt_rc_eq(on_reject_hover, &y.on_reject_hover)
                && opt_rc_eq(on_move, &y.on_move)
                && opt_rc_eq(on_hover_within, &y.on_hover_within)
                && opt_rc_eq(on_move_within, &y.on_move_within)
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
            opt_rc_eq(&x.payload, &y.payload)
                && x.preview == y.preview
                && opt_rc_eq(&x.preview_el, &y.preview_el)
                && opt_rc_eq(&x.on_start, &y.on_start)
                && opt_rc_eq(&x.on_end, &y.on_end)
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
            let crate::app_drag::AppDropSpec { accepts, on_hover, drops } = &**y;
            opt_rc_eq(&x.accepts, accepts)
                && opt_rc_eq(&x.on_hover, on_hover)
                && x.drops.same_by_ptr(drops)
        }
        _ => false,
    }
}

fn same_handlers(
    a: &crate::cold::Cold<crate::el::Handlers>,
    b: &crate::cold::Cold<crate::el::Handlers>,
) -> bool {
    if crate::cold::Cold::ptr_eq(a, b) {
        return true;
    }
    let crate::el::Handlers {
        rare,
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
        && (crate::cold::Cold::ptr_eq(&a.rare, rare) || same_handlers_rare(&a.rare, rare))
}

fn same_handlers_rare(
    a: &crate::el::HandlersRare,
    b: &crate::el::HandlersRare,
) -> bool {
    let crate::el::HandlersRare {
        on_a11y_action,
        custom_a11y_actions,
        on_magic_tap,
        on_paste,
        on_window_focus,
        on_spellcheck,
        on_spellcheck_languages,
        modal,
        on_escape,
        on_back_gesture,
        key_layer,
        key_layer_up,
        menu_bar_key,
        menu_shortcut,
        menu_shortcut_fallback,
        on_double_press,
        on_middle_press,
        modified_presses,
        on_any_press,
        on_pressing_change,
        on_focus_change,
        on_focus_within_change,
        hover_delay,
        hover_tracks_bounds,
        wheel_passes_below,
        on_pointer_move,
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
        on_visible_rows,
        on_fully_visible_rows,
        on_visible_rows_detail,
        on_layout,
        on_layout_exact,
        on_screen_layout,
        on_drawn_layout,
        on_visible,
        on_intersection,
        on_mount,
        drawn_rect,
        reveal_caret,
        on_scroll_offset,
        selection_copy,
        selection_copy_html,
        virtual_document_copy,
        on_selection_change,
        local_only,
        #[cfg(debug_assertions)]
        sites: _,
    } = b;
    a.modal.is_none()
        && modal.is_none()
        && opt_rc_eq(&a.on_escape, on_escape)
        && opt_rc_eq(&a.on_back_gesture, on_back_gesture)
        && opt_rc_eq(&a.key_layer, key_layer)
        && opt_rc_eq(&a.key_layer_up, key_layer_up)
        && opt_rc_eq(&a.menu_bar_key, menu_bar_key)
        && opt_rc_eq(&a.menu_shortcut, menu_shortcut)
        && opt_rc_eq(&a.menu_shortcut_fallback, menu_shortcut_fallback)
        && opt_rc_eq(&a.on_a11y_action, on_a11y_action)
        && opt_rc_eq(&a.on_magic_tap, on_magic_tap)
        && match (&a.custom_a11y_actions, custom_a11y_actions) {
            (None, None) => true,
            (Some(xa), Some(xb)) => xa.len() == xb.len()
                && xa.iter().zip(xb.iter()).all(|(x, y)| x.id == y.id && x.label == y.label && Rc::ptr_eq(&x.handler, &y.handler)),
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
        && opt_rc_eq(&a.on_double_press, on_double_press)
        && opt_rc_eq(&a.on_middle_press, on_middle_press)
        && match (&a.modified_presses, modified_presses) {
            (None, None) => true,
            (Some(ma), Some(mb)) => ma.len() == mb.len()
                && ma.iter().zip(mb.iter()).all(|(x, y)| x.mods == y.mods && Rc::ptr_eq(&x.handler, &y.handler)),
            _ => false,
        }
        && opt_rc_eq(&a.on_any_press, on_any_press)
        && opt_rc_eq(&a.on_pressing_change, on_pressing_change)
        && opt_rc_eq(&a.on_focus_change, on_focus_change)
        && opt_rc_eq(&a.on_focus_within_change, on_focus_within_change)
        && a.hover_delay == *hover_delay
        && a.hover_tracks_bounds == *hover_tracks_bounds
        && a.wheel_passes_below == *wheel_passes_below
        && opt_rc_eq(&a.on_pointer_move, on_pointer_move)
        && opt_rc_eq(&a.pointer_lock, pointer_lock)
        && same_gestures(&a.gestures, gestures)
        && opt_rc_eq(&a.on_drag, on_drag)
        && opt_rc_eq(&a.drag_out, drag_out)
        && a.drag_threshold == *drag_threshold
        && a.click_slop.map(f32::to_bits) == click_slop.map(f32::to_bits)
        && a.touch_at_once == *touch_at_once
        && a.touch_drag_axis == *touch_drag_axis
        && a.claims_drag_axis == *claims_drag_axis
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
        && match (&a.keymap, keymap) {
            (None, None) => true,
            (Some(ka), Some(kb)) => ka.same(kb),
            _ => false,
        }
        && a.control_click_presses == *control_click_presses
        && opt_rc_eq(&a.on_drag_start, on_drag_start)
        && opt_rc_eq(&a.on_drag_end, on_drag_end)
        && same_drop(&a.drop, drop)
        && same_app_drag(&a.app_drag, app_drag)
        && same_app_drop(&a.app_drop, app_drop)
        && opt_rc_eq(&a.on_at_bottom, on_at_bottom)
        && opt_rc_eq(&a.on_scroll_snap, on_scroll_snap)
        && opt_rc_eq(&a.on_growth_settled, on_growth_settled)
        && opt_rc_eq(&a.on_anim_complete, on_anim_complete)
        && match (&a.on_far_from_bottom, on_far_from_bottom) {
            (None, None) => true,
            (Some((da, ba, fa)), Some((db, bb, fb))) => da == db && ba == bb && Rc::ptr_eq(fa, fb),
            _ => false,
        }
        && opt_rc_eq(&a.on_visible_rows, on_visible_rows)
        && opt_rc_eq(&a.on_fully_visible_rows, on_fully_visible_rows)
        && opt_rc_eq(&a.on_visible_rows_detail, on_visible_rows_detail)
        && opt_rc_eq(&a.on_layout, on_layout)
        && a.on_layout_exact == *on_layout_exact
        && opt_rc_eq(&a.on_screen_layout, on_screen_layout)
        && opt_rc_eq(&a.on_drawn_layout, on_drawn_layout)
        && opt_rc_eq(&a.on_visible, on_visible)
        && match (&a.on_intersection, on_intersection) {
            (None, None) => true,
            (Some(ia), Some(ib)) => ia.same(ib),
            _ => false,
        }
        && opt_rc_eq(&a.on_mount, on_mount)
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
        && opt_rc_eq(&a.on_scroll_offset, on_scroll_offset)
        && opt_rc_eq(&a.selection_copy, selection_copy)
        && opt_rc_eq(&a.selection_copy_html, selection_copy_html)
        && match (&a.virtual_document_copy, virtual_document_copy) {
            (None, None) => true,
            (Some(va), Some(vb)) => va.revision == vb.revision && Rc::ptr_eq(&va.call, &vb.call),
            _ => false,
        }
        && opt_rc_eq(&a.on_selection_change, on_selection_change)
        && a.local_only == *local_only
}

/// Exhaustively checks that `el` has not been mutated by builders after `Built::placeholder`
/// returned it (apart from `key` and `virtual_mount`, which flattening handles explicitly).
/// `expanded`: `el` is the placeholder after `El::expand_memo` copied the shared children in.
pub(in crate::runtime) fn same_root_el(el: &El, built: &crate::memo::Built, expanded: bool) -> bool {
    let base = &built.root;
    let El {
        style,
        vis,
        children: _,
        key: _,
        text,
        handlers,
        cold,
        scale,
        flags,
        role,
        vis_flags,
    } = base;
    // Flags flattening handles itself, or that only describe the children.
    let ignored = crate::el::ElFlags::HAS_VIRTUAL | crate::el::ElFlags::MEMO_EXTENDED | crate::el::ElFlags::VIRTUAL_MOUNT;
    let mut a = el.flags;
    let mut b = *flags;
    a.set(ignored, false);
    b.set(ignored, false);

    let expanded_virtual_root = expanded && cold.virtual_rows.is_some();
    let same_style = if expanded_virtual_root {
        let bp = style.padding();
        let pt = |p: taffy::style::LengthPercentage| match p.expand() {
            taffy::style::ExpandedLengthPercentage::Length(x) => Some(x),
            _ => None,
        };
        if cold.virtual_grid.is_some_and(crate::el::virtual_list::VirtualGridSpec::is_active) {
            false
        } else if cold.virtual_axis == Some(crate::el::virtual_list::VirtualAxis::Horizontal) {
            if let (Some(left), Some(right)) = (pt(bp.left), pt(bp.right)) {
                let mut s = el.style.clone();
                s.set_pad_left(left);
                s.set_pad_right(right);
                s == *style
            } else {
                el.style == *style
            }
        } else if let (Some(top), Some(bottom)) = (pt(bp.top), pt(bp.bottom)) {
            let mut s = el.style.clone();
            s.set_pad_top(top);
            s.set_pad_bottom(bottom);
            s == *style
        } else {
            el.style == *style
        }
    } else {
        el.style == *style
    };
    (expanded || (el.children.is_empty() && el.memo_children().is_some_and(|mc| Rc::ptr_eq(mc, &built.children))))
        && el.role == *role
        && a == b
        && el.vis_flags == *vis_flags
        && same_style
        && same_visual(&el.vis, vis)
        && match (&el.text, text) {
            (None, None) => true,
            (Some(ta), Some(tb)) => crate::cold::SharedBox::ptr_eq(ta, tb),
            _ => false,
        }
        && same_handlers(&el.handlers, handlers)
        && el.scale == *scale
        && cold.live.is_empty()
        && cold.input.is_none()
        && (crate::el::ElColdSlot::cold_ptr_eq(&el.cold, cold) || same_el_cold(&el.cold, cold, expanded_virtual_root))
}
