//! Reusing a [`memo`](crate::memo)'s flattened `Node` slice and Taffy `NodeId` subtree across
//! commits when neither the memo's inputs, its root modifiers nor its inherited flatten state
//! changed, rebasing node paths and ids only when its parent path moved.
use super::*;

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct InheritedFlatten {
    pub(in crate::runtime) motion: Spring,
    pub(in crate::runtime) in_row: RowLayout,
    pub(in crate::runtime) parent_is_stack: bool,
    pub(in crate::runtime) instant_changes: bool,
    pub(in crate::runtime) instant_entrances: bool,
    pub(in crate::runtime) inert: bool,
    /// The parent's `El::selection_enabled(false)` subtree.
    pub(in crate::runtime) selection_off: bool,
    /// The parent's flow (`El::dir`).
    pub(in crate::runtime) flow: crate::el::Flow,
    pub(in crate::runtime) directed: bool,
    pub(in crate::runtime) trace_namespace: Option<(&'static str, &'static str)>,
    pub(in crate::runtime) scale_bits: u32,
    /// The window's foreground (`Cx::foreground`), which a memo's uncoloured text took.
    pub(in crate::runtime) foreground: Option<Color>,
}

pub(crate) struct FlattenedMemo {
    pub(in crate::runtime) start: usize,
    pub(in crate::runtime) len: usize,
    pub(in crate::runtime) root_id: NodeId,
    pub(in crate::runtime) last_id: NodeId,
    pub(in crate::runtime) inherited: InheritedFlatten,
    pub(in crate::runtime) hover_within: Option<Rc<(Anim, Anim)>>,
}

pub(crate) struct PendingFlat {
    pub(in crate::runtime) built_id: u64,
    pub(in crate::runtime) is_list: bool,
    pub(in crate::runtime) start: usize,
    pub(in crate::runtime) len: usize,
    pub(in crate::runtime) inherited: InheritedFlatten,
    pub(in crate::runtime) hover_within: Option<Rc<(Anim, Anim)>>,
}

#[derive(Clone, Copy)]
pub(crate) struct ReusedSpan {
    pub(in crate::runtime) new_start: usize,
    pub(in crate::runtime) old_start: usize,
    pub(in crate::runtime) len: usize,
    pub(in crate::runtime) same_path: bool,
    pub(in crate::runtime) moved: bool,
}

/// A contiguous sub-range of `nodes` (`new_start .. new_start + len`, from `old_start`) whose
/// per-node `apply` diff is a guaranteed no-op.
#[derive(Clone, Copy)]
pub(crate) struct CleanApplySpan {
    pub(in crate::runtime) new_start: usize,
    pub(in crate::runtime) old_start: usize,
    pub(in crate::runtime) len: usize,
}

pub(in crate::runtime) fn is_in_clean_spans(spans: &[CleanApplySpan], i: usize) -> bool {
    let idx = spans.partition_point(|s| s.new_start <= i);
    idx > 0 && {
        let s = &spans[idx - 1];
        i < s.new_start + s.len
    }
}

impl CommitState {
    fn node_clean_for_apply(tree: &types::TreeState, scene: &Scene, motion: &tracks::MotionState, new_n: &Node, old_n: &Node, any_animating: bool) -> bool {
        new_n.id == old_n.id
            && new_n.local == old_n.local
            && (!any_animating || !scene.store().is_node_animating(new_n.id))
            && scene.phase(new_n.id) == Some(PresencePhase::Present)
            && !old_n.group_fade
            && new_n.cold.get().is_none_or(|c| c.matched.is_none() && c.looping.is_none())
            && (motion.flying.is_empty() || !motion.flying.iter().any(|f| f.0 == new_n.id))
            && (tree.aspect_snap.is_empty() || !tree.aspect_snap.contains(&new_n.id))
            && new_n.text.as_ref().is_none_or(|t| t.reveal < 0.0 || motion.reveal_caught_up(new_n.id, t.content.len()))
    }

