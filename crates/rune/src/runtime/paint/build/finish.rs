//! Frame paint setup, per-node post-primitive inheritance/hit registration, and frame teardown.
use super::*;

pub(super) struct PaintFrameInit {
    pub(super) video_clock: crate::video::Clock,
    pub(super) video_signature: u64,
    pub(super) n_nodes: usize,
    pub(super) sel_ranges: Vec<(usize, usize, usize)>,
    pub(super) mark_ranges: Vec<(usize, usize, usize)>,
    pub(super) now: f64,
    pub(super) vp: [f32; 4],
    pub(super) glyph_count: usize,
    pub(super) ambient: Option<f32>,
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
    pub(super) pcold: &'a InhCold,
    pub(super) parent_cold: u32,
    pub(super) first_instance: usize,
    pub(super) primitive_start: usize,
    pub(super) surface_start: usize,
    pub(super) faded_slot: Option<usize>,
    pub(super) text_start: Option<usize>,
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
    pub(super) in_open_layer: bool,
    pub(super) own_faded: bool,
}

impl RuntimeCore {
    #[inline(always)]
    pub(super) fn begin_paint_frame(&mut self, s: f32) -> PaintFrameInit {
        self.keep_swap();
        self.instances.clear();
        // Quads a text hasn't drawn with for a while go, with the layouts they hold.
        self.paint.text_quads.begin_frame();
        self.paint.gradient_glyphs.begin_frame();
        let mut pinned_pages = 0u32;
        for f in self.motion.flights() {
            for q in &f.glyphs {
                if q.params[1] == KIND_GLYPH {
                    pinned_pages |= 1u32 << (q.params[2] as u32).min(31);
                }
            }
        }
        if !self.paint.is_snapshot() && let Some(after) = self.text.begin_frame_pinned(pinned_pages) {
            self.schedule_wakes([after]);
        }
        self.marks.clear();
        self.paint.icon_aprons.clear();
        self.surfaces.clear();
        self.paint.clear_materials();
        self.paint.clear_web_images();
        self.paint.clear_native_views();
        self.hit.clear_frame_hits();
        self.clear_help_hits();
        self.clear_drop_hits();
        self.motion.reset_loops_active();
        self.paint.scale_frame = None;
        self.paint.videos_active = false;
        self.paint.shader_clocks_active = false;
        self.paint.element_shaders.clear(); self.paint.layer_masks.clear(); self.paint.layer_motion_blurs.clear();
        self.paint.has_compositor_markers = false;
        self.paint.animated_icons = false;
        self.paint.animated_icons_shown = false;
        self.paint.node_animated_icon = false;
        self.paint.node_image = paint_keep::NodeImage::None;
        self.paint.caret_blink_seen = false;
        self.paint.icon_anim_wake = None;
        if self.caret_blink_eligible() {
            self.edit.caret_blink.tick_if_due(self.clock, self.host.system_caret_blink);
        }
        let now = crate::time::now();
        let video_clock = match self.wall_start {
            None => crate::video::Clock::Virtual(self.clock),
            Some(_) => crate::video::Clock::Display(self.frame.frame_target().filter(|t| *t > now).unwrap_or(now)),
        };
        let video_signature = 0u64;
        self.motion.clear_loop_wake();
        self.hit.overlay_hits.clear();
        let n_nodes = self.tree.nodes.len();
        self.paint.snapshot_reset_pass(n_nodes);
        self.paint.inh_scratch.clear();
        self.paint.inh_cold.clear();
        self.paint.turn_scratch.clear();
        self.paint.unturned_drawn.clear();
        self.paint.self_origin_delta.clear();
        self.paint.offset_snap_now.clear();
        self.paint.inh_scratch.resize(n_nodes, Inh::default());
        self.paint.drawn.clear();
        self.paint.drawn.resize(n_nodes, [0.0; 4]);
        self.paint.drawn_scale.clear();
        self.paint.drawn_scale.resize(n_nodes, 1.0);
        self.paint.seen.clear();
        self.paint.seen.resize(n_nodes, false);
        self.scroll.stuck.clear();
        self.scroll.sticky_bands.clear();
        self.scroll.sticky_frame.clear();
        if self.tree.has_sticky {
            self.scroll.stuck.resize(n_nodes, [0.0; 2]);
            self.scroll.sticky_frame.resize(n_nodes, sticky::UNBOUNDED);
        }
        let sel_ranges = self.painted_selection_ranges();
        let mark_ranges = self.mark_ranges();
        self.ime_area = None;
        self.edit.ime_option_as_alt = crate::OptionAsAlt::None;
        self.edit.ime_purpose = crate::ImePurpose::Normal;
        let now = self.t;
        let vp = [0.0, 0.0, self.viewport.0 * s, self.viewport.1 * s];
        let glyph_count = 0usize;
        let ambient: Option<f32> = None;
        // Retain scope capacity across frames. Records preserve absolute instance indices
        // for images, video insertions, retained springs and compositor list ranges.
        let mut layers = std::mem::take(&mut self.paint.layer_scratch);
        layers.clear();

        self.begin_versioned_shape_frame();
        self.prepare_dissolve();

        let default_ring = self.default_ring_owner();
        let paint_state_hash = self.prepare_cache_layers(&sel_ranges, &mark_ranges, default_ring);

        self.place_growth_rows();
        if self.tree.has_above { self.tree.prepare_key_index(self.commit.commit_gen(), 0); }

        let flying = !self.motion.flying.is_empty();
        let tree_order = self.paint.needs_tree_order(&self.tree, &self.scene, flying);
        self.paint.fast.begin_build(tree_order);
        self.keep_begin(tree_order, vp, default_ring, &sel_ranges, &mark_ranges);
        let active_cache: Option<ActiveCache> = None;
        self.paint.pixel_snap.begin_frame(self.t, [vp[2], vp[3]]);
        PaintFrameInit {
            video_clock,
            video_signature,
            n_nodes,
            sel_ranges,
            mark_ranges,
            now,
            vp,
            glyph_count,
            ambient,
            layers,
            paint_state_hash,
            flying,
            tree_order,
            default_ring,
            active_cache,
        }
    }

