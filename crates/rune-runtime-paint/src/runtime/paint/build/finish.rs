//! Frame paint setup, per-node post-primitive inheritance/hit registration, and frame teardown.
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

#[doc(hidden)] pub mod cold;
#[doc(hidden)] pub mod frame;
#[doc(hidden)] pub use frame::StickyFrameTable;

#[cfg(feature = "media")]
#[doc(hidden)] pub type VideoClock = crate::native_surface::Clock;
#[cfg(not(feature = "media"))]
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct VideoClock;

/// Resets `PaintState::in_paint_build` on unwind or early return so a panicked paint cannot trap
/// subsequent caret-blink wakeups in the deferred slot.
#[doc(hidden)] pub struct PaintBuildGuard(Option<std::rc::Rc<std::cell::Cell<bool>>>);

impl PaintBuildGuard {
    #[inline]
    pub(super) fn enter(flag: &std::rc::Rc<std::cell::Cell<bool>>) -> Self {
        flag.set(true);
        Self(Some(std::rc::Rc::clone(flag)))
    }
    #[inline]
    pub(super) fn none() -> Self { Self(None) }
}

impl Drop for PaintBuildGuard {
    #[inline]
    fn drop(&mut self) {
        if let Some(flag) = self.0.take() { flag.set(false); }
    }
}

#[doc(hidden)] pub struct PaintFrameInit {
    #[doc(hidden)] pub video_clock: VideoClock,
    #[doc(hidden)] pub video_signature: u64,
    #[doc(hidden)] pub n_nodes: usize,
    #[doc(hidden)] pub sel_ranges: paint_state::PooledRanges,
    #[doc(hidden)] pub mark_ranges: paint_state::PooledRanges,
    #[doc(hidden)] pub now: f64,
    #[doc(hidden)] pub vp: [f32; 4],
    #[doc(hidden)] pub glyph_count: usize,
    #[doc(hidden)] pub ambient: Option<f64>,
    #[doc(hidden)] pub layers: Vec<(usize, usize, usize)>,
    #[doc(hidden)] pub paint_state_hash: u64,
    #[doc(hidden)] pub flying: bool,
    #[doc(hidden)] pub tree_order: bool,
    #[doc(hidden)] pub default_ring: Option<usize>,
    #[doc(hidden)] pub build_guard: PaintBuildGuard,
    #[doc(hidden)] pub active_cache: Option<ActiveCache>,
}