    /// Fills `out` with the reused memo slices that can skip `apply`'s per-node diff loop.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime) fn clean_apply_spans(&self, tree: &types::TreeState, scene: &Scene, motion: &tracks::MotionState, nodes: &[Node], reused: &[ReusedSpan], can_skip: bool, reorder_jump: impl Fn(usize) -> f32, out: &mut Vec<CleanApplySpan>) {
        out.clear();
        if !can_skip || reused.is_empty() { return; }
        out.reserve(reused.len());
        let any_animating = scene.store().active_len() > 0;
        for span in reused {
            if !span.same_path || span.len == 0 || span.old_start + span.len > tree.nodes.len() || span.new_start + span.len > nodes.len() { continue; }
            let (r_new, r_old) = (&nodes[span.new_start], &tree.nodes[span.old_start]);
            if !scene.contains(r_new.id) || matches!(scene.phase(r_new.id), Some(PresencePhase::Exiting { .. })) { continue; }
            let mut scene_rect = r_new.local;
            if !self.virtuals.is_empty() && let Some(v) = r_new.parent.and_then(|p| self.virtuals.get(&nodes[p].path)) { scene_rect.y -= v.before; }
            let parent_top_clean = r_new.in_row != RowLayout::Snaps
                || r_new.parent.is_none_or(|p| {
                    nodes.get(p + 1).is_none_or(|first_sib| {
                        first_sib.has_live_rect() || {
                            let mut sr = first_sib.local;
                            if !self.virtuals.is_empty() && let Some(v) = self.virtuals.get(&nodes[p].path) { sr.y -= v.before; }
                            scene.get(first_sib.id, prop::FRAME) == Some(sr)
                        }
                    })
                });
            let root_clean = Self::node_clean_for_apply(tree, scene, motion, r_new, r_old, any_animating)
                && parent_top_clean
                && r_new.parent.map(|p| nodes[p].id) == r_old.parent.map(|p| tree.nodes[p].id)
                && (self.virtuals.is_empty() || !self.virtuals.contains_key(&r_new.path))
                && scene.is_resting_at(r_new.id, scene_rect)
                && (motion.stacks.is_empty() || reorder_jump(span.new_start) == 0.0)
                && (self.virtuals.is_empty()
                    || !r_new.parent.and_then(|p| self.virtuals.get(&nodes[p].path)).is_some_and(crate::el::virtual_list::VirtualList::replaced_view));
            if !root_clean && !motion.flying.is_empty() { continue; }
            let offset = if root_clean { 0 } else { 1 };
            if offset >= span.len { continue; }
            let interior_clean = (offset..span.len).all(|k| {
                Self::node_clean_for_apply(tree, scene, motion, &nodes[span.new_start + k], &tree.nodes[span.old_start + k], any_animating)
            });
            if interior_clean {
                let (new_start, old_start, len) = (span.new_start + offset, span.old_start + offset, span.len - offset);
                if let Some(last) = out.last_mut() && last.new_start + last.len == new_start && last.old_start + last.len == old_start {
                    last.len += len;
                } else {
                    out.push(CleanApplySpan { new_start, old_start, len });
                }
            }
        }
    }
}

