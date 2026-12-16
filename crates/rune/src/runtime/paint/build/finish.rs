//! Frame paint setup, per-node post-primitive inheritance/hit registration, and frame teardown.
use super::*;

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
    #[inline(always)]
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
            if (eff_brightness - 1.0).abs() > 1e-6 {
                if self.paint.is_snapshot() { self.snapshot_apply_brightness(i, eff_brightness); }
                else { blend::apply_instances_brightness(&mut self.instances[first_instance..], eff_brightness, self.paint.srgb_blend); }
                self.paint.keep.cycles.drop_slot_for(i);
            }
            if let Some(matrix) = eff_color_matrix {
                if self.paint.is_snapshot() { self.snapshot_apply_color_matrix(i, matrix); }
                else { blend::apply_instances_color_matrix(&mut self.instances[first_instance..], matrix, self.paint.srgb_blend); }
                self.paint.keep.cycles.drop_slot_for(i);
            }
            if self.paint.keep.cycles.has_open_cycle() {
                self.paint.keep.cycles.observe_node(i, self.paint.node_animated_icon);
            }
            let final_hit_opacity = hit_opacity * kids_fade;
            if final_hit_opacity != effective_opacity {
                self.paint.keep.cycles.sync_leaf_hit_scale(i, effective_opacity, final_hit_opacity);
            }
            if self.instances.len() > first_instance {
                let has_fade =
                    (fade[0].to_bits() | fade[1].to_bits() | fade[2].to_bits() | fade[3].to_bits()) != 0;
                if has_fade {
                    let packed_fade = crate::render::pack_fade(fade, fade_origin, clip);
                    for instance in &mut self.instances[first_instance..] {
                        instance.fade = if instance.clip == clip {
                            packed_fade
                        } else {
                            crate::render::pack_fade(fade, fade_origin, instance.clip)
                        };
                    }
                } else {
                    debug_assert!(
                        self.instances[first_instance..].iter().all(|inst| inst.fade == [0; 4]),
                        "zero-fade node emitted an instance with non-zero fade"
                    );
                }
                if text_start.is_some() {
                    let text_clip = if self.tree.nodes[i].collapsing() && !self.tree.nodes[i].clips_both_axes() {
                        intersect(clip, r)
                    } else {
                        clip
                    };
                    self.clip_text_instances(i, text_start, (r, r_paint_exact), sc, text_clip, fade, fade_origin);
                }
            }
            if (rounded.is_some() || layer_round.is_some())
                && (self.instances.len() > primitive_start || self.surfaces.len() > surface_start)
            {
                paint_content::clip::apply_node_rounded_clip(
                    &mut self.instances[primitive_start..],
                    &mut self.surfaces[surface_start..],
                    clip,
                    rounded,
                    layer_round,
                    glyphs_clear,
                    text_start.and_then(|ts| ts.checked_sub(primitive_start)),
                );
            }
            // A faded effect slot's layer carries its clip; the slot and the layer's end don't.
            if let Some(at) = faded_slot {
                for instance in &mut self.instances[at..at + 2] { instance.fade = [0; 4]; }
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
            let (pre_child_clip, mut own_child_fade) = (clip, [0.0f32; 4]);
            let child_round = border_paint::apply_border_child_clip(r, own_round, border_inset, &mut clip, &mut rounded);
            let n = &self.tree.nodes[i];
            // A scroll viewport clips its content with a hard edge unless it sets soft ones.
            // When this node is the root of an eligible retained scroll capture with a hard
            // rectangular viewport (no soft fade), leave `clip` open so overscan rows inside
            // `cull_rect_px` paint without baking the fixed viewport clip into child instances
            // (the live hardware scissor / `sample_outer_clip_px` clips to this viewport).
            let skip_retained_root_scroll_clip = self.retained_capture_is_node(i)
                && n.scroll.is_some()
                && n.vis.clip.is_none()
                && n.scroll_edges.fade == 0.0
                && self.paint.present.as_deref().and_then(|p| p.open_capture.as_ref()).is_some_and(|c| c.early_fallback.is_none() && c.spec.scroll.is_some());
            if let Some(f) = n.vis.clip.or(n.scroll.map(|_| [0.0; 4])) {
                let (axes, fade_axes) = (n.child_clip_axes(), n.clip_axes().unwrap_or(crate::el::ClipAxes::Both));
                let outer = [clip, fade, fade_origin];
                // A sliding window a step moves clips from its anchor's pose (`slide_anchor`).
                let rs = self.paint.slide_anchor(&self.tree.nodes, &self.motion, &self.scene, s, self.reduced_motion, i, rect_pt, r_paint_exact, r, if unscaled { 1.0 } else { sc });
                let allow_layer = !skip_paint && effective_opacity > 0.001 && o > 0.001;
                let allow_sfb = allow_layer && !in_cache && !self.paint.is_snapshot();
                let bounds = [r[0], r[1], (r[2] - r[0]).max(0.0), (r[3] - r[1]).max(0.0)];
                own_child_fade = self.apply_child_clip_fade(
                    i, bounds, axes, fade_axes.mask_fade(f), rs, sc * s, p.rect.edges()[3],
                    skip_retained_root_scroll_clip, allow_layer, allow_sfb, rounded,
                    (&mut clip, &mut fade, &mut fade_origin), layers,
                );
                if loop_drawn {
                    let root_inh = self.root_inh();
                    self.paint.note_slide(&self.tree.nodes, &self.motion, &self.scene, self.instances.len(), s, self.viewport, self.reduced_motion, root_inh, i, outer, rect_pt, rs, (if unscaled { 1.0 } else { sc }, sc));
                }
            } else if n.collapsing() {
                clip = intersect(r, clip);
            }
            if self.paint.row_mask_at(i) >= 0.0 && self.paint.row_lifts.iter().any(|&(ri, _)| ri == i) {
                clip[1] = clip[1].max(self.fold_lift_clip_top_px(i, r, sc * s));
            }
            paint_content::clip::trim_round_mask(&mut clip, &mut rounded, false);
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
                let pc_orig = *pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh));
                let mut next_cold = pc_orig;
                if let Some(o) = origin_contain {
                    next_cold.contain_at(&mut next_rigid, o);
                }
                let mut scroll_drawn_y = None;
                if n.scroll.is_some()
                    && let Some(st) = self.scroll.scrolls.get(&n.id)
                {
                    let offset = self.stuck_offset(i, p.rect.edges()[3]).unwrap_or(st.offset);
                    let held = self.bottom_offset(i, p.rect.edges()[3]).is_some_and(|b| (offset - b).abs() < 0.5);
                    let exact_f64 = offset + f64::from(st.slack.height());
                    let pinned = st.pinned();
                    let (drawn, hold) = st.drawn.draw(exact_f64, st.offset, pinned, s);
                    scroll_drawn_y = Some(drawn);
                    let drawn32 = drawn as f32;
                    let wide = drawn != f64::from(drawn32)
                        || drawn.abs() >= crate::el::virtual_list::VIRTUAL_REBASE_THRESHOLD;
                    let id = n.id;
                    let commit_gen = self.commit.commit_gen();
                    let needs = st.snap_phase.needs_sample(commit_gen, pinned, s);
                    let phase_quad = if self.paint.is_masked_snapshot_pass() {
                        (0.0, 0.0, 0.0, 0)
                    } else {
                        self.step_scroll_snap(i, id, commit_gen, drawn, exact_f64, pinned, held, hold, needs, s)
                    };
                    if wide {
                        scroll_pose::add_f64_err(&mut dy, &mut next_cold.scroll_dy_err, -drawn);
                        scroll_pose::add_f64_err(&mut next_rigid[1], &mut next_cold.scroll_rigid_err, -drawn);
                        next_cold.in_scroll = true;
                    } else if next_cold.in_scroll {
                        scroll_pose::add_f32_err(&mut dy, &mut next_cold.scroll_dy_err, -drawn32);
                        scroll_pose::add_f32_err(&mut next_rigid[1], &mut next_cold.scroll_rigid_err, -drawn32);
                    } else {
                        dy -= drawn32;
                        next_rigid[1] -= drawn32;
                        next_cold.in_scroll = true;
                    }
                    scroll_pose::combine_phase_quad(&mut next_cold, phase_quad);
                }
                if self.tree.nodes[i].scroll_axes.x() {
                    if self.paint.is_masked_snapshot_pass() {
                        if let Some(st) = self.scroll.scrolls.get(&self.tree.nodes[i].id) {
                            let drawn_x = grid(st.x.shift() as f32, s);
                            dx -= drawn_x;
                            next_rigid[0] -= drawn_x;
                        }
                    } else if let Some(st) = self.scroll.scrolls.get_mut(&self.tree.nodes[i].id) {
                        st.drawn_x = grid(st.x.shift() as f32, s);
                        dx -= st.drawn_x;
                        next_rigid[0] -= st.drawn_x;
                    }
                }
                let baked_scroll = self.tree.has_retained_layer
                    && self.apply_baked_retained_fallback_scroll(i, s, &mut dx, &mut dy, &mut next_rigid, &mut next_cold);
                if !baked_scroll {
                    self.step_node_rigid_glide(i, &pc_orig, &mut next_cold, next_rigid, scroll_drawn_y, s);
                }
                if open_cache && sc > 1e-4 {
                    dx += (r_exact[0] / s - rect_pt[0]) / sc;
                    let off_y = (r_exact[1] / s - rect_pt[1]) / sc;
                    if next_cold.scroll_dy_err != 0.0 { scroll_pose::add_f32_err(&mut dy, &mut next_cold.scroll_dy_err, off_y); } else { dy += off_y; }
                }
                Some(next_cold)
            } else {
                None
            };
            let n = &self.tree.nodes[i];
            let (mut cover_offset, mut outer, pc_fade, pc_fade_origin) = {
                let pc = pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh));
                (pc.cover, pc.outer, pc.fade, pc.fade_origin)
            };
            let scale_motion = if cover.is_some() { ScaleMotion::Moving } else { scale_motion };
            if let Some((k, c)) = cover {
                clip = intersect(clip, r);
                hit_clip = intersect(hit_clip, r);
                let plain = [dx, dy];
                dx = rect_pt[0] - p.rect.x + c[0] / k;
                dy += rect_pt[1] - p.rect.y - pinh.dy + c[1] / k;
                (scale, anchor, anchor_to) = (k, [rect_pt[0], rect_pt[1]], [rect_pt[0], rect_pt[1]]);
                cover_offset = [dx - plain[0], dy - plain[1]];
                outer = Some([pinh_clip, pc_fade, pc_fade_origin]);
            }
            if self.paint.is_snapshot() { self.paint.snapshot_push_child_clip(i, n.key.as_deref(), pre_child_clip, clip, child_round, own_child_fade, skip_paint, effective_opacity, s); }
            let full_clip = intersect(hit_clip, clip);
            inherit_fade(&mut hit_fade, &mut hit_origin, full_clip, fade_origin, fade);
            if node_turn.is_some() {
                if self.paint.unturned_drawn.is_empty() {
                    self.paint.unturned_drawn.resize(n_nodes, ([0.0; 4], NO_CLIP));
                }
                self.paint.unturned_drawn[i] = (r.map(|v| v / s), if direct_shape_turn.is_some() { NO_CLIP } else { full_clip });
            }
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
                let mut next_cold = next_cold_opt.unwrap_or_else(|| *pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh)));
                next_cold.first_fade = kids_fade;
                next_cold.fade = hit_fade;
                next_cold.fade_origin = hit_origin;
                next_cold.paint_fade = fade;
                next_cold.paint_fade_origin = fade_origin;
                next_cold.rounded = rounded;
                next_cold.outer = outer;
                next_cold.anchor = anchor;
                next_cold.anchor_to = anchor_to;
                (next_cold.exact_anchor_y, next_cold.exact_anchor_to_y, next_cold.has_exact_anchor) =
                    match exact_anchor.filter(|_| cover.is_none()) {
                        Some([a, at]) => (a, at, true),
                        None => (0.0, 0.0, false),
                    };
                next_cold.blur = blur;
                next_cold.brightness = eff_brightness;
                next_cold.color_matrix = eff_color_matrix;
                next_cold.smart_invert_exempt = smart_invert_exempt;
                next_cold.cover = cover_offset;
                next_cold.pressed = pressed;
                next_cold.press_to = press_to;
                next_cold.group_rect = group_rect;
                next_cold.group_hidden = group_hidden;
                if scale_motion == ScaleMotion::Still { next_cold.still = (scale, anchor, anchor_to); }
                if !held_moving { next_cold.held = (scale, anchor, anchor_to); }
                next_cold.scale_target = if cover.is_some() { scale } else { scale_target };
                next_cold.scale_lands_at_one = if cover.is_some() { false } else { scale_lands_at_one };
                next_cold.press_off_by = if cover.is_some() { [0.0; 2] } else { press_off_by };
                next_cold.snap_offset = if cover.is_some() { [0.0; 2] } else { off_d_rest };
                if cover.is_some() {
                    next_cold.rigid_corr = [0.0; 2];
                    next_cold.rigid_gliding = [false; 2];
                }
                next_cold.snap_layer = if cover.is_some() { 0 } else { snap_layer };
                next_cold.growth_bottom = growth_bottom;
                next_cold.screen_units = next_screen_units;
                next_cold.snap_parent = next_snap_parent;
                let clip_id = self.paint.store_inh_clips(parent_clip_id, full_clip, clip, &mut next_cold);
                let cold_idx = self.paint.store_inh_cold(parent_cold, next_cold);
                (clip_id, cold_idx)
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
                let n = &self.tree.nodes[i];
                if n.scroll.is_some()
                    && n.scroll_axes.x()
                    && n.scroll_edges.fade_style.below_sticky
                    && n.scroll_edges.fade > 0.0
                {
                    self.scroll.sticky_frame.mark_below_sticky_x();
                }
                self.fade_below_header(i, s);
                self.fade_beside_sticky(i, s);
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
                && let Some(bridge) = self.paint.present.as_deref_mut()
                && !bridge.frame_captures.is_empty()
            {
                let opened_layer = layers.last().is_some_and(|&(owner, _, _)| owner == i);
                let start = first_instance.min(self.instances.len()) as u32;
                let end = self.instances.len() as u32;
                if start < end || opened_layer {
                    bridge.chrome_paint_spans.push((self.tree.nodes[i].id, start, end, opened_layer));
                }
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