#[doc(hidden)] pub struct NodeFinish<'a> {
    #[doc(hidden)] pub i: usize,
    #[doc(hidden)] pub n_nodes: usize,
    #[doc(hidden)] pub s: f32,
    #[doc(hidden)] pub p: &'a rune_motion::Presented,
    #[doc(hidden)] pub pinh: &'a Inh,
    #[doc(hidden)] pub pinh_clip: [f32; 4],
    #[doc(hidden)] pub pcold_buf: Option<&'a InhCold>,
    #[doc(hidden)] pub parent_cold: u32,
    #[doc(hidden)] pub parent_clip_id: u16,
    #[doc(hidden)] pub first_instance: usize,
    #[doc(hidden)] pub primitive_start: usize,
    #[doc(hidden)] pub surface_start: usize,
    #[doc(hidden)] pub faded_slot: Option<usize>,
    #[doc(hidden)] pub text_start: Option<usize>,
    #[doc(hidden)] pub border_inset: [f32; 4],
    #[doc(hidden)] pub glyphs_clear: bool,
    #[doc(hidden)] pub r: [f32; 4],
    #[doc(hidden)] pub r_exact: [f32; 4],
    #[doc(hidden)] pub r_paint_exact: [f32; 4],
    #[doc(hidden)] pub rect_pt: [f32; 4],
    #[doc(hidden)] pub screen_r: [f32; 4],
    #[doc(hidden)] pub sc: f32,
    #[doc(hidden)] pub scale_target: f32,
    #[doc(hidden)] pub scale_lands_at_one: bool,
    #[doc(hidden)] pub p_scale_tracked: bool,
    #[doc(hidden)] pub unscaled: bool,
    #[doc(hidden)] pub can_snap: bool,
    #[doc(hidden)] pub gliding: bool,
    #[doc(hidden)] pub pos_gliding: bool,
    #[doc(hidden)] pub steps: bool,
    #[doc(hidden)] pub snap_disabled: bool,
    #[doc(hidden)] pub opens_snap_layer: bool,
    #[doc(hidden)] pub snap_layer: u32,
    #[doc(hidden)] pub snap_rest: Option<pixel_snap::Parent>,
    #[doc(hidden)] pub off_d_rest: [f32; 2],
    #[doc(hidden)] pub un_snapped_offset: bool,
    #[doc(hidden)] pub direct_shape_turn: Option<(f32, [f32; 2])>,
    #[doc(hidden)] pub clip: [f32; 4],
    #[doc(hidden)] pub fade: [f32; 4],
    #[doc(hidden)] pub fade_origin: [f32; 4],
    #[doc(hidden)] pub rounded: Option<([f32; 4], [f32; 4])>,
    #[doc(hidden)] pub own_round: Option<([f32; 4], [f32; 4])>,
    #[doc(hidden)] pub layer_round: Option<([f32; 4], [f32; 4])>,
    #[doc(hidden)] pub hit_clip: [f32; 4],
    #[doc(hidden)] pub hit_fade: [f32; 4],
    #[doc(hidden)] pub hit_origin: [f32; 4],
    #[doc(hidden)] pub mark: u32,
    #[doc(hidden)] pub o: f32,
    #[doc(hidden)] pub effective_opacity: f32,
    #[doc(hidden)] pub hit_opacity: f32,
    #[doc(hidden)] pub kids_fade: f32,
    #[doc(hidden)] pub group: f32,
    #[doc(hidden)] pub hover_owner: bool,
    #[doc(hidden)] pub group_hidden: bool,
    #[doc(hidden)] pub pressed: f32,
    #[doc(hidden)] pub press_to: Option<Color>,
    #[doc(hidden)] pub press_k: f32,
    #[doc(hidden)] pub press_xy: Option<[f32; 2]>,
    #[doc(hidden)] pub press_anchor: [f32; 2],
    #[doc(hidden)] pub hit_press_off: [f32; 2],
    #[doc(hidden)] pub press_off_by: [f32; 2],
    #[doc(hidden)] pub anchor: [f32; 2],
    #[doc(hidden)] pub anchor_to: [f32; 2],
    #[doc(hidden)] pub exact_anchor: Option<[f64; 2]>,
    #[doc(hidden)] pub blur: f32,
    #[doc(hidden)] pub m: f32,
    #[doc(hidden)] pub visible: bool,
    #[doc(hidden)] pub isolate: bool,
    #[doc(hidden)] pub in_cache: bool,
    #[doc(hidden)] pub open_cache: bool,
    #[doc(hidden)] pub skip_paint: bool,
    #[doc(hidden)] pub is_flight: bool,
    #[doc(hidden)] pub raised: bool,
    #[doc(hidden)] pub own_scale_moving: bool,
    #[doc(hidden)] pub scale_motion: ScaleMotion,
    #[doc(hidden)] pub cover: Option<(f32, [f32; 2])>,
    #[doc(hidden)] pub own_turn: Option<crate::render::LayerTransform>,
    #[doc(hidden)] pub node_turn: Option<Turn>,
    #[doc(hidden)] pub turn_index: u32,
    #[doc(hidden)] pub growth_bottom: Option<f32>,
    #[doc(hidden)] pub unclamped_r3: f32,
    #[doc(hidden)] pub in_open_layer: bool,
    #[doc(hidden)] pub own_faded: bool,
    #[doc(hidden)] pub loop_drawn: bool,
    #[doc(hidden)] pub layers: &'a mut Vec<(usize, usize, usize)>,
}