pub(in crate::runtime) struct MemoFlattenCtx<'a> {
    pub(in crate::runtime) old_nodes: &'a mut [Node],
    pub(in crate::runtime) old_present_len: usize,
    pub(in crate::runtime) old_node_index: &'a NodeIndex,
    pub(in crate::runtime) old_cursor: usize,
    pub(in crate::runtime) committing: bool,
    pub(in crate::runtime) committed: &'a HashMap<u64, FlattenedMemo>,
    pub(in crate::runtime) committed_lists: &'a HashMap<u64, FlattenedMemo>,
    pub(in crate::runtime) pending: Vec<PendingFlat>,
    pub(in crate::runtime) reused: Vec<ReusedSpan>,
    pub(in crate::runtime) taken_paths: Vec<(u32, u32)>,
    pub(in crate::runtime) path_ids: &'a mut HashMap<String, NodeId>,
    pub(in crate::runtime) next_id: &'a mut u64,
    /// What text, icons and text fields without their own colour draw in (`Cx::foreground`).
    pub(in crate::runtime) foreground: Option<Color>,
    /// Set when flattening falls through on an unexpanded `HAS_VIRTUAL` memo placeholder whose
    /// virtual lists `keeps_windows` skipped populating.
    pub(in crate::runtime) missed_virtual_memo: bool,
}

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
        surface, surface_place, border_bottom, border_sides, border_layout, border_dash, border_dash_phase, shadows, blur_motion,
        clip, clip_radius, clip_corners, cutouts, icon, icon_inked, icon_one_color, icon_stroke_scale, gradient, radial, outline, shape, shape_builder,
        grid, pixels, pixels_fit, pixels_wrap, pixels_tint, web_image, image_filter, image_menu, effect, backdrop_blur, hover_motion, hover_motion_default, hover_within, press_motion,
        group_opacity, group_color, hover_alone, hover_share, hover_pointer_only, group_focus, group_motion, icon_turn, cache_key, offset_motion, scale_motion,
        origin, rotate_motion, child_exit, enter_delay, motion_intent, instant_motion, clip_to_content, flight_crop, flight_in_place,
        hold_landing, row_face, press_color, hover_fill, press_fill, hover_border, press_border, paint_contain, motion_snaps, hairline, offset, paint_alpha, layer_opacity, blur, rotate, mark, mirror_rtl, paint_order,
    } = b;
    (match (&a.surface, surface) {
        (None, None) => true,
        (Some((sa, fa)), Some((sb, fb))) => sa.key() == sb.key() && fa == fb,
        _ => false,
    }) && a.surface_place == *surface_place && a.border_bottom == *border_bottom && a.border_sides == *border_sides && a.border_layout == *border_layout && a.border_dash == *border_dash
        && a.border_dash_phase == *border_dash_phase && a.shadows == *shadows
        && opt_box_eq(&a.blur_motion, blur_motion) && a.clip == *clip
        && a.clip_radius == *clip_radius && a.clip_corners == *clip_corners && a.cutouts == *cutouts
        && match (&a.icon, icon) {
            (None, None) => true,
            (Some((ia, ca)), Some((ib, cb))) => std::ptr::eq(*ia, *ib) && ca == cb,
            _ => false,
        }
        && a.icon_inked == *icon_inked && a.icon_one_color == *icon_one_color && a.icon_stroke_scale == *icon_stroke_scale
        && opt_box_eq(&a.gradient, gradient) && opt_box_eq(&a.radial, radial)
        && a.outline == *outline && opt_rc_eq(&a.shape, shape) && opt_rc_eq(&a.shape_builder, shape_builder)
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
        && a.pixels_fit == *pixels_fit && a.pixels_wrap == *pixels_wrap && a.pixels_tint == *pixels_tint && opt_rc_eq(&a.web_image, web_image) && a.image_filter == *image_filter && opt_rc_eq(&a.image_menu, image_menu) && a.effect == *effect && a.backdrop_blur == *backdrop_blur
        && opt_rc_eq(&a.hover_motion, hover_motion) && a.hover_motion_default == *hover_motion_default && opt_rc_eq(&a.hover_within, hover_within)
        && match (&a.press_motion, press_motion) {
            (None, None) => true,
            (Some(x), Some(y)) => Rc::ptr_eq(x, y) || **x == **y,
            _ => false,
        }
        && a.group_opacity == *group_opacity && a.group_color == *group_color && a.hover_alone == *hover_alone && a.hover_share == *hover_share
        && a.hover_pointer_only == *hover_pointer_only && a.group_focus == *group_focus
        && match (&a.group_motion, group_motion) {
            (None, None) => true,
            (Some(x), Some(y)) => Rc::ptr_eq(x, y) || **x == **y,
            _ => false,
        }
        && a.icon_turn == *icon_turn && a.cache_key == *cache_key
        && opt_box_eq(&a.offset_motion, offset_motion) && opt_box_eq(&a.scale_motion, scale_motion)
        && a.origin == *origin && opt_box_eq(&a.rotate_motion, rotate_motion)
        && opt_box_eq(&a.child_exit, child_exit) && a.enter_delay == *enter_delay
        && a.motion_intent == *motion_intent && a.instant_motion == *instant_motion
        && a.clip_to_content == *clip_to_content
        && a.flight_crop == *flight_crop
        && a.flight_in_place == *flight_in_place
        && a.row_face == *row_face && a.hold_landing == *hold_landing && a.press_color == *press_color
        && a.hover_fill == *hover_fill && a.press_fill == *press_fill && a.hover_border == *hover_border && a.press_border == *press_border
        && a.paint_contain == *paint_contain && a.motion_snaps == *motion_snaps && a.hairline == *hairline
        && a.offset == *offset && a.paint_alpha == *paint_alpha && a.layer_opacity == *layer_opacity
        && a.blur == *blur && a.rotate == *rotate && a.mark == *mark && a.mirror_rtl == *mirror_rtl && a.paint_order == *paint_order
}

pub(in crate::runtime) fn same_visual(a: &Visual, b: &Visual) -> bool {
    let Visual { fill, radius, opacity, box_paint, cold } = b;
    a.fill == *fill && a.radius.to_bits() == radius.to_bits() && a.opacity == *opacity
        && (crate::cold::Cold::ptr_eq(&a.box_paint, box_paint) || *a.box_paint == **box_paint)
        && (crate::cold::Cold::ptr_eq(&a.cold, cold) || same_visual_cold(&a.cold, cold))
}

