//! Frame paint setup, per-node post-primitive inheritance/hit registration, and frame teardown.
use super::*;

mod cold;
mod frame;
pub(in crate::runtime) use frame::StickyFrameTable;

#[cfg(feature = "media")]
pub(super) type VideoClock = crate::video::Clock;
#[cfg(not(feature = "media"))]
#[derive(Clone, Copy)]
pub(super) struct VideoClock;

pub(super) struct PaintFrameInit {
    pub(super) video_clock: VideoClock,
    pub(super) video_signature: u64,
    pub(super) n_nodes: usize,
    pub(super) sel_ranges: paint_state::PooledRanges,
    pub(super) mark_ranges: paint_state::PooledRanges,
    pub(super) now: f64,
    pub(super) vp: [f32; 4],
    pub(super) glyph_count: usize,
    pub(super) ambient: Option<f64>,
    pub(super) layers: Vec<(usize, usize, usize)>,
    pub(super) paint_state_hash: u64,
    pub(super) flying: bool,
    pub(super) tree_order: bool,
    pub(super) default_ring: Option<usize>,
    pub(super) active_cache: Option<ActiveCache>,
}

pub(super) struct NodeFinish<'a> {
    pub(super) i: usize,
    pub(super) n_nodes: usize,
    pub(super) s: f32,
    pub(super) p: &'a rune_motion::Presented,
    pub(super) pinh: &'a Inh,
    pub(super) pinh_clip: [f32; 4],
    pub(super) pcold_buf: Option<&'a InhCold>,
    pub(super) parent_cold: u32,
    pub(super) parent_clip_id: u16,
    pub(super) first_instance: usize,
    pub(super) primitive_start: usize,
    pub(super) surface_start: usize,
    pub(super) faded_slot: Option<usize>,
    pub(super) text_start: Option<usize>,
    pub(super) border_inset: [f32; 4],
    pub(super) glyphs_clear: bool,
    pub(super) r: [f32; 4],
    pub(super) r_exact: [f32; 4],
    pub(super) r_paint_exact: [f32; 4],
    pub(super) rect_pt: [f32; 4],
    pub(super) screen_r: [f32; 4],
    pub(super) sc: f32,
    pub(super) scale_target: f32,
    pub(super) scale_lands_at_one: bool,
    pub(super) p_scale_tracked: bool,
    pub(super) unscaled: bool,
    pub(super) can_snap: bool,
    pub(super) gliding: bool,
    pub(super) pos_gliding: bool,
    pub(super) steps: bool,
    pub(super) snap_disabled: bool,
    pub(super) opens_snap_layer: bool,
    pub(super) snap_layer: u32,
    pub(super) snap_rest: Option<pixel_snap::Parent>,
    pub(super) off_d_rest: [f32; 2],
    pub(super) un_snapped_offset: bool,
    pub(super) direct_shape_turn: Option<(f32, [f32; 2])>,
    pub(super) clip: [f32; 4],
    pub(super) fade: [f32; 4],
    pub(super) fade_origin: [f32; 4],
    pub(super) rounded: Option<([f32; 4], [f32; 4])>,
    pub(super) own_round: Option<([f32; 4], [f32; 4])>,
    pub(super) layer_round: Option<([f32; 4], [f32; 4])>,
    pub(super) hit_clip: [f32; 4],
    pub(super) hit_fade: [f32; 4],
    pub(super) hit_origin: [f32; 4],
    pub(super) mark: u32,
    pub(super) o: f32,
    pub(super) effective_opacity: f32,
    pub(super) hit_opacity: f32,
    pub(super) kids_fade: f32,
    pub(super) group: f32,
    pub(super) hover_owner: bool,
    pub(super) group_hidden: bool,
    pub(super) pressed: f32,
    pub(super) press_to: Option<Color>,
    pub(super) press_k: f32,
    pub(super) press_xy: Option<[f32; 2]>,
    pub(super) press_anchor: [f32; 2],
    pub(super) hit_press_off: [f32; 2],
    pub(super) press_off_by: [f32; 2],
    pub(super) anchor: [f32; 2],
    pub(super) anchor_to: [f32; 2],
    pub(super) exact_anchor: Option<[f64; 2]>,
    pub(super) blur: f32,
    pub(super) m: f32,
    pub(super) visible: bool,
    pub(super) isolate: bool,
    pub(super) in_cache: bool,
    pub(super) open_cache: bool,
    pub(super) skip_paint: bool,
    pub(super) is_flight: bool,
    pub(super) raised: bool,
    pub(super) own_scale_moving: bool,
    pub(super) scale_motion: ScaleMotion,
    pub(super) cover: Option<(f32, [f32; 2])>,
    pub(super) own_turn: Option<crate::render::LayerTransform>,
    pub(super) node_turn: Option<Turn>,
    pub(super) turn_index: u32,
    pub(super) growth_bottom: Option<f32>,
    pub(super) unclamped_r3: f32,
    pub(super) in_open_layer: bool,
    pub(super) own_faded: bool,
    pub(super) loop_drawn: bool,
    pub(super) layers: &'a mut Vec<(usize, usize, usize)>,
}