impl PaintBuildFinishCoreExt for RuntimeCore {
    #[inline]
    fn finish_node_paint(&mut self, d: NodeFinish<'_>) {
        let NodeFinish {
            i, n_nodes, s, p, pinh, pinh_clip, pcold_buf, parent_cold, parent_clip_id, first_instance, primitive_start,
            surface_start, faded_slot, text_start, border_inset, glyphs_clear, r, r_exact, r_paint_exact, rect_pt,
            screen_r, sc, scale_target, scale_lands_at_one, p_scale_tracked, unscaled, can_snap, gliding, pos_gliding, steps,
            snap_disabled, opens_snap_layer, snap_layer, snap_rest, off_d_rest, un_snapped_offset,
            direct_shape_turn, mut clip, mut fade, mut fade_origin, mut rounded, own_round, layer_round, mut hit_clip,
            mut hit_fade, mut hit_origin, mark, o, effective_opacity, hit_opacity, kids_fade,
            group, hover_owner, group_hidden, pressed, press_to, press_k, press_xy, press_anchor,
            hit_press_off, press_off_by, anchor, anchor_to, exact_anchor, blur, m, visible, isolate, in_cache,
            open_cache, skip_paint, is_flight, raised, own_scale_moving, scale_motion, cover,
            own_turn, node_turn, turn_index, growth_bottom, unclamped_r3, in_open_layer, own_faded, loop_drawn, layers,
        } = d;
            let (eff_brightness, smart_invert_exempt, eff_color_matrix, eff_font_smoothing) = {
                let pc = pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh));
                let (b, si, cm) = self.node_eff_color_filters(i, pc);
                let fs = self.tree.node(i).vis.cold.rare_extra_get().and_then(|e| e.font_smoothing).or(pc.font_smoothing);
                (b, si, cm, fs)
            };
            if (eff_brightness - 1.0).abs() > 1e-6 || eff_color_matrix.is_some() {
                self.apply_node_color_filters_cold(i, first_instance, eff_brightness, eff_color_matrix);
            }
            if self.paint.keep.or_init().cycles.has_open_cycle() {
                self.paint.keep.or_insert().cycles.observe_node(i, self.paint.node_animated_icon);
            }
            let final_hit_opacity = hit_opacity * kids_fade;
            if final_hit_opacity != effective_opacity {
                self.paint.keep.or_insert().cycles.sync_leaf_hit_scale(i, effective_opacity, final_hit_opacity);
            }
            let has_fade =
                (fade[0].to_bits() | fade[1].to_bits() | fade[2].to_bits() | fade[3].to_bits()) != 0;
            #[cfg(debug_assertions)]
            if !has_fade && self.instances.len() > first_instance {
                debug_assert!(
                    self.instances[first_instance..].iter().all(|inst| inst.fade == [0; 4]),
                    "zero-fade node emitted an instance with non-zero fade"
                );
            }
            if has_fade
                || text_start.is_some()
                || rounded.is_some()
                || layer_round.is_some()
                || faded_slot.is_some()
            {
                self.apply_node_post_paint_clips_cold(
                    i, first_instance, primitive_start, surface_start, faded_slot, text_start,
                    glyphs_clear, r, r_paint_exact, sc, clip, fade, fade_origin, rounded, layer_round, has_fade,
                );
            }
            if let Some(matrix) = eff_color_matrix && self.tree.node(i).vis.pixels.is_some() {
                self.wrap_untinted_image_color_matrix_cold(i, first_instance, text_start, matrix, smart_invert_exempt);
            }
            if self.paint.spatial.has_open() {
                if self.paint.spatial.active_rigid_sid().is_some() && (off_d_rest != [0.0; 2] || pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh)).in_scroll) {
                    self.paint.spatial.mark_active_rigid_spilled();
                    self.disable_keep_for_spatial_retry();
                } else {
                    let layer_blocked = (in_open_layer || !layers.is_empty() || isolate)
                        && !super::layers::open_layers_spatial_foldable(&self.paint.spatial, &self.instances, layers, self.surfaces.len());
                    let blocked = layer_blocked || in_cache || open_cache || own_turn.is_some() || turn_index != 0 || is_flight || raised;
                    #[cfg(debug_assertions)]
                    if blocked && !self.paint.spatial.needs_retry {
                        if !is_flight {
                            let culprit = if layer_blocked && !in_cache && !open_cache && own_turn.is_none() && turn_index == 0 && !raised {
                                layers.last().map_or(i, |&(o, ..)| o)
                            } else {
                                i
                            };
                            let n = self.tree.node(culprit);
                            let reason = if in_cache || open_cache {
                                "`El::cache`"
                            } else if own_turn.is_some() || turn_index != 0 {
                                "a rotation or transform"
                            } else if raised {
                                "a raised element"
                            } else {
                                spatial::spill_warn::describe_layer_spill(n)
                            };
                            let culprit_id = n.id;
                            self.paint.spatial.mark_active_spilled_for(culprit_id, reason);
                        }
                        self.spill_active_spatial();
                    }
                    self.tag_spatial_node_instances(i, first_instance, blocked);
                }
            }
            if self.track_marks {
                if mark != 0 && self.instances.len() > self.marks.len() {
                    self.paint.has_compositor_markers = true;
                }
                self.marks.resize(self.instances.len(), mark);
            }
            if self.tree.has_versioned_shapes() {
                self.finish_versioned_shape_slot(i, eff_brightness, eff_color_matrix, fade, fade_origin, clip, rounded.map(|(_, rad)| rad), layer_round, mark, isolate, own_faded, in_open_layer);
            }
            #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
            if self
                .paint
                .keep
                .get()
                .is_some_and(|k| k.pending_direct_fill.is_some())
            {
                let direct_ok = !isolate
                    && !own_faded
                    && !in_open_layer
                    && !in_cache
                    && !skip_paint
                    && !is_flight
                    && !raised
                    && !opens_snap_layer
                    && snap_layer == 0
                    && own_turn.is_none()
                    && turn_index == 0
                    && cover.is_none()
                    && p.mask.is_none()
                    && !self.paint.node_animated_icon
                    && (eff_brightness - 1.0).abs() <= 1e-6
                    && eff_color_matrix.is_none();
                self.finish_direct_fill_slot(i, direct_ok);
            }
            #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
            if self.paint.fast.get().is_some_and(|f| {
                f.pending_live_text.is_some()
                    || (!f.live_text_slots.is_empty()
                        && self.tree.node(i).text().is_some_and(|t| t.cold.get().is_some_and(|c| c.live.is_some())))
            }) {
                let lt_ok = !isolate && !own_faded && !in_open_layer && !in_cache && !skip_paint
                    && !is_flight && !raised && !opens_snap_layer && snap_layer == 0
                    && own_turn.is_none() && turn_index == 0 && cover.is_none() && p.mask.is_none()
                    && !self.paint.node_animated_icon && layer_round.is_none() && faded_slot.is_none()
                    && (eff_brightness - 1.0).abs() <= 1e-6 && eff_color_matrix.is_none();
                self.finish_live_text_slot(i, lt_ok, paint_content::live_text::LiveTextPost {
                    r, r_paint_exact, sc, clip, fade, fade_origin, rounded, mark,
                });
            }
            let pre_child_clip = clip;
            let child_round = border_paint::apply_border_child_clip(r, own_round, border_inset, &mut clip, &mut rounded);
            let outer_fade = (fade, fade_origin);
            let n = self.tree.node(i);
            let own_child_fade = if n.vis.cold.get().is_some_and(|c| c.clip.is_some())
                || n.scroll.is_some()
                || n.collapsing()
                || self.paint.row_mask_at(i) >= 0.0
                || rounded.is_some()
            {
                self.apply_child_clip_or_fold_cold(
                    i, s, p, r, r_paint_exact, rect_pt, sc, unscaled, o, effective_opacity,
                    in_cache, skip_paint, loop_drawn, &mut clip, &mut fade, &mut fade_origin, &mut rounded, layers,
                )
            } else {
                [0.0f32; 4]
            };
            let n = self.tree.node(i);
            let (mut scale, mut anchor, mut anchor_to, mut dx, mut dy) = (sc, anchor, anchor_to, pinh.dx, pinh.dy);
            let snap_off = snap_disabled || (turn_index != 0 && !node_turn.is_some_and(|t| t.axis_aligned_scale));
            let mut next_rigid = pinh.rigid;
            let origin_contain = match n.vis.cold.rare_extra_get().and_then(|e| e.paint_contain) {
                Some(crate::el::PaintContain::Origin(o)) => Some(o),
                _ => None,
            };
            let is_scroll = n.scroll.is_some() || n.scroll_axes.x();
            let needs_cold_setup = origin_contain.is_some() || is_scroll || n.growth.is_some() || open_cache;
            let nested_fade = self.paint.spatial.has_open()
                && (spatial::has_nonzero_fade(fade) || spatial::has_nonzero_fade(own_child_fade))
                && self.paint.spatial.has_soft_fade(self.paint.spatial.cur_sid());
            if self.paint.spatial.has_open()
                && ((!layers.is_empty() && !super::layers::open_layers_spatial_foldable(&self.paint.spatial, &self.instances, layers, self.surfaces.len()))
                    || (nested_fade && (!is_scroll || !self.paint.spatial.frame_enabled)))
            {
                #[cfg(debug_assertions)]
                {
                    let (culprit, reason) = if nested_fade && (!is_scroll || !self.paint.spatial.frame_enabled) {
                        (i, "a nested soft-edge fade")
                    } else {
                        let o = layers.last().map_or(i, |&(o, ..)| o);
                        (o, spatial::spill_warn::describe_layer_spill(self.tree.node(o)))
                    };
                    let culprit_id = self.tree.node(culprit).id;
                    self.paint.spatial.mark_active_spilled_for(culprit_id, reason);
                }
                self.spill_active_spatial();
            }
            let pre_offset = (dx, dy, next_rigid);
            let mut next_cold_opt = if needs_cold_setup {
                Some(self.setup_node_inh_cold(
                    i, s, p, pinh, pcold_buf, origin_contain, open_cache, sc, unscaled && !snap_off, r_exact, rect_pt,
                    &mut dx, &mut dy, &mut next_rigid,
                ))
            } else {
                None
            };
            let mut opened_spatial = self.paint.spatial.is_owner_of_top(i);
            if self.paint.spatial.frame_enabled && is_scroll {
                let vp_bot = if self.paint.spatial.active_rigid_sid().is_some() { self.scene_presented_at(i, self.tree.node(i).id).map_or_else(|| p.rect.edges()[3], |pr| pr.rect.edges()[3]) } else { p.rect.edges()[3] };
                let did_open = self.try_open_scroll_spatial_scope(super::spatial_scope::SpatialScrollArgs {
                    i, s, r, presented_bottom_pt: vp_bot, sc, anchor, anchor_to, turn_index, snap_off,
                    has_own_turn: own_turn.is_some(), has_cover: cover.is_some(), has_origin_contain: origin_contain.is_some(),
                    in_cache, open_cache, skip_paint, is_flight, raised, loop_drawn, pinh, pcold_buf,
                    next_cold: next_cold_opt.as_mut(), layers: &*layers, pre_offset, dx: &mut dx, dy: &mut dy,
                    next_rigid: &mut next_rigid, clip: &mut clip, hit_clip: &mut hit_clip, fade: &mut fade,
                    fade_origin: &mut fade_origin, hit_fade: &mut hit_fade, hit_origin: &mut hit_origin,
                    rounded: &mut rounded, outer_fade,
                });
                if !did_open && nested_fade && self.paint.spatial.has_open() { self.spill_active_spatial(); }
                if !did_open && self.paint.spatial.active_rigid_sid().is_some() { self.paint.spatial.mark_active_rigid_spilled(); self.disable_keep_for_spatial_retry(); }
                opened_spatial |= did_open;
            }
            let (mut cover_offset, mut outer, pc_fade, pc_fade_origin) = {
                let pc = pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh));
                (pc.cover, pc.outer, pc.fade, pc.fade_origin)
            };
            let scale_motion = if cover.is_some() { ScaleMotion::Moving } else { scale_motion };
            if let Some((k, c)) = cover {
                Self::apply_node_cover_cold(
                    k, c, p.rect, pinh.dy, pinh_clip, r, rect_pt, pc_fade, pc_fade_origin,
                    &mut clip, &mut hit_clip, &mut scale, &mut anchor, &mut anchor_to,
                    &mut dx, &mut dy, &mut cover_offset, &mut outer,
                );
            }
            if self.paint.is_snapshot() { self.paint.snapshot_push_child_clip(i, self.tree.node(i).key.as_deref(), pre_child_clip, clip, child_round, own_child_fade, skip_paint, effective_opacity, s); }
            let full_clip = intersect(hit_clip, clip);
            inherit_fade(&mut hit_fade, &mut hit_origin, full_clip, fade_origin, fade);
            if node_turn.is_some() {
                self.store_unturned_drawn_cold(i, n_nodes, r, s, direct_shape_turn.is_some(), full_clip);
            }
            let n = self.tree.node(i);
            let pcold = pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh));
            let pc_group_rect = pcold.group_rect;
            let pc_snap_parent_left_moving = pcold.snap_parent.is_some_and(|sp| sp.left_moving());
            let group_rect = if hover_owner {
                if !group_hidden { rect_pt } else { intersect(rect_pt, pc_group_rect) }
            } else { pc_group_rect };
            let target_opacity_hidden = pcold.target_opacity_hidden
                || ((effective_opacity > 0.001 || hit_opacity > 0.001)
                    && (n.vis.opacity <= 0.001
                        || n.vis.cold.get().is_some_and(|vc| vc.layer_opacity <= 0.001))
                    && tree_has_any_child(&self.tree, &self.scene, i, None));
            let held_moving = pinh.held_moving() || own_scale_moving || cover.is_some();
            let next_screen_units = n.vis.resolve_screen_units(pcold.screen_units);
            let next_snap_parent = snap_rest.filter(|_| {
                cover.is_none()
                    && next_rigid == pinh.rigid
                    && next_cold_opt.as_ref().is_none_or(|nc| {
                        nc.rigid_corr == pcold.rigid_corr
                            && nc.rigid_gliding == pcold.rigid_gliding
                            && nc.snap_phase == pcold.snap_phase
                            && nc.snap_phase_err == pcold.snap_phase_err
                            && nc.snap_phase_exact == pcold.snap_phase_exact
                            && nc.snap_shift_int == pcold.snap_shift_int
                            && nc.scroll_dy_err == pcold.scroll_dy_err
                            && nc.scroll_rigid_err == pcold.scroll_rigid_err
                            && nc.in_scroll == pcold.in_scroll
                    })
                    && pixel_snap::frames(&n.vis)
                    && tree_has_any_child(&self.tree, &self.scene, i, None)
            });
            let fast_cold_base = next_cold_opt.is_none() && cover.is_none() && pcold_buf.is_none() && pinh.cold == parent_cold;
            let keep_default_cold = fast_cold_base
                && parent_cold == 0
                && next_snap_parent.is_none()
                && kids_fade == 1.0
                && hit_fade == [0.0; 4]
                && hit_origin == NO_CLIP
                && fade == [0.0; 4]
                && fade_origin == NO_CLIP
                && rounded.is_none()
                && anchor == [0.0; 2]
                && anchor_to == [0.0; 2]
                && exact_anchor.is_none()
                && blur == 0.0
                && eff_brightness == 1.0
                && eff_color_matrix.is_none()
                && !smart_invert_exempt
                && eff_font_smoothing.is_none()
                && pressed == 0.0
                && press_to.is_none()
                && group_rect == inh::DEFAULT_GROUP_RECT
                && !group_hidden
                && !target_opacity_hidden
                && scale == 1.0
                && scale_target == 1.0
                && scale_lands_at_one
                && press_off_by == [0.0; 2]
                && off_d_rest == [0.0; 2]
                && snap_layer == 0
                && growth_bottom.is_none()
                && next_screen_units == crate::el::ScreenScale::NONE;
            let same_snap_parent = next_snap_parent == pcold.snap_parent;
            let same_or_cleared_snap_parent = !keep_default_cold
                && fast_cold_base
                && parent_cold != 0
                && pcold.clip_spill.is_none()
                && (same_snap_parent || (next_snap_parent.is_none() && pcold.snap_parent.is_some()))
                && kids_fade == pcold.first_fade
                && hit_fade == pcold.fade
                && hit_origin == pcold.fade_origin
                && fade == pcold.paint_fade
                && fade_origin == pcold.paint_fade_origin
                && rounded == pcold.rounded
                && anchor == pcold.anchor
                && anchor_to == pcold.anchor_to
                && match exact_anchor {
                    Some([a, at]) => pcold.has_exact_anchor && a == pcold.exact_anchor_y && at == pcold.exact_anchor_to_y,
                    None => !pcold.has_exact_anchor,
                }
                && blur == pcold.blur
                && eff_brightness == pcold.brightness
                && eff_color_matrix == pcold.color_matrix
                && smart_invert_exempt == pcold.smart_invert_exempt
                && eff_font_smoothing == pcold.font_smoothing
                && pressed == pcold.pressed
                && press_to == pcold.press_to
                && group_rect == pc_group_rect
                && group_hidden == pcold.group_hidden
                && target_opacity_hidden == pcold.target_opacity_hidden
                && (scale_motion != ScaleMotion::Still || (scale, anchor, anchor_to) == pcold.still)
                && (held_moving || (scale, anchor, anchor_to) == pcold.held)
                && scale_target == pcold.scale_target
                && scale_lands_at_one == pcold.scale_lands_at_one
                && press_off_by == pcold.press_off_by
                && off_d_rest == pcold.snap_offset
                && snap_layer == pcold.snap_layer
                && growth_bottom == pcold.growth_bottom
                && next_screen_units == pcold.screen_units;
            let (clip_id, cold_idx) = if keep_default_cold
                && let Some(cid) = inh::store_inh_clips_inline(&mut self.paint.inh_clips, parent_clip_id, full_clip, clip)
            {
                (cid, 0)
            } else if same_or_cleared_snap_parent
                && let Some(cid) = inh::store_inh_clips_inline(&mut self.paint.inh_clips, parent_clip_id, full_clip, clip)
            {
                let cidx = if same_snap_parent {
                    parent_cold
                } else if let Some((cached_parent, cleared_idx)) = self.paint.cleared_snap_parent_cold
                    && cached_parent == parent_cold
                {
                    cleared_idx
                } else {
                    let mut nc = *pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh));
                    nc.snap_parent = None;
                    let hint = match self.paint.cleared_snap_parent_cold {
                        Some((_, prev_cleared)) if prev_cleared != 0 => prev_cleared,
                        _ => parent_cold,
                    };
                    let cleared_idx = inh::store_inh_cold_in(&mut self.paint.inh_cold, hint, &nc, true);
                    self.paint.cleared_snap_parent_cold = Some((parent_cold, cleared_idx));
                    cleared_idx
                };
                (cid, cidx)
            } else {
                self.store_slow_inh_cold(cold::SlowInhColdArgs {
                    pinh,
                    pcold_buf,
                    parent_cold,
                    parent_clip_id,
                    next_cold_opt,
                    full_clip,
                    clip,
                    kids_fade,
                    hit_fade,
                    hit_origin,
                    fade,
                    fade_origin,
                    rounded,
                    outer,
                    anchor,
                    anchor_to,
                    exact_anchor,
                    blur,
                    eff_brightness,
                    eff_color_matrix,
                    smart_invert_exempt,
                    eff_font_smoothing,
                    cover_offset,
                    pressed,
                    press_to,
                    group_rect,
                    group_hidden,
                    target_opacity_hidden,
                    scale,
                    scale_motion,
                    held_moving,
                    cover_some: cover.is_some(),
                    scale_target,
                    scale_lands_at_one,
                    press_off_by,
                    off_d_rest,
                    snap_layer,
                    growth_bottom,
                    next_screen_units,
                    next_snap_parent,
                })
            };
            let next_hit_opacity = hit_opacity * kids_fade;
            let mod_id = if o.to_bits() == 1.0f32.to_bits()
                && next_hit_opacity.to_bits() == 1.0f32.to_bits()
                && scale.to_bits() == 1.0f32.to_bits()
                && group.to_bits() == 0.0f32.to_bits()
                && mark == 0
                && turn_index == 0
            {
                0
            } else {
                self.paint.store_inh_mod(pinh.mod_id, inh::InhMod {
                    paint_opacity: o,
                    hit_opacity: next_hit_opacity,
                    scale,
                    group,
                    mark,
                    turn: turn_index,
                })
            };
            self.paint.inh_scratch[i] = Inh {
                opacity: effective_opacity,
                dx,
                dy,
                rigid: next_rigid,
                cold: cold_idx,
                mod_id,
                clip_id,
                scale_motion,
                flags: Inh::pack_flags(
                    held_moving,
                    p_scale_tracked && cover.is_none(),
                    in_cache,
                    skip_paint,
                    false,
                    snap_off,
                    steps,
                    pinh.snap_shifted() || un_snapped_offset,
                ),
            };
            // Shown only under its group's hover, it takes presses where the pointer hovers the
            // group: a press in the same frame as the move that reveals it finds it, as a page's
            // `:hover` applies before the press does. Entering elements on frame 0 keep `rect_pt`.
            let (hit_opacity, hit_rect) = if effective_opacity > 0.001 { (effective_opacity, rect_pt) }
                else if group_hidden { (hit_opacity, intersect(rect_pt, pc_group_rect)) }
                else { (hit_opacity, rect_pt) };
            if !self.paint.is_masked_snapshot_pass() {
                self.register_node_hits(i, pinh_clip, (hit_opacity, visible), hit_rect, (press_k, press_xy, press_anchor, hit_press_off));
            }
            if self.tree.has_sticky {
                self.finish_sticky_fade_cold(i, s, first_instance, faded_slot);
            }
            if !self.paint.is_masked_snapshot_pass() {
                if matches!(self.paint.node_image, paint_keep::NodeImage::Unkeepable) {
                    self.paint.fast.or_insert().had_unkeepable_image = true;
                }
                // Do not keep nodes inside an `El::rotate` layer: `Inh::turn` hashes a per-frame
                // `turn_scratch` index (not its affine matrix), and `keep_copy` does not restore
                // `unturned_drawn`. Inside a scaled layer that has come to rest on the grid
                // (`to == 1.0`, no fading rest correction, `ScaleMotion::Still`, no active glide), a
                // box snaps purely from its own rect and layer state, so it can be kept and copied in
                // place while that layer holds steady (`keep_or_paint`). Guard `press_off_by` and
                // `pixel_snap.node_gliding` alongside `pos_gliding` because `.motion_snaps()` clears
                // `pos_gliding` while `build.rs` still feeds offset motion into `pixel_snap.snapped`.
                let snap_kept = snap_layer == 0
                    || (scale_motion == ScaleMotion::Still
                        && !pos_gliding
                        && press_off_by == [0.0; 2]
                        && !self.paint.pixel_snap.or_init().node_gliding(self.tree.node(i).id)
                        && !pc_snap_parent_left_moving
                        && self.paint.pixel_snap.or_init().layer_settled(snap_layer));
                let keep_base = !self.paint.node_animated_icon && own_turn.is_none() && !opens_snap_layer && snap_kept && !in_cache && !skip_paint && cover.is_none() && !is_flight && !raised && !opened_spatial && !(self.tree.node(i).vis_flags.hit() && self.paint.spatial.cur_sid_of(i) != 0);
                // A versioned shape under a turned ancestor's open layer cannot be `keep_copy`'d
                // (`rec.keep()` stays `false`), yet can still splice in place on an active frame
                // when `turn_index != 0` is the sole reason `keep_painted` would reject it.
                #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
                let turned_shape_cand = turn_index != 0
                    && keep_base
                    && in_open_layer
                    && self.tree.has_versioned_shapes()
                    && self.tree.node(i).vis.cold.get().and_then(|vc| vc.shape_builder.as_ref()).is_some_and(|sb| sb.is_versioned());
                #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
                let turned_shape_cand = false;
                self.keep_painted(i, keep_base && (turn_index == 0 || turned_shape_cand), Some(paint_keep::ShiftNode { screen_r, r, rect_pt, m, visible, can_snap, gliding: if snap_layer != 0 && snap_kept { pos_gliding } else { gliding }, isolate, unmasked: p.mask.is_none(), hover_owner, group_hidden, effective_opacity, unclamped_r3, sc }));
                #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
                if turned_shape_cand {
                    let splice_ok = self.paint.keep.get().is_some_and(|k| k.recording && !k.in_lifted && k.recs.get(i).is_some_and(|r| r.keep()));
                    if splice_ok {
                        self.paint.keep.or_insert().recs[i].set_keep(false);
                        let nid = self.tree.node(i).id;
                        if let Some(slot) = self.paint.fast.get_mut().and_then(|f| f.shape_slots.get_mut(&nid)) {
                            slot.turned_splice_ok = true;
                        }
                    }
                }
            }
    }

    /// Composed `(eff_brightness, smart_invert_exempt, eff_color_matrix)` for node `i` under
    /// inherited `pcold`, combining `El::brightness`, `El::color_matrix` presets, and Smart Invert.
    #[inline]
    fn node_eff_color_filters(
        &self,
        i: usize,
        pcold: &InhCold,
    ) -> (f32, bool, Option<crate::color_matrix::ColorMatrix>) {
        let eff_brightness = self.node_eff_brightness(i, pcold.brightness);
        let smart_invert_exempt = if self.host.system_invert_colors {
            self.tree.node(i).vis.cold.rare_extra_get().and_then(|e| e.ignores_invert_colors).unwrap_or(pcold.smart_invert_exempt)
        } else {
            false
        };
        let eff_color_matrix = {
            let resolved = self.tree.node(i).vis.resolve_color_matrix(pcold.color_matrix);
            if smart_invert_exempt != pcold.smart_invert_exempt {
                let inv = crate::color_matrix::ColorMatrix::invert(1.0);
                match resolved {
                    Some(m) => {
                        let combined = m.then(inv);
                        (!combined.is_identity()).then_some(combined)
                    }
                    None => Some(inv),
                }
            } else {
                resolved
            }
        };
        (eff_brightness, smart_invert_exempt, eff_color_matrix)
    }

    /// Composed `El::brightness` (including animated `P_BRIGHTNESS`, `hover_brightness`, and
    /// `press_brightness`) multiplied onto `inherited` and clamped `>= 0.0`.
    #[inline]
    fn node_eff_brightness(&self, i: usize, inherited: f32) -> f32 {
        let n = self.tree.node(i);
        let vre = n.vis.cold.rare_extra_get();
        let base_b = vre.map_or(1.0, |e| e.brightness);
        let has_tracks = self.scene.store().track_len() > 0;
        let mut own_b = if has_tracks {
            self.scene_get(n.id, P_BRIGHTNESS).unwrap_or(base_b)
        } else {
            base_b
        };
        if has_tracks && let Some(ve) = vre {
            let focus_flat = n.focus.flat_within && self.focus_within(i);
            if !focus_flat && let Some(hb) = ve.hover_brightness {
                let hov_v = self.scene_get(n.id, P_HOVER).unwrap_or(0.0).clamp(0.0, 1.0);
                if hov_v > 0.0 {
                    own_b += (hb - own_b) * hov_v;
                }
            }
            if let Some(pb) = ve.press_brightness {
                let prs_v = self.scene_get(n.id, P_PRESS).unwrap_or(0.0).clamp(0.0, 1.0);
                if prs_v > 0.0 {
                    own_b += (pb - own_b) * prs_v;
                }
            }
        }
        (inherited * own_b).max(0.0)
    }

    #[inline]
    fn skip_hidden_paint_node(&mut self, i: usize, mut pinh: Inh) {
        pinh.set_anchor_hidden(true);
        self.paint.inh_scratch[i] = pinh;
        self.paint.drawn[i] = [0.0; 4];
        self.paint.seen.set(i, false);
        self.keep_painted(i, false, None);
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildFinishCoreExt {
    fn finish_node_paint(&mut self, d: NodeFinish<'_>);
    fn node_eff_color_filters(&self, i: usize, pcold: &InhCold) -> (f32, bool, Option<crate::color_matrix::ColorMatrix>);
    fn node_eff_brightness(&self, i: usize, inherited: f32) -> f32;
    fn skip_hidden_paint_node(&mut self, i: usize, pinh: Inh);
}