fn same_el_cold(a: &crate::el::ElCold, b: &crate::el::ElCold, expanded_virtual_root: bool) -> bool {
    let crate::el::ElCold {
        focus, looping, loop_times, trace_name, trace_namespace, ride_bottom, role, label, live, above, above_boundary, motion, frame_motion, opacity_motion, lead,
        animated_changes, instant_entrances, option_as_alt, ime_purpose, window_resize, transition, transition_motion, enter_in_instant, matched, matched_motion, scroll, scroll_axes, sticky, scroll_edges, growth, virtual_estimate, virtual_rows,
        virtual_rows_version, virtual_rows_append_only, virtual_overscan, virtual_items, glide, input, time_scale, help, help_icons, help_cut, help_side, help_delay, help_anchor, help_open, material, aspect_fit, list_disc, a11y, selection_enabled, wheel_scrolls, on_path, data,
        expanded_memo: _,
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
    crate::cold::Cold::ptr_eq(&a.focus, focus)
        && opt_box_eq(&a.looping, looping)
        && a.loop_times == *loop_times
        && a.trace_name == *trace_name
        && a.trace_namespace == *trace_namespace
        && a.ride_bottom.map(f32::to_bits) == ride_bottom.map(f32::to_bits)
        && a.role == *role
        && a.label == *label
        && a.live.is_empty()
        && live.is_empty()
        && a.above == *above
        && a.above_boundary == *above_boundary
        && a.motion == *motion
        && opt_box_eq(&a.frame_motion, frame_motion)
        && opt_box_eq(&a.opacity_motion, opacity_motion)
        && a.lead == *lead
        && a.animated_changes == *animated_changes
        && a.instant_entrances == *instant_entrances
        && a.option_as_alt == *option_as_alt
        && a.ime_purpose == *ime_purpose
        && a.window_resize == *window_resize
        && opt_box_eq(&a.transition, transition)
        && opt_box_eq(&a.transition_motion, transition_motion)
        && a.enter_in_instant == *enter_in_instant
        && a.matched == *matched
        && opt_box_eq(&a.matched_motion, matched_motion)
        && a.scroll == *scroll
        && a.scroll_axes == *scroll_axes
        && opt_box_eq(&a.sticky, sticky)
        && a.scroll_edges == *scroll_edges
        && opt_box_eq(&a.growth, growth)
        && a.virtual_estimate == *virtual_estimate
        && (opt_rc_eq(&a.virtual_rows, virtual_rows) || (expanded_virtual_root && a.virtual_rows.is_none() && virtual_rows.is_some()))
        && a.virtual_rows_version == *virtual_rows_version
        && a.virtual_rows_append_only == *virtual_rows_append_only
        && a.virtual_overscan == *virtual_overscan
        && opt_rc_eq(&a.virtual_items, virtual_items)
        && a.glide == *glide
        && a.input.is_none()
        && input.is_none()
        && a.time_scale == *time_scale
        && a.help == *help
        && a.help_icons == *help_icons
        && a.help_cut == *help_cut
        && a.help_side == *help_side
        && a.help_delay.map(f64::to_bits) == help_delay.map(f64::to_bits)
        && a.help_anchor == *help_anchor
        && a.help_open == *help_open
        && a.list_disc == *list_disc
        && a.material == *material
        && a.aspect_fit == *aspect_fit
        && a.a11y == *a11y
        && a.selection_enabled == *selection_enabled
        && a.wheel_scrolls == *wheel_scrolls
        && opt_rc_eq(&a.on_path, on_path)
        && a.data.len() == data.len()
        && a.data.iter().zip(data).all(|(x, y)| std::sync::Arc::ptr_eq(x, y))
}

fn same_gestures(
    a: &Option<Box<crate::input::canvas_input::CanvasInput>>,
    b: &Option<Box<crate::input::canvas_input::CanvasInput>>,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => {
            let crate::input::canvas_input::CanvasInput { wheel, magnify, rotate, smart_magnify, button, buttons } = &**y;
            x.buttons == *buttons && opt_rc_eq(&x.wheel, wheel) && opt_rc_eq(&x.magnify, magnify)
                && opt_rc_eq(&x.rotate, rotate) && opt_rc_eq(&x.smart_magnify, smart_magnify) && opt_rc_eq(&x.button, button)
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
            opt_rc_eq(&x.on_drop, &y.on_drop)
                && opt_rc_eq(&x.accepts, &y.accepts)
                && opt_rc_eq(&x.accepts_drag, &y.accepts_drag)
                && opt_rc_eq(&x.feedback, &y.feedback)
                && opt_rc_eq(&x.on_hover, &y.on_hover)
                && opt_rc_eq(&x.on_reject, &y.on_reject)
                && opt_rc_eq(&x.on_reject_hover, &y.on_reject_hover)
                && opt_rc_eq(&x.on_move, &y.on_move)
                && opt_rc_eq(&x.on_hover_within, &y.on_hover_within)
                && opt_rc_eq(&x.on_move_within, &y.on_move_within)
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
        on_a11y_action,
        custom_a11y_actions,
        on_paste,
        on_window_focus,
        on_spellcheck,
        on_spellcheck_languages,
        modal,
        on_escape,
        on_press,
        on_double_press,
        on_secondary_press,
        on_middle_press,
        on_any_press,
        on_hover,
        on_hover_change,
        on_focus_change,
        on_focus_within_change,
        hover_delay,
        hover_tracks_bounds,
        on_pointer_move,
        pointer_lock,
        gestures,
        on_drag,
        drag_out,
        drag_threshold,
        touch_at_once,
        touch_drag_axis,
        edge_drags,
        press_on_down,
        on_drag_start,
        on_drag_end,
        drop,
        on_at_bottom,
        on_far_from_bottom,
        on_visible_rows,
        on_layout,
        on_screen_layout,
        on_drawn_layout,
        on_visible,
        on_mount,
        drawn_rect,
        on_scroll_offset,
        selection_copy,
        selection_copy_html,
        on_selection_change,
        cursor,
        press_scale,
        press_offset,
        #[cfg(debug_assertions)]
        sites: _,
    } = &**b;
    a.modal.is_none()
        && modal.is_none()
        && opt_rc_eq(&a.on_escape, on_escape)
        && opt_rc_eq(&a.on_a11y_action, on_a11y_action)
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
        && opt_rc_eq(&a.on_press, on_press)
        && opt_rc_eq(&a.on_double_press, on_double_press)
        && opt_rc_eq(&a.on_secondary_press, on_secondary_press)
        && opt_rc_eq(&a.on_middle_press, on_middle_press)
        && opt_rc_eq(&a.on_any_press, on_any_press)
        && opt_rc_eq(&a.on_hover, on_hover)
        && opt_rc_eq(&a.on_hover_change, on_hover_change)
        && opt_rc_eq(&a.on_focus_change, on_focus_change)
        && opt_rc_eq(&a.on_focus_within_change, on_focus_within_change)
        && a.hover_delay == *hover_delay
        && a.hover_tracks_bounds == *hover_tracks_bounds
        && opt_rc_eq(&a.on_pointer_move, on_pointer_move)
        && opt_rc_eq(&a.pointer_lock, pointer_lock)
        && same_gestures(&a.gestures, gestures)
        && opt_rc_eq(&a.on_drag, on_drag)
        && opt_rc_eq(&a.drag_out, drag_out)
        && a.drag_threshold == *drag_threshold
        && a.touch_at_once == *touch_at_once
        && a.touch_drag_axis == *touch_drag_axis
        && match (&a.edge_drags, edge_drags) {
            (None, None) => true,
            (Some(ea), Some(eb)) => ea.same(eb),
            _ => false,
        }
        && a.press_on_down == *press_on_down
        && opt_rc_eq(&a.on_drag_start, on_drag_start)
        && opt_rc_eq(&a.on_drag_end, on_drag_end)
        && same_drop(&a.drop, drop)
        && opt_rc_eq(&a.on_at_bottom, on_at_bottom)
        && match (&a.on_far_from_bottom, on_far_from_bottom) {
            (None, None) => true,
            (Some((da, ua, fa)), Some((db, ub, fb))) => da == db && ua == ub && Rc::ptr_eq(fa, fb),
            _ => false,
        }
        && opt_rc_eq(&a.on_visible_rows, on_visible_rows)
        && opt_rc_eq(&a.on_layout, on_layout)
        && opt_rc_eq(&a.on_screen_layout, on_screen_layout)
        && opt_rc_eq(&a.on_drawn_layout, on_drawn_layout)
        && opt_rc_eq(&a.on_visible, on_visible)
        && opt_rc_eq(&a.on_mount, on_mount)
        && match (&a.drawn_rect, drawn_rect) {
            (None, None) => true,
            (Some(la), Some(lb)) => std::sync::Arc::ptr_eq(&la.source, &lb.source),
            _ => false,
        }
        && opt_rc_eq(&a.on_scroll_offset, on_scroll_offset)
        && opt_rc_eq(&a.selection_copy, selection_copy)
        && opt_rc_eq(&a.selection_copy_html, selection_copy_html)
        && opt_rc_eq(&a.on_selection_change, on_selection_change)
        && a.cursor == *cursor
        && a.press_scale == *press_scale
        && a.press_offset == *press_offset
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
        memo: _,
        cold,
        scale,
        flags,
        role,
        vis_flags,
        #[cfg(debug_assertions)]
        key_source: _,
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
        if let (Some(top), Some(bottom)) = (pt(bp.top), pt(bp.bottom)) {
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
        && (crate::cold::Cold::ptr_eq(&el.cold, cold) || same_el_cold(&el.cold, cold, expanded_virtual_root))
}

pub(in crate::runtime) fn inherited_for(
    parent: Option<usize>,
    nodes: &[Node],
    motion: Spring,
    in_row: RowLayout,
    scale: f32,
    foreground: Option<Color>,
) -> (InheritedFlatten, Option<Rc<(Anim, Anim)>>) {
    let parent_is_stack = parent.is_some_and(|p| nodes[p].growth.is_some());
    let instant_changes = parent.is_some_and(|p| nodes[p].instant_changes);
    let instant_entrances = parent.is_some_and(|p| nodes[p].instant_entrances);
    let inert = parent.is_some_and(|p| nodes[p].inert);
    let trace_namespace = parent.and_then(|p| nodes[p].trace_namespace);
    let hover_within = parent.and_then(|p| nodes[p].hover_within.clone());
    (
        InheritedFlatten {
            motion,
            in_row,
            parent_is_stack,
            instant_changes,
            instant_entrances,
            inert,
            selection_off: parent.is_some_and(|p| nodes[p].selection_off),
            flow: parent.map_or(crate::el::Flow::Ltr, |p| nodes[p].flow),
            directed: parent.is_some_and(|p| nodes[p].directed),
            trace_namespace,
            scale_bits: scale.to_bits(),
            foreground,
        },
        hover_within,
    )
}

fn path_matches(old_path: &str, parent_path: &str, key: Option<&str>, index: usize) -> bool {
    let tail = if parent_path.is_empty() {
        old_path
    } else {
        let Some(rest) = old_path.strip_prefix(parent_path).and_then(|r| r.strip_prefix('/')) else {
            return false;
        };
        rest
    };
    match key {
        Some(k) => !tail.contains('/') && super::path::segment_matches_key(tail, k),
        None => tail.strip_prefix('#').is_some_and(|n| !n.contains('/') && n.parse::<usize>().ok() == Some(index)),
    }
}

/// Whether freshly flattened virtual-row nodes can be reused across commits without breaking
/// secure-text, modal, anchor, aspect-fit, or non-virtual growth invariants.
pub(in crate::runtime) fn nodes_reusable(slice: &[Node]) -> bool {
    slice.iter().all(|n| {
        !n.is_secure()
            && !n.virtual_items
            && n.handlers.get().is_none_or(|h| h.modal.is_none())
            && n.cold.get().is_none_or(|c| {
                c.aspect_fit.is_none()
                    && c.above.is_none()
                    && (c.growth.is_none() || n.virtual_list)
            })
    })
}

#[allow(clippy::too_many_arguments)]
fn reuse_flattened_slice(
    flat: &FlattenedMemo,
    allow_rebase: bool,
    el: &El,
    parent: Option<usize>,
    parent_path: &str,
    index: usize,
    inherited: InheritedFlatten,
    hover_within: Option<Rc<(Anim, Anim)>>,
    taffy: &mut LayoutEngine,
    nodes: &mut Vec<Node>,
    ctx: &mut MemoFlattenCtx<'_>,
) -> Option<SlotId> {
    let end = flat.start.checked_add(flat.len)?;
    if flat.len == 0 || end > ctx.old_present_len || end > ctx.old_nodes.len() {
        return None;
    }
    let old_slice = &ctx.old_nodes[flat.start..end];
    if old_slice[0].is_moved_stub() || old_slice[0].path.is_empty() || old_slice[0].id != flat.root_id || old_slice[flat.len - 1].id != flat.last_id {
        return None;
    }
    // By value: a view that sets `hover_motion_within` above the memo builds a new pair each time.
    if flat.inherited != inherited || flat.hover_within.as_deref() != hover_within.as_deref() {
        return None;
    }
    if el.key != old_slice[0].key {
        return None;
    }
    if !old_slice.iter().all(|old| !old.is_moved_stub() && !old.path.is_empty() && taffy.can_reuse(old.id.0, old.taffy)) {
        return None;
    }
    // A picture that takes a side from its image's ratio keeps its layout only while the image
    // keeps that ratio: one still loading when it was flattened gets its size later.
    if !old_slice.iter().all(|old| old.cold.get().and_then(|c| c.pixel_aspect).is_none_or(|r| old.vis.pixels.as_ref().is_some_and(|p| super::flatten::pixel_ratio(p) == r))) {
        return None;
    }

    let old_root_path = old_slice[0].path.as_str();
    let same_path = path_matches(old_root_path, parent_path, el.key.as_deref(), index);
    if !same_path && !allow_rebase {
        return None;
    }
    let new_start = nodes.len();
    // Keep `old_nodes` intact (don't leave moved stubs) if a reused virtual row holds an input,
    // so `sync_requested_focus` and `apply` still see the prior commit's `old.input`.
    let has_input = old_slice.iter().any(|old| old.input.is_some());
    let moved = same_path && ctx.committing && !has_input;
    let root_taffy = old_slice[0].taffy;

    if moved {
        for k in 0..flat.len {
            let new_idx = new_start + k;
            let slot = &mut ctx.old_nodes[flat.start + k];
            taffy.reuse_slot(slot.taffy, new_idx as u32);
            let stub = Node::moved_stub(slot);
            let mut n = std::mem::replace(slot, stub);
            if !n.text.as_ref().is_some_and(|t| t.cold.live.is_some()) { n.text_layout = None; n.elided = None; n.clear_tabular_layout(); }
            n.clear_run_layout();
            n.scale_track = false;
            n.group_fade = false;
            n.virtual_mount = if k == 0 { el.flags.has(crate::el::ElFlags::VIRTUAL_MOUNT) } else { false };
            n.parent = if k == 0 { parent } else { n.parent.map(|p| new_start + (p - flat.start)) };
            n.target = [0.0; 4];
            n.local = MRect::ZERO;
            n.inset = [0.0; 4];
            nodes.push(n);
        }
    } else if same_path {
        for (k, old) in old_slice.iter().enumerate() {
            let new_idx = new_start + k;
            taffy.reuse_slot(old.taffy, new_idx as u32);
            let keep_live = old.text.as_ref().is_some_and(|t| t.cold.live.is_some());
            let mut n = Node {
                id: old.id,
                text_layout: if keep_live { old.text_layout.clone() } else { None },
                elided: if keep_live { old.elided } else { None },
                scale_track: false,
                group_fade: false,
                virtual_mount: if k == 0 { el.flags.has(crate::el::ElFlags::VIRTUAL_MOUNT) } else { false },
                parent: if k == 0 { parent } else { old.parent.map(|p| new_start + (p - flat.start)) },
                target: [0.0; 4],
                local: MRect::ZERO,
                inset: [0.0; 4],
                ..old.clone()
            };
            n.clear_run_layout();
            if !keep_live { n.clear_tabular_layout(); }
            nodes.push(n);
        }
    } else {
        let new_root_path = node_path(parent_path, el.key.as_deref(), index);
        let mut rebased = Vec::with_capacity(flat.len);
        for (k, old) in old_slice.iter().enumerate() {
            let path = if k == 0 {
                new_root_path.clone()
            } else {
                let tail = &old.path[old_root_path.len()..];
                let mut s = String::with_capacity(new_root_path.len() + tail.len());
                s.push_str(&new_root_path);
                s.push_str(tail);
                s
            };
            if ctx.path_ids.get(&path).is_some_and(|id| taffy.is_used_this_commit(id.0)) {
                return None;
            }
            rebased.push(path);
        }
        let mut new_ids = Vec::with_capacity(flat.len);
        for path in &rebased {
            let id = match ctx.path_ids.get(path.as_str()) {
                Some(&id) => id,
                None => {
                    let id = NodeId(*ctx.next_id);
                    *ctx.next_id += 1;
                    ctx.path_ids.insert(path.clone(), id);
                    id
                }
            };
            new_ids.push(id);
        }
        taffy.rekey_and_reuse_batch(
            old_slice
                .iter()
                .zip(new_ids.iter())
                .enumerate()
                .map(|(k, (old, new_id))| (old.id.0, new_id.0, old.taffy, (new_start + k) as u32)),
        );
        for (k, ((old, path), id)) in old_slice.iter().zip(rebased).zip(new_ids).enumerate() {
            let keep_live = old.text.as_ref().is_some_and(|t| t.cold.live.is_some());
            let mut n = Node {
                id,
                path,
                text_layout: if keep_live { old.text_layout.clone() } else { None },
                elided: if keep_live { old.elided } else { None },
                scale_track: false,
                group_fade: false,
                virtual_mount: if k == 0 { el.flags.has(crate::el::ElFlags::VIRTUAL_MOUNT) } else { false },
                parent: if k == 0 { parent } else { old.parent.map(|p| new_start + (p - flat.start)) },
                target: [0.0; 4],
                local: MRect::ZERO,
                inset: [0.0; 4],
                ..old.clone()
            };
            n.clear_run_layout();
            if !keep_live { n.clear_tabular_layout(); }
            nodes.push(n);
        }
    }

    if same_path {
        ctx.old_cursor = end;
    }
    // `flat` already lives in `committed` / `committed_lists`; `commit_flattened` rebases it
    // (and any nested memos inside it) in place from this `ReusedSpan` without re-inserting it.
    ctx.reused.push(ReusedSpan {
        new_start,
        old_start: flat.start,
        len: flat.len,
        same_path,
        moved,
    });
    Some(root_taffy)
}

#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn try_reuse_memo(
    el: &El,
    parent: Option<usize>,
    parent_path: &str,
    index: usize,
    motion: Spring,
    in_row: RowLayout,
    scale: f32,
    taffy: &mut LayoutEngine,
    nodes: &mut Vec<Node>,
    ctx: &mut MemoFlattenCtx<'_>,
) -> Option<SlotId> {
    let built = el.memo_built()?;
    if !built.reusable || !same_root_el(el, built, false) {
        return None;
    }
    let flat = ctx.committed.get(&built.id)?;
    let (inherited, hover_within) = inherited_for(parent, nodes, motion, in_row, scale, ctx.foreground);
    reuse_flattened_slice(flat, !built.has_path_bind, el, parent, parent_path, index, inherited, hover_within, taffy, nodes, ctx)
}

#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn try_reuse_virtual_list(
    el: &El,
    list_id: u64,
    parent: Option<usize>,
    parent_path: &str,
    index: usize,
    motion: Spring,
    in_row: RowLayout,
    scale: f32,
    taffy: &mut LayoutEngine,
    nodes: &mut Vec<Node>,
    ctx: &mut MemoFlattenCtx<'_>,
) -> Option<SlotId> {
    let flat = ctx.committed_lists.get(&list_id)?;
    let (inherited, hover_within) = inherited_for(parent, nodes, motion, in_row, scale, ctx.foreground);
    reuse_flattened_slice(flat, false, el, parent, parent_path, index, inherited, hover_within, taffy, nodes, ctx)
}