    #[inline(always)]
    pub(super) fn finish_node_paint(&mut self, d: NodeFinish<'_>) {
        let NodeFinish {
            i, n_nodes, s, p, pinh, pcold, parent_cold, first_instance, primitive_start,
            surface_start, faded_slot, text_start, glyphs_clear, r, r_exact, r_paint_exact, rect_pt,
            screen_r, sc, scale_target, scale_lands_at_one, p_scale_tracked, unscaled, can_snap, gliding, steps,
            snap_disabled, opens_snap_layer, snap_layer, snap_rest, off_d_rest, un_snapped_offset,
            direct_shape_turn, mut clip, mut fade, mut fade_origin, rounded, mut hit_clip,
            mut hit_fade, mut hit_origin, mark, o, effective_opacity, hit_opacity, kids_fade,
            group, hover_owner, group_hidden, pressed, press_to, press_k, press_anchor,
            hit_press_off, press_off_by, anchor, anchor_to, exact_anchor, blur, m, visible, isolate, in_cache,
            open_cache, skip_paint, is_flight, raised, own_scale_moving, scale_motion, cover,
            own_turn, node_turn, turn_index, growth_bottom, in_open_layer, own_faded,
        } = d;
            let eff_brightness = {
                let n = &self.tree.nodes[i];
                let mut own_b = self.scene.get(n.id, P_BRIGHTNESS).unwrap_or(n.vis.brightness);
                if let Some(vc) = n.vis.cold.get() {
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
                (pcold.brightness * own_b).max(0.0)
            };
            if (eff_brightness - 1.0).abs() > 1e-6 {
                if self.paint.is_snapshot() { self.snapshot_apply_brightness(i, eff_brightness); }
                else { blend::apply_instances_brightness(&mut self.instances[first_instance..], eff_brightness, self.paint.srgb_blend); }
                self.paint.keep.cycles.drop_slot_for(i);
            }
            let eff_color_matrix = self.tree.nodes[i].vis.resolve_color_matrix(pcold.color_matrix);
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
            let packed_fade = crate::render::pack_fade(fade, fade_origin, clip);
            for instance in &mut self.instances[first_instance..] {
                instance.fade = if instance.clip == clip {
                    packed_fade
                } else {
                    crate::render::pack_fade(fade, fade_origin, instance.clip)
                };
            }
            let text_clip = if self.tree.nodes[i].collapsing() && !self.tree.nodes[i].clips_both_axes() {
                intersect(clip, r)
            } else {
                clip
            };
            self.clip_text_instances(i, text_start, (r, r_paint_exact), sc, text_clip, fade, fade_origin);
            if let Some((_, radii)) = rounded {
                for (idx, instance) in self.instances[primitive_start..].iter_mut().enumerate() {
                    if glyphs_clear && text_start.is_some_and(|ts| primitive_start + idx >= ts) && instance.clip != clip { continue; }
                    instance.round_clip_corners(radii);
                }
                let packed = crate::render::pack_clip_radii(clip, radii);
                for surface in &mut self.surfaces[surface_start..] { surface.fade[3] = packed; }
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
                self.finish_versioned_shape_slot(i, eff_brightness, eff_color_matrix, fade, fade_origin, clip, rounded.map(|(_, rad)| rad), mark, isolate, own_faded, in_open_layer);
            }
            let (pre_child_clip, mut own_child_fade) = (clip, [0.0f32; 4]);
            let n = &self.tree.nodes[i];
            // A scroll viewport clips its content with a hard edge unless it sets soft ones.
            if let Some(f) = n.vis.clip.or(n.scroll.map(|_| [0.0; 4])) {
                let (axes, fade_axes) = (n.child_clip_axes(), n.clip_axes().unwrap_or(crate::el::ClipAxes::Both));
                let outer = [clip, fade, fade_origin];
                // A sliding window a step moves clips from its anchor's pose (`slide_anchor`).
                let rs = self.paint.slide_anchor(&self.tree.nodes, &self.motion, &self.scene, s, self.reduced_motion, i, rect_pt, r_paint_exact, r, if unscaled { 1.0 } else { sc });
                clip = axes.intersect(clip, rs);
                let (own, origin) = self.scroll_edge_fade(i, fade_axes.mask_fade(f), rs, sc * s, p.rect.edges()[3]);
                own_child_fade = own;
                inherit_fade(&mut fade, &mut fade_origin, clip, origin, own);
                let root_inh = self.root_inh();
                self.paint.note_slide(&self.tree.nodes, &self.motion, &self.scene, self.instances.len(), s, self.viewport, self.reduced_motion, root_inh, i, outer, rect_pt, rs, (if unscaled { 1.0 } else { sc }, sc));
            } else if n.collapsing() {
                clip = intersect(r, clip);
            }
            if self.paint.row_mask[i] >= 0.0 && self.paint.row_lifts.iter().any(|&(ri, _)| ri == i) {
                let inset = self.fold_lift_clip_top(i);
                if inset > 0.0 {
                    clip[1] = clip[1].max((r[1] + inset * sc * s).floor());
                }
            }
            let n = &self.tree.nodes[i];
            let mut dy = pinh.dy;
            let snap_off = snap_disabled || turn_index != 0;
            let mut next_rigid = pinh.rigid;
            let mut next_cold = *pcold;
            if let Some(crate::el::PaintContain::Origin(o)) = n.vis.cold.get().and_then(|c| c.paint_contain) {
                next_cold.contain_at(&mut next_rigid, o);
            }
            if n.scroll.is_some()
                && let Some(st) = self.scroll.scrolls.get(&n.id)
            {
                let offset = self.stuck_offset(i, p.rect.edges()[3]).unwrap_or(st.offset);
                let held = self.bottom_offset(i, p.rect.edges()[3]).is_some_and(|b| (offset - b).abs() < 0.5);
                let exact_f64 = offset + f64::from(st.slack.height());
                let pinned = st.pinned();
                let (drawn, hold) = st.drawn.draw(exact_f64, st.offset, pinned, s);
                let drawn32 = drawn as f32;
                let wide = drawn != f64::from(drawn32)
                    || drawn.abs() >= crate::el::virtual_list::VIRTUAL_REBASE_THRESHOLD;
                let id = n.id;
                let commit_gen = self.commit.commit_gen();
                let needs = st.snap_phase.needs_sample(commit_gen, pinned, s);
                let phase_triple = self.step_scroll_snap(i, id, commit_gen, drawn, exact_f64, pinned, held, hold, needs, s);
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
                scroll_pose::combine_phase_quad(&mut next_cold, phase_triple);
            }
            let n = &self.tree.nodes[i];
            let (mut scale, mut anchor, mut anchor_to, mut dx) = (sc, anchor, anchor_to, pinh.dx);
            if n.scroll_axes.x() && let Some(st) = self.scroll.scrolls.get_mut(&self.tree.nodes[i].id) {
                st.drawn_x = grid(st.x.shift() as f32, s);
                dx -= st.drawn_x;
                next_rigid[0] -= st.drawn_x;
            }
            if open_cache && sc > 1e-4 {
                dx += (r_exact[0] / s - rect_pt[0]) / sc;
                let off_y = (r_exact[1] / s - rect_pt[1]) / sc;
                if next_cold.scroll_dy_err != 0.0 { scroll_pose::add_f32_err(&mut dy, &mut next_cold.scroll_dy_err, off_y); } else { dy += off_y; }
            }
            let (mut cover_offset, mut outer) = (pcold.cover, pcold.outer);
            let scale_motion = if cover.is_some() { ScaleMotion::Moving } else { scale_motion };
            if let Some((k, c)) = cover {
                clip = intersect(clip, r);
                hit_clip = intersect(hit_clip, r);
                let plain = [dx, dy];
                dx = rect_pt[0] - p.rect.x + c[0] / k;
                dy += rect_pt[1] - p.rect.y - pinh.dy + c[1] / k;
                (scale, anchor, anchor_to) = (k, [rect_pt[0], rect_pt[1]], [rect_pt[0], rect_pt[1]]);
                cover_offset = [dx - plain[0], dy - plain[1]];
                outer = Some([pinh.clip, pcold.fade, pcold.fade_origin]);
            }
            if self.paint.is_snapshot() { self.paint.snapshot_push_child_clip(i, n.key.as_deref(), pre_child_clip, clip, own_child_fade, skip_paint, effective_opacity, s); }
            let full_clip = intersect(hit_clip, clip);
            inherit_fade(&mut hit_fade, &mut hit_origin, full_clip, fade_origin, fade);
            if node_turn.is_some() {
                if self.paint.unturned_drawn.is_empty() {
                    self.paint.unturned_drawn.resize(n_nodes, ([0.0; 4], NO_CLIP));
                }
                self.paint.unturned_drawn[i] = (r.map(|v| v / s), if direct_shape_turn.is_some() { NO_CLIP } else { full_clip });
            }
            let group_rect = if hover_owner {
                if !group_hidden { rect_pt } else { intersect(rect_pt, pcold.group_rect) }
            } else { pcold.group_rect };
            let held_moving = pinh.held_moving() || own_scale_moving || cover.is_some();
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
            next_cold.cover = cover_offset;
            next_cold.pressed = pressed;
            next_cold.press_to = press_to;
            next_cold.group_rect = group_rect;
            next_cold.group_hidden = group_hidden;
            next_cold.still = if scale_motion == ScaleMotion::Still { (scale, anchor, anchor_to) } else { pcold.still };
            next_cold.held = if !held_moving { (scale, anchor, anchor_to) } else { pcold.held };
            next_cold.scale_target = if cover.is_some() { scale } else { scale_target };
            next_cold.scale_lands_at_one = if cover.is_some() { false } else { scale_lands_at_one };
            next_cold.press_off_by = if cover.is_some() { [0.0; 2] } else { press_off_by };
            next_cold.snap_offset = if cover.is_some() { [0.0; 2] } else { off_d_rest };
            next_cold.snap_layer = if cover.is_some() { 0 } else { snap_layer };
            next_cold.growth_bottom = growth_bottom;
            next_cold.screen_units = n.vis.resolve_screen_units(pcold.screen_units);
            next_cold.snap_parent = snap_rest.filter(|_| {
                cover.is_none()
                    && next_rigid == pinh.rigid
                    && next_cold.snap_phase == pcold.snap_phase
                    && next_cold.snap_phase_err == pcold.snap_phase_err
                    && next_cold.snap_phase_exact == pcold.snap_phase_exact
                    && next_cold.snap_shift_int == pcold.snap_shift_int
                    && next_cold.scroll_dy_err == pcold.scroll_dy_err
                    && next_cold.scroll_rigid_err == pcold.scroll_rigid_err
                    && next_cold.in_scroll == pcold.in_scroll
                    && pixel_snap::frames(&n.vis)
                    && (self.tree.nodes.get(i + 1).is_some_and(|c| c.parent() == Some(i))
                        || self.scene.exiting().iter().any(|&eid| {
                            self.tree.node_index.get(&eid).is_some_and(|&ci| self.tree.nodes[ci].parent() == Some(i))
                        }))
            });
            let cold_idx = self.paint.store_inh_cold(parent_cold, next_cold);
            self.paint.inh_scratch[i] = Inh {
                opacity: effective_opacity,
                paint_opacity: o,
                hit_opacity: hit_opacity * kids_fade,
                scale,
                dx,
                dy,
                clip: full_clip,
                paint_clip: clip,
                group,
                mark,
                turn: turn_index,
                cold: cold_idx,
                rigid: next_rigid,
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
                else if group_hidden { (hit_opacity, intersect(rect_pt, pcold.group_rect)) }
                else { (hit_opacity, rect_pt) };
            self.register_node_hits(i, pinh.clip, (hit_opacity, visible), hit_rect, (press_k, press_anchor, hit_press_off));
            if self.tree.has_sticky {
                self.fade_below_header(i, s);
            }
            if matches!(self.paint.node_image, paint_keep::NodeImage::Unkeepable) {
                self.paint.fast.had_unkeepable_image = true;
            }
            // Do not keep nodes inside an `El::rotate` layer: `Inh::turn` hashes a per-frame
            // `turn_scratch` index (not its affine matrix), and `keep_copy` does not restore
            // `unturned_drawn`. Mirrors `!opens_snap_layer && snap_layer == 0`.
            self.keep_painted(i, !self.paint.node_animated_icon && own_turn.is_none() && turn_index == 0 && !opens_snap_layer && snap_layer == 0 && !in_cache && !skip_paint && cover.is_none() && !is_flight && !raised, Some(paint_keep::ShiftNode { screen_r, r, rect_pt, m, visible, can_snap, gliding, isolate, unmasked: p.mask.is_none(), hover_owner, effective_opacity }));
    }

    #[inline(always)]
    pub(super) fn finish_paint_frame(
        &mut self,
        mut layers: Vec<(usize, usize, usize)>,
        mut active_cache: Option<ActiveCache>,
        mut glyph_count: usize,
        video_signature: u64,
        ambient: Option<f32>,
    ) -> bool {
        if !self.paint.caret_blink_seen {
            self.edit.caret_blink.deactivate();
        }
        if !self.paint.icon_anim_clocks.is_empty() {
            let tree = &self.tree;
            self.paint.icon_anim_clocks.retain(|&(id, scope_id, icon_key), _| {
                let Some(&idx) = tree.node_index.get(&id) else { return false };
                let n = &tree.nodes[idx];
                if scope_id == id.0 {
                    return n.vis.icon.as_ref().is_some_and(|(ic, _)| ic.cache_key() == icon_key);
                }
                // Paragraph-split (`ISOLATE`) and middle-elided chip pills paint with shifted byte
                // offsets in `scope_id`, so retain live pill clocks by `(id, icon_key)`.
                n.text().is_some_and(|t| {
                    t.cold.pills.iter().any(|p| {
                        p.icon.is_some_and(|ic| {
                            crate::text::IconCacheKey::Static(ic as *const crate::text::Icon as usize) == icon_key
                        })
                    })
                })
            });
        }
        if !self.paint.last_anchor_targets.is_empty() {
            self.paint.last_anchor_targets.retain(|id, _| self.tree.node_index.contains_key(id));
        }
        self.keep_close(None, &mut layers, &mut active_cache, &mut glyph_count);
        self.keep_end();
        self.record_scroll_slots([0.0, 0.0, self.viewport.0 * self.env.scale, self.viewport.1 * self.env.scale]);
        self.prune_versioned_shape_slots();
        self.finish_versioned_shape_frame();
        if self.paint.tracks_native_materials()
            && !self.paint.material_fallbacks.is_empty()
            && !self.paint.material_fallback_warned
        {
            self.paint.material_fallback_warned = true;
            let fallen = self.paint.material_fallbacks.len();
            let total = self.paint.materials.len() + fallen;
            eprintln!("{}", crate::system_material::fallback_notice(fallen, total, self.paint.max_native_materials));
        }
        self.close_layers(None, &mut layers, &mut active_cache, &mut glyph_count);
        // A moving chip can enter a stationary pointer. Re-evaluate against this frame's
        // geometry without inventing pointer-move or drag events on animation frames. Tooltips
        // follow the hold this decides.
        let queued = self.frame.queue.len();
        let held = self.pointer.pos.map(|(x, y)| self.refresh_hover_for_build(x, y));
        self.frame.queue.observe_since(queued);
        self.update_help();
        if self.paint.is_snapshot() { self.snapshot_drag_preview(); } else { self.paint_app_drag_preview(); }
        self.paint.layer_scratch = layers;
        let was_built = self.tree.built && self.tree.built_matches();
        self.update_hit_geom_gens(was_built);
        self.tree.built = true;
        self.tree.build_gen = self.tree.build_gen.wrapping_add(1);
        self.land_unseen_entrances();
        self.tree.note_built();
        if video_signature != self.paint.video_signature {
            // A video loaded, ended or failed: views reading its state re-run next frame.
            self.paint.video_signature = video_signature;
            self.commit.dirty = true;
            self.paint.videos_active = true;
        }
        if self.track_marks { self.marks.resize(self.instances.len(), 0); }
        self.stats.glyphs = glyph_count;
        self.ambient = ambient;
        // A live transform can change hover paint with no handler and no running spring.
        // Retarget from the new geometry and schedule the frame that samples that paint. A
        // commit that moved the indices left keyboard focus hover (`El::hover_group`) to
        // this pass too.
        let interaction = (self.pointer.pos.is_some() || self.kbd.focus.keyboard() || !self.pointer.active_tracks_empty() || self.pointer.captured()) && self.update_interaction(held);
        let build_changed = self.frame.queue.len() > queued || interaction;
        self.paint.fast.last_build_interaction = build_changed;
        build_changed
    }

    #[inline]
    fn node_hit_geom_same(&self, prev: &paint_keep::PrevHitGeom<'_>, i: usize, any_turned: bool) -> bool {
        let (cur, was) = (&self.paint.inh_scratch[i], &prev.inh[i]);
        if any_turned && (cur.turn != 0 || was.turn != 0) {
            return false;
        }
        if (cur.opacity > 0.001) != (was.opacity > 0.001) {
            return false;
        }
        if !same_f32_4(self.paint.drawn[i], prev.drawn[i])
            || self.paint.drawn_scale[i].to_bits() != prev.drawn_scale[i].to_bits()
        {
            return false;
        }
        if let Some(p) = self.tree.nodes[i].parent()
            && !same_f32_4(self.paint.inh_scratch[p].clip, prev.inh[p].clip)
        {
            return false;
        }
        true
    }

    fn hover_nodes_geom_changed(&self, prev: &paint_keep::PrevHitGeom<'_>, any_turned: bool) -> bool {
        let n = self.tree.nodes.len();
        for i in 0..n {
            let node = &self.tree.nodes[i];
            if node.key.is_some() && !node.focus.hover_below {
                if !self.node_hit_geom_same(prev, i, any_turned) {
                    return true;
                }
            } else if node.text_spec().is_some_and(|t| !t.cold.links.is_empty())
                && (!same_f32_4(self.paint.drawn[i], prev.drawn[i])
                    || self.paint.drawn_scale[i].to_bits() != prev.drawn_scale[i].to_bits())
            {
                return true;
            }
        }
        if let Some(cap) = self.pointer.captured_path()
            && let Some(cap_i) = self.tree.find_path(cap, |i| !self.subtree_exiting(i) && !self.subtree_unmounted(i))
        {
            let mut cur = Some(cap_i);
            while let Some(i) = cur {
                if !self.node_hit_geom_same(prev, i, any_turned) {
                    return true;
                }
                cur = self.tree.nodes[i].parent();
            }
        }
        if let Some(scope) = self.kbd.modal_scope.as_ref() {
            for layer in &scope.layers {
                if layer.index >= n || !self.node_hit_geom_same(prev, layer.index, any_turned) {
                    return true;
                }
                if let Some(h) = layer.host
                    && (h >= n || !self.node_hit_geom_same(prev, h, any_turned))
                {
                    return true;
                }
                for j in 0..n {
                    let node = &self.tree.nodes[j];
                    let check_own = layer.own.get(j).copied().unwrap_or(false)
                        && (node.above.is_some()
                            || node.handlers.get().is_some_and(crate::el::Handlers::takes_hit)
                            || node.focus.get().is_some_and(|f| f.enabled));
                    let check_host = layer.host_nodes.as_ref().is_some_and(|hn| hn.get(j).copied().unwrap_or(false));
                    if (check_own || check_host) && !self.node_hit_geom_same(prev, j, any_turned) {
                        return true;
                    }
                }
            }
        }
        false
    }

    #[cfg(any(target_os = "windows", test))]
    fn drag_hits_changed(
        &self,
        prev: &paint_keep::PrevHitGeom<'_>,
        hits_same: bool,
        any_turned: bool,
        hit_has_turn: bool,
    ) -> bool {
        if self.has_window_modal() {
            return false;
        }
        let help_same = help_hits_equal(&self.hit.help_hits, prev.help);
        let help_has_turn = |list: &[(NodeId, [f32; 4], usize, Option<usize>)]| {
            list.iter().any(|&(id, _, _, _)| {
                let Some(&i) = self.tree.node_index.get(&id) else { return true };
                self.paint.inh_scratch[i].turn != 0 || prev.inh[i].turn != 0
            })
        };
        if hits_same && help_same {
            return hit_has_turn || (any_turned && help_has_turn(&self.hit.help_hits));
        }
        let mut bounds = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
        let mut has_drag = false;
        for &(id, r) in self.hit.hits.iter().chain(prev.hits.iter()) {
            let Some(&i) = self.tree.node_index.get(&id) else { return true };
            if any_turned && (self.paint.inh_scratch[i].turn != 0 || prev.inh[i].turn != 0) {
                return true;
            }
            if self.tree.nodes[i].window_drag() == crate::el::WindowDrag::Drag && r[2] > r[0] && r[3] > r[1] {
                has_drag = true;
                bounds[0] = bounds[0].min(r[0]);
                bounds[1] = bounds[1].min(r[1]);
                bounds[2] = bounds[2].max(r[2]);
                bounds[3] = bounds[3].max(r[3]);
            }
        }
        if !has_drag {
            return false;
        }
        if any_turned && (help_has_turn(&self.hit.help_hits) || help_has_turn(prev.help)) {
            return true;
        }
        let overlaps = |r: [f32; 4]| {
            r[2] > r[0] && r[3] > r[1]
                && r[0] < bounds[2] && r[2] > bounds[0]
                && r[1] < bounds[3] && r[3] > bounds[1]
        };
        let mut cur_help = self.hit.help_hits.iter().filter(|h| overlaps(h.1));
        let mut prev_help = prev.help.iter().filter(|h| overlaps(h.1));
        let mut any_help = false;
        loop {
            match (cur_help.next(), prev_help.next()) {
                (Some(&(ida, ra, sa, _)), Some(&(idb, rb, sb, _))) => {
                    any_help = true;
                    if ida != idb || sa != sb || !same_f32_4(ra, rb) {
                        return true;
                    }
                }
                (None, None) => break,
                _ => return true,
            }
        }
        let mut cur_hits = self.hit.hits.iter().enumerate().filter(|&(_, &(_, r))| overlaps(r));
        let mut prev_hits = prev.hits.iter().enumerate().filter(|&(_, &(_, r))| overlaps(r));
        loop {
            match (cur_hits.next(), prev_hits.next()) {
                (Some((ia, &(ida, ra))), Some((ib, &(idb, rb)))) => {
                    if ida != idb || !same_f32_4(ra, rb) || (any_help && ia != ib) {
                        return true;
                    }
                }
                (None, None) => return false,
                _ => return true,
            }
        }
    }

    /// Advances `hit_geom_gen` (and on Windows/tests `drag_hit_gen`) only when the current paint
    /// changed geometry, hit lists, clips, turns, scale, order metadata, or `0.001` hit visibility
    /// relative to the previous frame swapped into `PaintKeep`.
    fn update_hit_geom_gens(&mut self, was_built: bool) {
        const META_FLYING: u8 = 1 << 0;
        const META_TEXT_ROWS: u8 = 1 << 1;
        const META_MODAL_SCOPE: u8 = 1 << 2;
        const META_WINDOW_MODAL: u8 = 1 << 3;
        const META_TURNED: u8 = 1 << 4;
        const META_COMPARE_MASK: u8 = !META_TURNED;

        let cur_flags = (u8::from(!self.motion.flying.is_empty()) * META_FLYING)
            | (u8::from(!self.paint.text_rows.is_empty()) * META_TEXT_ROWS)
            | (u8::from(self.kbd.modal_scope.is_some()) * META_MODAL_SCOPE)
            | (u8::from(self.has_window_modal()) * META_WINDOW_MODAL)
            | (u8::from(!self.paint.turn_scratch.is_empty()) * META_TURNED);
        let cur_meta = (self.env.scale.to_bits(), cur_flags);
        let prev_meta = self.tree.hit_geom_meta;
        self.tree.hit_geom_meta = cur_meta;
        let both_flags = prev_meta.1 | cur_meta.1;
        let meta_volatile = (both_flags & (META_FLYING | META_TEXT_ROWS)) != 0;
        let any_turned = (both_flags & META_TURNED) != 0;
        let n = self.tree.nodes.len();
        let hover_cached = self.pointer.pos.is_some()
            && self.pointer.hover_cache.borrow().basis.is_some();

        #[cfg_attr(not(any(target_os = "windows", test)), allow(unused_variables))]
        let (hit_changed, drag_changed) = {
            let prev = self.paint.keep.prev_hit_geom();
            let base_changed = !was_built
                || prev_meta.0 != cur_meta.0
                || (prev_meta.1 & META_COMPARE_MASK) != (cur_meta.1 & META_COMPARE_MASK)
                || meta_volatile
                || self.paint.drawn.len() != n
                || prev.drawn.len() != n
                || self.paint.drawn_scale.len() != n
                || prev.drawn_scale.len() != n
                || self.paint.inh_scratch.len() != n
                || prev.inh.len() != n;
            if base_changed {
                (true, true)
            } else if !hover_cached && !cfg!(any(target_os = "windows", test)) {
                (true, false)
            } else {
                let hits_same = hits_equal(&self.hit.hits, prev.hits);
                let hit_has_turn = any_turned && hits_same && self.hit.hits.iter().any(|&(id, _)| {
                    let Some(&i) = self.tree.node_index.get(&id) else { return true };
                    self.paint.inh_scratch[i].turn != 0 || prev.inh[i].turn != 0
                });
                let hit_changed = !hover_cached
                    || !hits_same
                    || hit_has_turn
                    || self.hover_nodes_geom_changed(&prev, any_turned);
                #[cfg(any(target_os = "windows", test))]
                let drag_changed = self.drag_hits_changed(&prev, hits_same, any_turned, hit_has_turn);
                #[cfg(not(any(target_os = "windows", test)))]
                let drag_changed = false;
                (hit_changed, drag_changed)
            }
        };
        if hit_changed {
            self.tree.hit_geom_gen = self.tree.hit_geom_gen.wrapping_add(1);
        }
        #[cfg(any(target_os = "windows", test))]
        if drag_changed {
            self.tree.drag_hit_gen = self.tree.drag_hit_gen.wrapping_add(1);
        }
    }
}

#[inline]
fn same_f32_4(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0].to_bits() == b[0].to_bits()
        && a[1].to_bits() == b[1].to_bits()
        && a[2].to_bits() == b[2].to_bits()
        && a[3].to_bits() == b[3].to_bits()
}

#[inline]
fn hits_equal(a: &[(NodeId, [f32; 4])], b: &[(NodeId, [f32; 4])]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(&(ida, ra), &(idb, rb))| ida == idb && same_f32_4(ra, rb))
}

#[cfg(any(target_os = "windows", test))]
#[inline]
fn help_hits_equal(
    a: &[(NodeId, [f32; 4], usize, Option<usize>)],
    b: &[(NodeId, [f32; 4], usize, Option<usize>)],
) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(&(ida, ra, sa, la), &(idb, rb, sb, lb))| {
            ida == idb && sa == sb && la == lb && same_f32_4(ra, rb)
        })
}