impl RuntimeCore {
    #[inline]
    pub(super) fn finish_node_paint(&mut self, d: NodeFinish<'_>) {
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
            let (eff_brightness, smart_invert_exempt, eff_color_matrix) = self.node_eff_color_filters(i, pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh)));
            if (eff_brightness - 1.0).abs() > 1e-6 || eff_color_matrix.is_some() {
                self.apply_node_color_filters_cold(i, first_instance, eff_brightness, eff_color_matrix);
            }
            if self.paint.keep.cycles.has_open_cycle() {
                self.paint.keep.cycles.observe_node(i, self.paint.node_animated_icon);
            }
            let final_hit_opacity = hit_opacity * kids_fade;
            if final_hit_opacity != effective_opacity {
                self.paint.keep.cycles.sync_leaf_hit_scale(i, effective_opacity, final_hit_opacity);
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
            if self.track_marks {
                if mark != 0 && self.instances.len() > self.marks.len() {
                    self.paint.has_compositor_markers = true;
                }
                self.marks.resize(self.instances.len(), mark);
            }
            if self.tree.has_versioned_shapes() {
                self.finish_versioned_shape_slot(i, eff_brightness, eff_color_matrix, fade, fade_origin, clip, rounded.map(|(_, rad)| rad), layer_round, mark, isolate, own_faded, in_open_layer);
            }
            let pre_child_clip = clip;
            let child_round = border_paint::apply_border_child_clip(r, own_round, border_inset, &mut clip, &mut rounded);
            let n = &self.tree.nodes[i];
            let own_child_fade = if n.vis.clip.is_some()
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
            let n = &self.tree.nodes[i];
            let (mut scale, mut anchor, mut anchor_to, mut dx, mut dy) = (sc, anchor, anchor_to, pinh.dx, pinh.dy);
            let snap_off = snap_disabled || (turn_index != 0 && !node_turn.is_some_and(|t| t.axis_aligned_scale));
            let mut next_rigid = pinh.rigid;
            let origin_contain = match n.vis.cold.get().and_then(|c| c.paint_contain) {
                Some(crate::el::PaintContain::Origin(o)) => Some(o),
                _ => None,
            };
            let is_scroll_or_growth = n.scroll.is_some() || n.scroll_axes.x() || n.growth.is_some();
            let needs_cold_setup = origin_contain.is_some() || is_scroll_or_growth || self.tree.has_retained_layer || open_cache;
            let next_cold_opt = if needs_cold_setup {
                Some(self.setup_node_inh_cold(
                    i, s, p, pinh, pcold_buf, origin_contain, open_cache, sc, unscaled && !snap_off, r_exact, rect_pt,
                    &mut dx, &mut dy, &mut next_rigid,
                ))
            } else {
                None
            };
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
            if self.paint.is_snapshot() { self.paint.snapshot_push_child_clip(i, self.tree.nodes[i].key.as_deref(), pre_child_clip, clip, child_round, own_child_fade, skip_paint, effective_opacity, s); }
            let full_clip = intersect(hit_clip, clip);
            inherit_fade(&mut hit_fade, &mut hit_origin, full_clip, fade_origin, fade);
            if node_turn.is_some() {
                self.store_unturned_drawn_cold(i, n_nodes, r, s, direct_shape_turn.is_some(), full_clip);
            }
            let n = &self.tree.nodes[i];
            let pcold = pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh));
            let pc_group_rect = pcold.group_rect;
            let pc_snap_parent_left_moving = pcold.snap_parent.is_some_and(|sp| sp.left_moving());
            let group_rect = if hover_owner {
                if !group_hidden { rect_pt } else { intersect(rect_pt, pc_group_rect) }
            } else { pc_group_rect };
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
                    && (self.tree.nodes.get(i + 1).is_some_and(|c| c.parent() == Some(i))
                        || self.scene.exiting().iter().any(|&eid| {
                            self.tree.node_index.get(&eid).is_some_and(|&ci| self.tree.nodes[ci].parent() == Some(i))
                        }))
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
                && pressed == 0.0
                && press_to.is_none()
                && group_rect == inh::DEFAULT_GROUP_RECT
                && !group_hidden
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
                && pressed == pcold.pressed
                && press_to == pcold.press_to
                && group_rect == pc_group_rect
                && group_hidden == pcold.group_hidden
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
                    let cleared_idx = self.paint.store_inh_cold(parent_cold, nc);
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
                    cover_offset,
                    pressed,
                    press_to,
                    group_rect,
                    group_hidden,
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
                self.finish_sticky_fade_cold(i, s);
            }
            if !self.paint.is_masked_snapshot_pass() {
                if matches!(self.paint.node_image, paint_keep::NodeImage::Unkeepable) {
                    self.paint.fast.had_unkeepable_image = true;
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
                        && !self.paint.pixel_snap.node_gliding(self.tree.nodes[i].id)
                        && !pc_snap_parent_left_moving
                        && self.paint.pixel_snap.layer_settled(snap_layer));
                self.keep_painted(i, !self.paint.node_animated_icon && own_turn.is_none() && turn_index == 0 && !opens_snap_layer && snap_kept && !in_cache && !skip_paint && cover.is_none() && !is_flight && !raised, Some(paint_keep::ShiftNode { screen_r, r, rect_pt, m, visible, can_snap, gliding, isolate, unmasked: p.mask.is_none(), hover_owner, group_hidden, effective_opacity, unclamped_r3, sc }));
            }
            if (!self.paint.keep.recording || self.paint.keep.in_lifted)
                && self.tree.has_retained_layer
            {
                self.record_retained_chrome_span_cold(i, first_instance, layers);
            }
    }

    /// Composed `(eff_brightness, smart_invert_exempt, eff_color_matrix)` for node `i` under
    /// inherited `pcold`, combining `El::brightness`, `El::color_matrix` presets, and Smart Invert.
    #[inline]
    pub(in crate::runtime::paint::build) fn node_eff_color_filters(
        &self,
        i: usize,
        pcold: &InhCold,
    ) -> (f32, bool, Option<crate::color_matrix::ColorMatrix>) {
        let eff_brightness = self.node_eff_brightness(i, pcold.brightness);
        let smart_invert_exempt = if self.host.system_invert_colors {
            self.tree.nodes[i].vis.cold.get().and_then(|c| c.ignores_invert_colors).unwrap_or(pcold.smart_invert_exempt)
        } else {
            false
        };
        let eff_color_matrix = {
            let resolved = self.tree.nodes[i].vis.resolve_color_matrix(pcold.color_matrix);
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
        let n = &self.tree.nodes[i];
        let has_tracks = self.scene.store().track_len() > 0;
        let mut own_b = if has_tracks {
            self.scene.get(n.id, P_BRIGHTNESS).unwrap_or(n.vis.brightness)
        } else {
            n.vis.brightness
        };
        if has_tracks && let Some(vc) = n.vis.cold.get() {
            let focus_flat = n.focus.flat_within && self.focus_within(i);
            if !focus_flat && let Some(hb) = vc.hover_brightness {
                let hov_v = self.scene.get(n.id, P_HOVER).unwrap_or(0.0).clamp(0.0, 1.0);
                if hov_v > 0.0 {
                    own_b += (hb - own_b) * hov_v;
                }
            }
            if let Some(pb) = vc.press_brightness {
                let prs_v = self.scene.get(n.id, P_PRESS).unwrap_or(0.0).clamp(0.0, 1.0);
                if prs_v > 0.0 {
                    own_b += (pb - own_b) * prs_v;
                }
            }
        }
        (inherited * own_b).max(0.0)
    }

    #[inline]
    pub(super) fn skip_hidden_paint_node(&mut self, i: usize, mut pinh: Inh) {
        pinh.set_anchor_hidden(true);
        self.paint.inh_scratch[i] = pinh;
        self.paint.drawn[i] = [0.0; 4];
        self.paint.seen.set(i, false);
        self.keep_painted(i, false, None);
    }
}