/// Puts `moved` slices and individually taken paths back into `old_nodes` with their pre-pass
/// geometry and flags before a virtual-window retry or a layout-read, focus or caret re-measure.
pub(in crate::runtime) fn restore_moved_nodes(
    old_nodes: &mut [Node],
    nodes: &mut [Node],
    reused: &[ReusedSpan],
    taken_paths: &[(u32, u32)],
) {
    for &(oi, ni) in taken_paths {
        old_nodes[oi as usize].path = std::mem::take(&mut nodes[ni as usize].path);
    }
    for span in reused.iter().filter(|s| s.moved) {
        for k in 0..span.len {
            let stub = &old_nodes[span.old_start + k];
            let n = &mut nodes[span.new_start + k];
            n.parent = stub.parent;
            n.target = stub.target;
            n.local = stub.local;
            n.inset = stub.inset;
            n.scale_track = stub.scale_track;
            n.group_fade = stub.group_fade;
            n.text_layout = None;
            n.elided = None;
            n.clear_run_layout();
            n.clear_tabular_layout();
            std::mem::swap(&mut old_nodes[span.old_start + k], n);
        }
    }
}

impl crate::memo::MemoCache {
    /// Updates flattened subtree spans once `apply` installs `nodes` (`0..present_len`).
    /// `None` when `relayout` reused the previous commit's node array in place.
    pub(crate) fn commit_flattened(
        &mut self,
        nodes: &[Node],
        present_len: usize,
        pending: Option<Vec<PendingFlat>>,
        mut reused: Vec<ReusedSpan>,
        mut taken_paths: Vec<(u32, u32)>,
    ) {
        self.present_len = present_len;
        taken_paths.clear();
        self.taken_paths_scratch = taken_paths;
        let Some(mut pending) = pending else {
            reused.clear();
            self.reused_scratch = reused;
            return;
        };
        // Reused memos, virtual lists, and nested memos inside them stay live at their rebased
        // index. `reused` spans are pairwise disjoint in `old_start..old_start + len` (each old
        // slot is claimed at most once per commit), so sorting by `old_start` (skipped when
        // already ordered) turns lookup into O(log R) binary search instead of an O(N * R) scan.
        if !self.flattened.is_empty() || !self.flattened_lists.is_empty() {
            if reused.iter().any(|s| s.len == 0) {
                reused.retain(|s| s.len > 0);
            }
            if reused.is_empty() {
                self.flattened.clear();
                self.flattened_lists.clear();
            } else {
                if !reused.windows(2).all(|w| w[0].old_start + w[0].len <= w[1].old_start) {
                    reused.sort_unstable_by_key(|s| s.old_start);
                }
                debug_assert!(reused.windows(2).all(|w| w[0].old_start + w[0].len <= w[1].old_start));
                let rebase = |map: &mut crate::runtime::HashMap<u64, FlattenedMemo>| {
                    if map.is_empty() {
                        return;
                    }
                    map.retain(|_, flat| {
                        let idx = reused.partition_point(|s| s.old_start <= flat.start);
                        if idx == 0 {
                            return false;
                        }
                        let span = &reused[idx - 1];
                        if flat.start + flat.len > span.old_start + span.len {
                            return false;
                        }
                        if span.new_start != span.old_start {
                            flat.start = span.new_start + (flat.start - span.old_start);
                        }
                        if !span.same_path {
                            flat.root_id = nodes[flat.start].id;
                            flat.last_id = nodes[flat.start + flat.len - 1].id;
                        }
                        true
                    });
                };
                rebase(&mut self.flattened);
                rebase(&mut self.flattened_lists);
            }
        }
        for p in pending.drain(..) {
            if p.len == 0 || p.start + p.len > present_len {
                continue;
            }
            let target = if p.is_list { &mut self.flattened_lists } else { &mut self.flattened };
            target.insert(
                p.built_id,
                FlattenedMemo {
                    start: p.start,
                    len: p.len,
                    root_id: nodes[p.start].id,
                    last_id: nodes[p.start + p.len - 1].id,
                    inherited: p.inherited,
                    hover_within: p.hover_within,
                },
            );
        }
        reused.clear();
        self.pending_scratch = pending;
        self.reused_scratch = reused;
    }

    /// Rebases flattened subtree indices after `prune_exited` compacts `self.nodes`.
    pub(crate) fn on_prune(&mut self, remap: &[Option<usize>]) {
        self.present_len = remap
            .get(..self.present_len.min(remap.len()))
            .map_or(0, |s| s.iter().filter(|r| r.is_some()).count());
        let rebase = |map: &mut crate::runtime::HashMap<u64, FlattenedMemo>| {
            map.retain(|_, flat| {
                let Some(new_start) = remap.get(flat.start).copied().flatten() else {
                    return false;
                };
                let Some(new_last) = remap.get(flat.start + flat.len - 1).copied().flatten() else {
                    return false;
                };
                if new_last + 1 != new_start + flat.len {
                    return false;
                }
                flat.start = new_start;
                true
            });
        };
        rebase(&mut self.flattened);
        rebase(&mut self.flattened_lists);
    }
}

#[cfg(test)]
#[path = "../memo_reuse_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "../memo_reuse_live_text_tests.rs"]
mod live_text_tests;
#[cfg(test)]
#[path = "../memo_reuse_scaling_tests.rs"]
mod scaling_tests;
