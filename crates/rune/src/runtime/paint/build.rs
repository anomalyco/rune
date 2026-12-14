//! Frame paint pass: `Scene` presented poses, clips, layers and text → GPU `Instance`s.
use super::*;

mod cold;
pub(in crate::runtime) mod drag_preview;
mod finish;
pub(in crate::runtime) use finish::StickyFrameTable;
mod hit_geom;
mod layers;
pub(in crate::runtime) mod pose;
mod primitives;
pub(in crate::runtime) mod scaled;
mod scroll_pose;
pub(super) mod snapshot;
pub(in crate::runtime) mod subtree;

impl RuntimeCore {
    pub(in crate::runtime) fn build(&mut self) -> bool {
        let (_paint_time, _blend) = (crate::frame::profile::Scope::new(crate::frame::profile::Phase::Paint), crate::theme::scope(self.paint.srgb_blend));
        self.motion.landed.flush_pending();
        let s = self.env.scale;
        let snap_px = |v: f32| grid(v, s) * s;
        let mut retry = false;
        loop {
        let finish::PaintFrameInit {
            video_clock, mut video_signature, n_nodes, sel_ranges, mark_ranges,
            now, vp, mut glyph_count, mut ambient, mut layers,
            paint_state_hash, flying, tree_order, default_ring, mut active_cache,
        } = self.begin_paint_frame(s, retry);
        // One past the subtree the last one copied from the last paint.
        let has_loops = !self.motion.loops_is_empty();
        let (mut skip_to, mut slide_outer) = (0, None::<(usize, [f32; 4], [f32; 4])>);
        for paint_index in 0..n_nodes {
            if paint_index < skip_to { continue; }
            let i = if tree_order { self.paint.layer_paint_order[paint_index] as usize } else { paint_index };
            if let Some(rank) = self.paint.paint_rank.as_mut() {
                rank.resize(n_nodes, 0);
                rank[i] = paint_index as u32;
            }
            let node_id = self.tree.nodes[i].id;
            let node_parent = self.tree.nodes[i].parent();
            // A lifted flight paints outside every ancestor's layer, above the whole window.
            // `El::matched_in_place` keeps the flight in its destination's paint order and layers.
            let is_flight = flying && self.motion.flying.iter().any(|f| f.0 == node_id);
            let flight_in_place = is_flight && self.tree.nodes[i].vis.flight_in_place && !self.motion.launches().launched(node_id);
            let lift = is_flight && !flight_in_place;
            let raised = (self.tree.nodes[i].vis_flags.raise() || (tree_order && self.paint.is_lifted_anchor(i))) && !lift;
            if lift || raised {
                self.keep_close(None, &mut layers, &mut active_cache, &mut glyph_count);
                self.close_layers(None, &mut layers, &mut active_cache, &mut glyph_count);
            }
            self.keep_close(Some(node_parent), &mut layers, &mut active_cache, &mut glyph_count);
            self.close_layers_for_node(i, node_parent, &mut layers, &mut active_cache, &mut glyph_count);
            self.keep_open(i, glyph_count);
            let mut pinh = node_parent.map_or_else(|| self.root_inh(), |pr| self.paint.inh_scratch[pr]);
            if self.tree.nodes[i].hidden() {
                self.skip_hidden_paint_node(i, pinh);
                continue;
            }
            let n = &self.tree.nodes[i];
            if n.material.is_some() { self.paint.has_materials = true; }
            if n.vis.has_surface() { self.paint.fast.had_any_surface = true; }
            let Some(mut p) = self.scene.presented(n.id) else { continue };
            let masked_pose = self.paint.fast.snapshot.as_deref().and_then(|rec| rec.masked_pose(i));
            let snap_disabled = pinh.snap_off() || n.vis_flags.no_pixel_snap();
            if let Some(mp) = masked_pose {
                p.rect = if snap_disabled { mp.exact } else { mp.snapped };
                p.anchor = mp.anchor;
                p.flags &= !(rune_motion::flags::ANIMATED | rune_motion::flags::ANCESTOR_ANIMATED);
            } else if snap_disabled && let Some(exact) = self.scene.exact_rect(n.id) {
                p.rect = exact;
            }
            let presented_y = p.rect.y;
            let parent_cold = pinh.cold;
            let parent_clip_id = pinh.clip_id;
            if pinh.anchor_hidden() || super::super::commit::inline::is_elided_inline_child(&self.tree.nodes, i) {
                self.skip_hidden_paint_node(i, pinh);
                continue;
            }
            let mut pinh_clips = self.paint.inh_clips_of(&pinh);
            let mut pcold_buf: Option<InhCold> = None;
            // A stuck header's title (its first child) fades as the next header comes up.
            if parent_cold != 0 {
                let first_fade = self.paint.inh_cold_of(&pinh).first_fade;
                if first_fade < 1.0 {
                    if n.parent().is_some_and(|pr| pr + 1 == i) {
                        pinh.opacity *= first_fade;
                        pinh.paint_opacity *= first_fade;
                    }
                    let mut c = *self.paint.inh_cold_of(&pinh);
                    c.first_fade = 1.0;
                    pcold_buf = Some(c);
                }
            }
            // `El::stuck_reveal`: shown as far as its sticky parent has held.
            if let Some(span) = n.sticky.as_ref().and_then(|s| s.reveal)
                && let Some(pr) = n.parent()
            {
                let held = if self.tree.has_sticky { self.scroll.stuck.get(pr).map_or(0.0, |&s| sticky::max_stuck(s)) } else { 0.0 };
                let shown = (held / span).clamp(0.0, 1.0);
                pinh.opacity *= shown;
                pinh.paint_opacity *= shown;
            }
            scroll_pose::apply_row_dy(&mut pinh, &mut pcold_buf, &self.paint, self.paint.row_dy_at(i), self.virtual_growth_origin(i), self.virtual_child_sub_err(i), s);
            if let Some(a) = self.tree.nodes[i].above.as_ref() {
                if let Some(j) = anchor_index_live_in(&self.tree.nodes, self.tree.key_index_for(&self.tree.nodes, self.commit.commit_gen()), i, a, |idx| self.subtree_exiting(idx)) {
                    let mut pc = pcold_buf.unwrap_or_else(|| *self.paint.inh_cold_of(&pinh));
                    let saved = self.anchored_inh(i, j, a, &p, &mut pinh, &mut pc);
                    pcold_buf = Some(pc);
                    self.paint.last_anchor_targets.insert(node_id, saved);
                } else if self.subtree_exiting(i)
                    && let Some((target, k, bounds)) = self.paint.last_anchor_targets.get(&node_id).copied()
                {
                    let mut pc = pcold_buf.unwrap_or_else(|| *self.paint.inh_cold_of(&pinh));
                    self.anchored_inh_at(i, a, target, k, bounds, ScaleMotion::Still, &p, &mut pinh, &mut pc);
                    pcold_buf = Some(pc);
                } else {
                    // Never draw an anchored overlay at (0, 0) when its anchor cannot be resolved.
                    self.suppress_unresolved_anchor_cold(i, parent_cold, pinh, pcold_buf);
                    continue;
                }
            }
            let kids_fade = if self.tree.has_sticky {
                self.apply_sticky_inh(i, node_parent, &p, &mut pinh, &mut pinh_clips, &mut pcold_buf, &layers)
            } else {
                1.0
            };
            let fallback_baked = self.tree.has_retained_layer.then(|| self.maybe_prepare_retained_fallback_paint(i, s, &mut pinh, &mut pcold_buf)).flatten();
            if fallback_baked.is_none()
                && let Some(len) = self.keep_or_paint(i, &pinh, pinh_clips, pcold_buf.as_ref(), &mut glyph_count)
                    .or_else(|| self.try_skip_offscreen_subtree(i, &pinh, pinh_clips, pcold_buf.as_ref(), parent_cold, parent_clip_id, vp, s, tree_order))
            {
                skip_to = paint_index + len;
                continue;
            }
            if raised {
                let mut pc = pcold_buf.unwrap_or_else(|| *self.paint.inh_cold_of(&pinh));
                self.reopen_raised_layers(node_parent, None, &mut pinh, &mut pinh_clips, &mut pc, &mut layers, s);
                pcold_buf = Some(pc);
            }
            let flight_dest = if is_flight {
                let mut pc = pcold_buf.unwrap_or_else(|| *self.paint.inh_cold_of(&pinh));
                let root_dy = self.root_y_offset();
                let dest = self.motion.flight_inh(&self.tree.nodes, &self.paint, &self.scene, self.commit.commit_gen(), node_id, node_parent, !flight_in_place, presented_y, self.tree.nodes[i].target[1], root_dy, s, s, self.viewport, true, &mut pinh, &mut pinh_clips, &mut pc);
                pcold_buf = Some(pc);
                dest
            } else {
                None
            };
            let mut pcold = pcold_buf.unwrap_or_else(|| *self.paint.inh_cold_of(&pinh));
            let n = &self.tree.nodes[i];
            let mark = if n.vis.mark != 0 { n.vis.mark } else { pinh.mark };
            let mut own = p.opacity;
            // An actively running presence entrance (not delayed or frozen) takes hits at its
            // pre-entrance opacity from frame 0, while visual paint still fades from 0.
            let entering_own = if p.phase == rune_motion::Phase::Entering && (self.scene.store().is_moving(n.id, prop::PRESENCE) || self.scene.store().is_moving(n.id, prop::PRESENCE_OPACITY)) {
                self.scene.get(n.id, prop::OPACITY).unwrap_or(n.vis.opacity).clamp(0.0, 1.0)
            } else {
                own
            };
            let g_hov = group_factor(&self.scene, self.kbd.focus.keyboard(), self.kbd.focus.path(), n, 1.0);
            let g_now = group_factor(&self.scene, self.kbd.focus.keyboard(), self.kbd.focus.path(), n, group_lit(&self.scene, n, pinh.group));
            let mut hit_own = entering_own * g_hov;
            own *= g_now;
            let group_hidden = pcold.group_hidden || g_now < g_hov;
            let base_opacity = (own * pinh.opacity).clamp(0.0, 1.0);
            let hover_owner = n.vis.tracks_hover_paint() || n.vis_flags.hover_group();
            let group = if hover_owner {
                self.scene.get(n.id, P_HOVER).unwrap_or(0.0).clamp(0.0, 1.0)
            } else {
                pinh.group
            };
            let (pressed, press_to) = match n.vis.cold.get().and_then(|c| c.press_color) {
                Some(c) => (self.scene.get(n.id, P_PRESS).unwrap_or(0.0).clamp(0.0, 1.0), Some(c)),
                None => (pcold.pressed, pcold.press_to),
            };
            // Loops and reveals run on the node's clock (`El::time_scale`).
            let base_own = own;
            let track = self.motion.loop_track(n.id);
            let has_loop = track.is_some();
            let lnow = if has_loop { self.scene.store().node_time(n.id) } else { self.t };
            let loop_value = track.map(|l| l.sample_at(lnow, self.clock, self.reduced_motion));
            // Reduced motion holds a loop that isn't essential (`LoopTrack::held`); one whose held
            // pose no longer changes is one a loop-only step needn't draw.
            let (loop_held, loop_still) = track.map_or((self.reduced_motion, self.reduced_motion), |l| (l.held(self.reduced_motion), l.held_still(lnow, self.reduced_motion)));
            if fades(n.looping.as_deref().copied()) && let Some(v) = loop_value {
                own *= v;
                hit_own *= v;
            }
            let effective_opacity = (own * pinh.opacity).clamp(0.0, 1.0);
            let hit_opacity = (hit_own * pinh.hit_opacity).clamp(0.0, 1.0);
            let next = if tree_order { self.paint.layer_paint_order.get(paint_index + 1).map(|&idx| idx as usize) } else { (i + 1 < n_nodes).then_some(i + 1) };
            let dissolve = self.tree.has_dissolve && self.paint.dissolve_scratch[i];
            let additive_parent = self.tree.has_dissolve && n.parent().is_some_and(|p| self.paint.dissolve_scratch[p]);
            // `El::layer_opacity` fades paint only; hit testing and `ElementInfo::opacity` keep
            // `own` (`ElementInfo::layer_opacity` reports the composed static fade separately).
            let paint_own = own * n.vis.layer_opacity;
            let size_frac = pose::size_frac(&self.scene, n);
            let row_h = self.paint.row_h_at(i);
            let shape_size = [
                p.rect.w.max(0.0) * size_frac[0].unwrap_or(1.0),
                if row_h >= 0.0 { row_h.max(0.0) } else { p.rect.h.max(0.0) }
                    * size_frac[1].unwrap_or(1.0),
            ];
            // A fading node with children, or a shape whose pieces overlap, takes its opacity
            // once as a layer rather than each primitive taking it over the ones beneath. So
            // does a layer opacity over two paints of the node's own (a label on its fill).
            let cycle_iso = paint_keep::cycle::cycle_isolates(n, loop_held, loop_value);
            let has_children = next.is_some_and(|j| self.tree.nodes[j].parent() == Some(i));
            let mut isolate = effective_opacity > 0.001 && (p.blur > 0.0 || dissolve
                || additive_parent || (paint_own > 0.001 && (paint_own < 1.0 || cycle_iso)
                    && (has_children
                        || n.vis.resolve_shape(shape_size, s, self.paint.passive_shape_mode).is_some_and(|sh| sh.overlaps())
                        || (n.vis.layer_opacity < 1.0 && own_paints(n) + usize::from(n.vis.shadows.is_empty() && self.motion.has_retreating_shadows(n.id)) >= 2))));
            let (mut clip, mut fade) = (pinh_clips.1, pcold.paint_fade);
            let mut fade_origin = pcold.paint_fade_origin;
            let mut rounded = pcold.rounded;
            let (press_k, state_scale_end, state_scale_anim) = pose::interaction_scales(&self.scene, n);
            let has_press_offset = n.handlers.get().is_some_and(|h| h.press_offset.is_some());
            let press_off = if has_press_offset {
                [self.scene.get(n.id, P_PRESS_OX).unwrap_or(0.0), self.scene.get(n.id, P_PRESS_OY).unwrap_or(0.0)]
            } else {
                [0.0; 2]
            };
            let loop_scale = track.and_then(|l| l.scale(lnow, self.reduced_motion));
            let xy_uniform = n.vis.uniform_scale_xy();
            let static_k = (if n.scale_track() { self.scene.get(n.id, P_SCALE).unwrap_or(n.static_scale) } else { n.static_scale }) * xy_uniform;
            let own_sc_rest = p.transform.scale.x * press_k * loop_scale.unwrap_or(1.0);
            let own_sc = own_sc_rest * static_k;
            // An `El::scale` or `El::live_scale` an app drives from a slider, wheel or pinch
            // counts as moving until it holds still, then rasterizes crisp at its resting scale.
            // When Rune's own `P_SCALE` track drives the scale (without `live_scale`), the target
            // is known ahead of time: record `Still(target)` while it animates so the landing frame
            // rests immediately without starting a `STATIC_SCALE_SETTLE` tail.
            let has_live_scale = n.live.iter().any(|b| b.property == crate::live::Property::Scale);
            let tracked_scale = if has_live_scale { static_k * p.transform.scale.x } else { static_k };
            let store = self.scene.store();
            let p_scale_anim = n.scale_track() && store.is_animating(n.id, P_SCALE);
            let p_scale_target = (!has_live_scale && p_scale_anim).then(|| store.target(n.id, P_SCALE).map_or(tracked_scale, |t| t * xy_uniform));
            let scale_settling = if let Some(target) = p_scale_target {
                self.paint.static_scales.insert(n.id, ScaleSettle::Still(target));
                false
            } else if tracked_scale != 1.0 || has_live_scale || self.paint.static_scales.contains_key(&n.id) {
                pose::step_static_scale(&mut self.paint.static_scales, &mut self.paint.scale_frame, n.id, tracked_scale, self.t, self.settled, has_live_scale)
            } else { false };
            let own_loop_scaling = loop_scale.is_some() && !loop_still && track.is_some_and(|l| l.active(lnow));
            let own_scale_anim = state_scale_anim || p_scale_anim || own_loop_scaling;
            let presence_anim = store.is_animating(n.id, prop::PRESENCE);
            let presence_scales = presence_anim && self.scene.presence_scales(n.id);
            let prop_scale_anim = store.is_animating(n.id, prop::SCALE);
            let (own_rotate_x, own_rotate_y) = (presented_rotate_x(&self.scene, n), presented_rotate_y(&self.scene, n));
            let own_has_3d = own_rotate_x != 0.0 || own_rotate_y != 0.0 || n.vis.has_transform_3d();
            let other_scale_active = prop_scale_anim || own_scale_anim || scale_settling || has_live_scale
                || (static_k - 1.0).abs() > 1e-5 || (press_k - 1.0).abs() > 1e-5 || loop_scale.is_some();
            let gpu_presence_k = gpu_presence_scale(
                &self.tree.nodes, self.commit.memo.present_len, i, &p, &pinh, &pcold, self.host.renderer_kind.is_cpu(), self.paint.is_snapshot(),
                isolate, has_children, presence_scales, other_scale_active, dissolve, additive_parent, is_flight, own_has_3d,
            );
            let (own_sc_rest, own_sc, cpu_presence_scales, cpu_pres_scale) = if gpu_presence_k.is_some() {
                (1.0, 1.0, false, 1.0)
            } else {
                (own_sc_rest, own_sc, presence_scales, p.transform.scale.x)
            };
            let scale_animating = prop_scale_anim || cpu_presence_scales || own_scale_anim;
            let own_scale_moving = cpu_presence_scales || own_scale_anim;
            let own_scale_lands_at_one = pose::own_scale_lands_at_one(
                store, n.id, p.phase, own_loop_scaling, scale_settling, state_scale_end,
                p_scale_target.unwrap_or(static_k), loop_scale, cpu_presence_scales, prop_scale_anim, cpu_pres_scale,
            );
            let own_motion = if !has_live_scale && (scale_animating || scale_settling) {
                ScaleMotion::Moving
            } else if has_live_scale && (scale_settling || scale_animating) {
                ScaleMotion::Live
            } else {
                ScaleMotion::Still
            };
            let (screen_fit, own_sc, sc, scale_motion) = pose::resolve_screen_scale(
                n, n.vis.resolve_screen_units(pcold.screen_units), is_flight, pinh.scale, own_sc, pinh.scale_motion.max(own_motion), own_motion,
            );
            let (screen_box, screen_text, screen_cancel) = (screen_fit == pose::ScreenFit::Box, screen_fit == pose::ScreenFit::Text, screen_fit != pose::ScreenFit::Scaled);
            let scale_lands_at_one = match screen_fit {
                pose::ScreenFit::Text => true,
                pose::ScreenFit::Box => own_scale_lands_at_one,
                pose::ScreenFit::Scaled => pcold.scale_lands_at_one && own_scale_lands_at_one,
            };
            let p_scale_tracked = match screen_fit {
                pose::ScreenFit::Scaled => !has_live_scale && pinh.scale_motion != ScaleMotion::Live && (p_scale_target.is_some() || pinh.scale_tracked()),
                pose::ScreenFit::Box => !has_live_scale && p_scale_target.is_some(),
                pose::ScreenFit::Text => false,
            };
            let scale_target = if p_scale_tracked { (if screen_box { 1.0 } else { pcold.scale_target }) * own_sc_rest * p_scale_target.unwrap_or(static_k) } else { sc };
            let press_target = if has_press_offset {
                [store.target(n.id, P_PRESS_OX).unwrap_or(0.0), store.target(n.id, P_PRESS_OY).unwrap_or(0.0)]
            } else {
                [0.0; 2]
            };
            let press_off_anim = has_press_offset
                && (store.is_animating(n.id, P_PRESS_OX) || store.is_animating(n.id, P_PRESS_OY));
            let own_press_by = if press_off_anim {
                [press_off[0] - press_target[0], press_off[1] - press_target[1]]
            } else {
                [0.0; 2]
            };
            let press_off_by = [pcold.press_off_by[0] + own_press_by[0], pcold.press_off_by[1] + own_press_by[1]];
            let hit_press_off = [press_off[0] * pinh.scale, press_off[1] * pinh.scale];
            if press_off != [0.0; 2] {
                pinh.dx += press_off[0];
                pinh.dy += press_off[1];
            }
            if press_target != [0.0; 2] {
                pinh.set_snap_shifted(true);
            }
            let pivot = match n.vis.origin {
                Some([ox, oy]) => [p.rect.x + ox * p.rect.w, p.rect.y + oy * p.rect.h],
                None => [p.anchor.x, p.anchor.y],
            };
            let centre = [pivot[0] + pinh.dx, pivot[1] + pinh.dy];
            let centre_to = [pcold.anchor_to[0] + (centre[0] - pcold.anchor[0]) * pinh.scale,
                pcold.anchor_to[1] + (centre[1] - pcold.anchor[1]) * pinh.scale];
            let (anchor, anchor_to) = if screen_box {
                pose::rebase_screen_box(&mut pinh, &mut pcold, centre, centre_to, sc, 1.0)
            } else if (own_sc - 1.0).abs() > 1e-5 { (centre, centre_to) } else { (pcold.anchor, pcold.anchor_to) };
            // A pressed element still hits at its resting size, so a press near its edge stays inside.
            let press_anchor = centre_to;
            let blur = pcold.blur + p.blur * sc;
            // An effect slot's, text stroke/shadow/line-fill's or outer box-shadow's bleed can reach into view.
            let text_bleed = n.text_spec().map_or(0.0, TextSpec::paint_bleed_pt);
            let shadow_margin = self.shadow_bleed_px(n.id, &n.vis.shadows, 1.5, false, sc * s);
            let mb_margin = if self.reduced_motion { 0.0 } else {
                let base = n.vis.cold.get().and_then(|c| c.motion_blur.as_deref()).map_or(0.0, |m| m.max_radius());
                let live_cap = if base == 0.0 && n.cold.get().is_some_and(|c| c.live.iter().any(|b| matches!(b.property, crate::live::Property::MotionBlur | crate::live::Property::MotionBlurAffine))) { crate::el::motion::MotionBlur::NONE.max_radius() } else { base };
                (live_cap * sc * s).min(crate::el::motion::MAX_MOTION_BLUR_RADIUS) * 0.5
            };
            let filter_margin = blur * s * 3.0 + shadow_margin + mb_margin + (n.vis.effect.map_or(0.0, |e| e.bleed) + text_bleed) * sc * s;

            let mut raw_edges = p.rect.edges();
            raw_edges[0] += pinh.dx;
            raw_edges[2] += pinh.dx;
            raw_edges[1] += pinh.dy;
            raw_edges[3] += pinh.dy;
            if row_h >= 0.0 {
                raw_edges[3] = raw_edges[1] + row_h;
            }
            if self.tree.has_sticky {
                pose::update_sticky_frame(&mut self.scroll.sticky_frame, i, n, self.tree.tables.node_inset(n), raw_edges);
            }
            let base_edges = raw_edges;
            raw_edges = pose::apply_size_frac(raw_edges, n.vis.origin, size_frac);
            let cohort_ok = !self.paint.is_snapshot() && !self.host.renderer_kind.is_cpu();
            layers::record_presence_blur_cohort_node(&mut self.paint.presence_blur_cohort, &self.tree.nodes, &self.scene, self.commit.memo.present_len, cohort_ok, i, raw_edges, pinh.scale, pcold.anchor, pcold.anchor_to, clip, vp, s, p.blur);
            // A product of 1 (0.5 inside 2.0) can still move the box.
            let mut rect_pt = if let Some(dest) = flight_dest {
                pose::flight_frame(&self.scene, n, &p, own_sc, row_h, dest, Some(self.pointer.flight_rests_mut()))
            } else if (sc - 1.0).abs() > 1e-5 || anchor != anchor_to {
                [
                    anchor_to[0] + (raw_edges[0] - anchor[0]) * sc,
                    anchor_to[1] + (raw_edges[1] - anchor[1]) * sc,
                    anchor_to[0] + (raw_edges[2] - anchor[0]) * sc,
                    anchor_to[1] + (raw_edges[3] - anchor[1]) * sc,
                ]
            } else {
                raw_edges
            };
            // Land a sub-quantum size residual before snapping both edges. Otherwise a
            // translating/scaling box can alternate between neighbouring widths at rest.
            if !snap_disabled {
                for (axis, target) in [n.local.w * size_frac[0].unwrap_or(1.0), n.local.h * size_frac[1].unwrap_or(1.0)].into_iter().enumerate() {
                    let target = grid(target, s);
                    if ((rect_pt[axis + 2] - rect_pt[axis]) - target).abs() * s < 1.0 / 32.0 {
                        rect_pt[axis + 2] = rect_pt[axis] + target;
                    }
                }
            }
            // A matched flight scales its laid-out content uniformly to cover the moving rect,
            // centred: `k` and the centring offset in points. A launch flies at its own size.
            let cover = if is_flight && n.local.w > 0.0 && n.local.h > 0.0 {
                pose::flight_cover(self.motion.launches(), node_id, n, rect_pt, sc)
            } else { None };
            let mut r_exact = if snap_disabled { rect_pt.map(|v| v * s) } else { rect_pt.map(snap_px) };
            let base_can_snap = !snap_disabled && p.transform.rotate == 0.0 && !own_has_3d && !n.vis.has_layer_affine();
            let counter_slide_parent = has_loops.then(|| paint_state::PaintState::slide_counter_parent(&self.tree.nodes, &self.motion, i)).flatten();
            let can_snap = base_can_snap && !(counter_slide_parent.is_some()
                && paint_state::PaintState::slide_glides(&self.tree.nodes, &self.motion, self.reduced_motion, i)
                && !paint_state::PaintState::slide_pair(&self.tree.nodes, &self.motion, i));
            let snap_vp = self.paint.retained_capture_cull_px().unwrap_or(vp);
            let snaps = can_snap && (pinh.in_cache() || n.vis_flags.cache() || {
                let m = filter_margin + 2.0;
                r_exact[2].max(r_exact[0]) >= clip[0].max(snap_vp[0]) - m && r_exact[0] <= clip[2].min(snap_vp[2]) + m
                    && r_exact[3].max(r_exact[1]) >= clip[1].max(snap_vp[1]) - m && r_exact[1] <= clip[3].min(snap_vp[3]) + m
            });
            let unscaled = (sc - 1.0).abs() <= 1e-5 && anchor == anchor_to;
            let animating = p.flags & (rune_motion::flags::ANIMATED | rune_motion::flags::ANCESTOR_ANIMATED) != 0;
            let opens_snap_layer = !screen_cancel && ((own_sc - 1.0).abs() > 1e-5 || (n.above.is_some() && !unscaled));
            let steps = pinh.snap_steps() || n.vis.cold.get().is_some_and(|c| c.motion_snaps);
            let rest = if snaps && animating && !steps { self.scene.rest(n.id) } else { None };
            let press_gliding = snaps && !steps && press_off_by != [0.0; 2];
            let frac_rest_edges = if snaps && !steps { pose::frac_rest_edges(&self.scene, n, base_edges, raw_edges, size_frac) } else { None };
            let pos_gliding = snaps && (rest.is_some() || press_gliding || frac_rest_edges.is_some());
            let gliding = pos_gliding || (!screen_cancel && snaps && !unscaled);
            let mut self_origin_state = if n.above.is_some() || is_flight || self.paint.self_origin_delta.is_empty() {
                ([0.0; 2], [0.0; 2])
            } else {
                node_parent.map_or(([0.0; 2], [0.0; 2]), |p| self.paint.self_origin_delta[p])
            };
            let mut off_d_rest = if !base_can_snap || is_flight || n.above.is_some() {
                [0.0; 2]
            } else {
                pcold.snap_offset
            };
            let (mut off_d_now, mut off_travel) = if !base_can_snap || is_flight || n.above.is_some() {
                ([0.0; 2], [0.0; 2])
            } else if self.paint.offset_snap_now.is_empty() {
                (off_d_rest, [0.0; 2])
            } else {
                node_parent.and_then(|p| self.paint.offset_snap_now[p]).unwrap_or((off_d_rest, [0.0; 2]))
            };
            let (mut parent_off_shift, mut parent_off_travel) = ([off_d_now[0] - off_d_rest[0], off_d_now[1] - off_d_rest[1]], off_travel);
            let mut own_offset_snapped = false;
            let mut self_contained = false;
            if can_snap
                && !is_flight
                && n.above.is_none()
                && pcold.snap_layer == 0
                && (pinh.scale - 1.0).abs() <= 1e-5
                && pcold.anchor == pcold.anchor_to
                && n.vis.cold.get().and_then(|c| c.paint_contain) == Some(crate::el::PaintContain::SelfOrigin)
                && cold::apply_self_origin_contain_cold(
                    &self.scene, n.id, s, animating, steps, rest, raw_edges, press_off_by,
                    &mut pinh, &mut pcold, &mut self_origin_state,
                )
            {
                (off_d_rest, off_d_now, off_travel) = ([0.0; 2], [0.0; 2], [0.0; 2]);
                (parent_off_shift, parent_off_travel) = ([0.0; 2], [0.0; 2]);
                (own_offset_snapped, self_contained) = (true, true);
            }
            let no_off_snap = n.vis.cold.get().is_some_and(|c| c.no_offset_snap)
                && can_snap && !is_flight && unscaled && pcold.snap_layer == 0 && (pinh.scale - 1.0).abs() <= 1e-5 && pcold.anchor == pcold.anchor_to;
            let marquee_snap = n.looping.is_some() && paint_state::PaintState::marquee_snaps(&self.tree.nodes, &self.motion, self.reduced_motion, i);
            if !self_contained && !no_off_snap && can_snap && !is_flight
                && unscaled
                && pcold.snap_layer == 0
                && (pinh.scale - 1.0).abs() <= 1e-5
                && pcold.anchor == pcold.anchor_to
                && (n.looping.is_none() || marquee_snap)
                && let Some(off_now) = self.scene.get(n.id, prop::OFFSET)
            {
                let off_anim = self.scene.store().is_animating(n.id, prop::OFFSET);
                let (d_rest, d_origin, travel) = if !off_anim || n.above.is_some() {
                    let d = [pixel_snap::offset_delta_px(off_now.x, s), pixel_snap::offset_delta_px(off_now.y, s)];
                    (d, d, [0.0; 2])
                } else {
                    let off_target = self.scene.store().target(n.id, prop::OFFSET).unwrap_or(off_now);
                    let off_origin = self.scene.store().origin(n.id, prop::OFFSET).unwrap_or(off_now);
                    (
                        [pixel_snap::offset_delta_px(off_target.x, s), pixel_snap::offset_delta_px(off_target.y, s)],
                        [pixel_snap::offset_delta_px(off_origin.x, s), pixel_snap::offset_delta_px(off_origin.y, s)],
                        [(off_now.x - off_origin.x) * s, (off_now.y - off_origin.y) * s],
                    )
                };
                for a in 0..2 {
                    off_d_rest[a] += d_rest[a];
                    off_d_now[a] += d_origin[a];
                    off_travel[a] += travel[a];
                }
                own_offset_snapped = true;
            }
            if self_origin_state != ([0.0; 2], [0.0; 2]) && cover.is_none() {
                if self.paint.self_origin_delta.is_empty() {
                    self.paint.self_origin_delta.resize(n_nodes, ([0.0; 2], [0.0; 2]));
                }
                self.paint.self_origin_delta[i] = self_origin_state;
            }
            if (off_d_now != off_d_rest || off_travel != [0.0; 2]) && cover.is_none() {
                if self.paint.offset_snap_now.is_empty() {
                    self.paint.offset_snap_now.resize(n_nodes, None);
                }
                self.paint.offset_snap_now[i] = Some((off_d_now, off_travel));
            }
            let rigid = [pixel_snap::quantize_px(pinh.rigid[0] * s), scroll_pose::quantize_rigid_y(pinh.rigid[1], pcold.scroll_rigid_err, pcold.snap_phase, pcold.snap_phase_err, s)];
            let eff_shift = pixel_snap::rigid_shift_px(rigid, pcold.rigid_corr, pcold.rigid_gliding);
            let exact_snap = !snap_disabled && (off_d_rest != [0.0; 2] || pcold.in_scroll);
            let sz = [n.local.w * size_frac[0].unwrap_or(1.0), n.local.h * size_frac[1].unwrap_or(1.0)];
            let sp = scroll_pose::resolve_scroll_pose_y(
                &self.scene, n.id, masked_pose.map(|mp| mp.exact), r_exact, raw_edges.map(snap_px), [pinh.dx, pinh.dy], row_h,
                n.vis.origin, size_frac, sz, off_d_rest, &pinh, &pcold, rigid[1],
                self.paint.pixel_snap.layer_rigid_y(pcold.snap_layer), if screen_box { sc } else { own_sc }, sc, unscaled, snap_disabled, is_flight, s,
            );
            let r_paint_exact = sp.r_paint_exact;
            let (self_origin_px, self_delta_px) = (self_origin_state.0.map(|v| v * s), self_origin_state.1.map(|v| v * s));
            let snap_layer = if can_snap && opens_snap_layer {
                self.paint.pixel_snap.layer_with_shift(n.id, (r_paint_exact, sp.unscaled_px, sc), rigid, eff_shift, pcold.snap_shift_int, pinh.in_cache() || n.vis_flags.cache())
            } else {
                pcold.snap_layer
            };
            let cap_thin = !n.in_flow();
            let (mut r, snap_rest) = if !snaps {
                (r_paint_exact, None)
            } else if rest.is_none() && !press_gliding && frac_rest_edges.is_none() && unscaled {
                self.paint.pixel_snap.at_rest_shifted(n.id, r_paint_exact, rigid, eff_shift, pcold.snap_parent.filter(|_| !marquee_snap), cap_thin)
            } else {
                let growth_row = row_h >= 0.0;
                let mut frac_applied = false;
                // Launches use their children's scroll grid; rounding twice can flip a baseline by a pixel.
                let motion = if exact_snap && unscaled
                    && (!is_flight || (flight_dest.is_none() && has_children && pixel_snap::frames(&n.vis)))
                    && n.above.is_none()
                    && let (Some(rest_key), Some((exact_rest, rest_y64))) = (rest, self.scene.exact_rest_with_y_f64(n.id))
                {
                    let rf = pose::rest_size_frac(&self.scene, n, size_frac);
                    let rsz = [exact_rest.w * rf[0].unwrap_or(1.0), exact_rest.h * rf[1].unwrap_or(1.0)];
                    let rest_x = (off_d_rest[0] == 0.0).then(|| {
                        let rx = pose::apply_size_frac(rest_key.edges(), n.vis.origin, rf);
                        let x0 = rx[0] + pinh.dx;
                        let mut x1 = rx[2] + pinh.dx;
                        let tx = grid(rsz[0], s);
                        if ((x1 - x0) - tx).abs() * s < 1.0 / 32.0 { x1 = x0 + tx; }
                        [snap_px(x0), snap_px(x1)]
                    });
                    frac_applied = true;
                    let r_rest_paint = scroll_pose::paint_exact_rect(
                        exact_rest, rest_y64, rest_x, [pinh.dx, pinh.dy], -1.0, n.vis.origin, rf, rsz,
                        off_d_rest, pinh.rigid[1], pcold.scroll_dy_err, pcold.scroll_rigid_err,
                        rigid[1], pcold.in_scroll, pcold.snap_phase_exact, s,
                    );
                    Some(pixel_snap::motion_from_px(r_paint_exact, r_rest_paint, rest_key, growth_row))
                } else {
                    pixel_snap::motion(&p, rest, s, n.above.is_some(), growth_row)
                };
                let motion = pixel_snap::with_offset_motion(motion, raw_edges, press_off_by, s);
                let motion = if !frac_applied && let Some(re) = frac_rest_edges {
                    pixel_snap::with_frac_motion(motion, raw_edges, re, s)
                } else {
                    motion
                };
                let raw = if unscaled { r_paint_exact } else { sp.unscaled_px };
                let snap_ctx = pixel_snap::RigidSnap {
                    rigid, shift: eff_shift, self_origin: self_origin_px, self_delta: self_delta_px,
                    off_d_rest, off_d_now, off_travel, parent_off_shift, parent_off_travel, cap_thin,
                };
                self.paint.pixel_snap.snapped(n.id, motion, (r_paint_exact, raw), snap_ctx, (snap_layer, sc), pcold.snap_parent.filter(|_| !marquee_snap))
            };
            if snaps && unscaled && !snap_disabled && snap_layer == 0 && !is_flight && n.above.is_none()
                && size_frac[1].is_none() && !press_gliding && frac_rest_edges.is_none()
                && let Some(b) = scroll_pose::growth_row_snapped_bottom(
                    &self.scene, n.id, masked_pose.map(|mp| mp.exact), rest, presented_y, r_paint_exact[3],
                    row_h, if self.is_exiting(n.id) { 0.0 } else { n.local.h }, off_d_rest[1], &pinh, &pcold, rigid[1], s,
                )
            {
                r[3] = b;
            }
            let hairline_alpha = if n.vis.cold.get().is_some_and(|c| c.hairline) {
                let (hr, a) = pixel_snap::hairline(r, r_paint_exact);
                r = hr;
                a
            } else {
                1.0
            };
            let mut growth_card_clamped = false;
            if let Some([inset_b, min_h]) = n.vis.cold.get().and_then(|c| c.growth_card)
                && !n.instant_changes()
                && let Some(gb) = pcold.growth_bottom
            {
                let target_b = (gb - inset_b * sc * s).max(r[1] + min_h * sc * s);
                if r[3] > target_b + 0.5 && target_b >= r[1] {
                    r[3] = target_b;
                    r_exact[3] = target_b;
                    growth_card_clamped = true;
                }
            }
            let (w, h) = ((r[2] - r[0]).max(0.0), (r[3] - r[1]).max(0.0));
            // `El::rotate`: this subtree draws into a layer turned about its origin.
            // The layer takes the clips from above; the node's own clips apply inside, upright.
            let mut turn_pivot = pose::turn_pivot(flight_dest, n.vis.origin, rect_pt, centre_to, s);
            if flight_dest.is_none() && let Some(py) = sp.pivot_y_px { turn_pivot[1] = py; }
            let own_turn = match gpu_presence_k {
                Some(k) => resolve_presence_scale_turn(k, turn_pivot),
                None => resolve_own_turn(p.transform.rotate, own_rotate_x, own_rotate_y, &n.vis, turn_pivot, sc * s),
            };
            let (node_turn, turn_index) = if pinh.turn == 0 && own_turn.is_none() {
                (None, 0)
            } else {
                let mut outer_clip = intersect(pinh_clips.0, clip);
                if let Some((mask, _)) = rounded { outer_clip = intersect(outer_clip, mask); }
                compose_turn_scaled(&mut self.paint.turn_scratch, pinh.turn, own_turn, ([r[0], r[1], w, h], outer_clip), gpu_presence_k.unwrap_or(1.0))
            };
            let row_mask = self.paint.row_mask_at(i);
            let direct_turn = match own_turn {
                Some(crate::render::LayerTransform::Rotate { angle, pivot }) if !self.motion.has_retreating_shadows(n.id) => {
                    can_direct_rotate_leaf(&self.tree.nodes, i, next, &p, rounded, row_mask, hairline_alpha,
                        &self.scene, &self.tree.node_index, default_ring == Some(i) || self.forced_default_ring(i))
                        .map(|kind| (angle, pivot, kind))
                }
                _ => None,
            };
            let direct_shape_turn = direct_turn.map(|(a, pv, _)| (a, pv));
            if matches!(direct_turn, Some((_, _, DirectTurn::Box { overlap: true }))) && effective_opacity > 0.001
                && (paint_own * pinh.paint_opacity < 0.999 || rounded.is_some() || fade != [0.0; 4]) { isolate = true; }
            let mut turned_layer_idx = None;
            if let Some(lt) = own_turn {
                let empty_clip = !(clip[2] > clip[0] && clip[3] > clip[1])
                    || (!pinh.in_cache() && node_turn.is_some_and(|t| !(t.outer_clip[2] > t.outer_clip[0] && t.outer_clip[3] > t.outer_clip[1])));
                if direct_shape_turn.is_none() && !pinh.skip_paint() && !node_turn.is_some_and(Turn::is_singular) && !empty_clip {
                    if is_flight { let fs = self.fade_stops(); layers::maybe_isolate_flight_fade_stops(i, n.id, true, false, self.paint.is_snapshot(), self.motion.flight_clips(), fs, [r[0], r[1], w, h], (&mut clip, &mut fade, &mut fade_origin), &mut self.instances, &mut layers, self.surfaces.len()); }
                    turned_layer_idx = snapshot::open_turned_or_snapshot(&mut self.paint, &mut self.instances, &mut layers, (i, n.key.as_deref(), self.surfaces.len()),
                        [r[0], r[1], w, h], lt, (&mut clip, &mut fade, &mut fade_origin, &mut rounded), s);
                    if gpu_presence_k.is_some() && let Some(t_idx) = turned_layer_idx {
                        self.instances[t_idx].fill[0] = 1.0;
                    }
                } else if direct_shape_turn.is_none() {
                    let next_clip = if node_turn.is_some_and(Turn::is_singular) || empty_clip { [0.0; 4] } else { NO_CLIP };
                    (clip, fade, fade_origin, rounded) = (next_clip, [0.0; 4], NO_CLIP, None);
                }
                pinh_clips.0 = NO_CLIP;
                pcold.fade = [0.0; 4];
                pcold.fade_origin = NO_CLIP;
            }
            // Where the node shows on screen, upright: the turned box's bounds.
            let mut screen_r = [r_exact[0], r_exact[1], r_exact[2].max(r_exact[0]), r_exact[3].max(r_exact[1])];
            if let Some(t) = node_turn { screen_r = t.bbox(screen_r); }
            self.paint.drawn[i] = [screen_r[0] / s, screen_r[1] / s, (screen_r[2] - screen_r[0]) / s, (screen_r[3] - screen_r[1]) / s];
            if cover.is_none() { self.paint.set_drawn_scale(i, sc, n_nodes); }
            let radii = p.radius.0.map(|v| v * sc * s);

            let mut growth_bottom = pcold.growth_bottom;
            let mut mixed_mask_fade = if !p.mask.is_none() || row_mask >= 0.0 || growth_card_clamped {
                self.apply_node_mask_and_row_fade(i, &p, r, sc * s, row_mask, growth_card_clamped, pcold.growth_bottom, &mut growth_bottom, (&mut clip, &mut fade, &mut fade_origin))
            } else { None };
            let m = filter_margin + 2.0;
            let vis_r = paint_content::clip::expand_text_line_layout_x(n, self.tree.tables.node_inset(n), screen_r, sc, s);
            let eff_vp = self.paint.retained_leaf_vp_px(vp, self.instances.len());
            let mut visible = match node_turn {
                None => {
                    let vis_clip = if pinh.in_cache() { intersect(pinh_clips.0, clip) } else { clip };
                    // Under a clip with no area nothing draws, however near its edge.
                    vis_clip[2] > vis_clip[0] && vis_clip[3] > vis_clip[1]
                        && vis_r[2] >= vis_clip[0].max(eff_vp[0]) - m
                        && vis_r[0] <= vis_clip[2].min(eff_vp[2]) + m
                        && vis_r[3] >= vis_clip[1].max(eff_vp[1]) - m
                        && vis_r[1] <= vis_clip[3].min(eff_vp[3]) + m
                }
                Some(t) if !t.is_singular() => {
                    let lc = if direct_shape_turn.is_some() { NO_CLIP } else { intersect(pinh_clips.0, clip) };
                    let oc = t.outer_clip;
                    lc[2] > lc[0] && lc[3] > lc[1] && oc[2] > oc[0] && oc[3] > oc[1] && r[2] >= lc[0] - m && r[0] <= lc[2] + m && r[3] >= lc[1] - m && r[1] <= lc[3] + m
                        && screen_r[2] >= oc[0].max(vp[0]) - m
                        && screen_r[0] <= oc[2].min(vp[2]) + m
                        && screen_r[3] >= oc[1].max(vp[1]) - m
                        && screen_r[1] <= oc[3].min(vp[3]) + m
                }
                Some(_) => false,
            };
            self.paint.seen.set(i, visible);

            if has_loops && paint_state::PaintState::slide_pair(&self.tree.nodes, &self.motion, i) { slide_outer = Some((i, clip, pinh_clips.0)); }
            let (loop_clip, loop_pinh_clip) = match (counter_slide_parent, slide_outer) {
                (Some(pr), Some((sp, oc, op))) if sp == pr => (oc, op),
                _ => (clip, pinh_clips.0),
            };
            // A loop at its brightest under one 8-bit step can't be seen: let it sleep.
            let loop_vis = pose::loop_visible(&self.tree.nodes, &self.scene, i, counter_slide_parent, r, loop_clip, loop_pinh_clip, vp, filter_margin, s, node_turn, direct_shape_turn.is_some());
            if has_loop && self.frame.live.visible() && base_opacity >= 1.0 / 255.0 && !loop_held && loop_vis {
                self.motion.schedule_loop_wake(&mut self.paint, &self.scene, self.clock, self.time_scale, node_id, lnow, now, &mut ambient);
            }

            if self.tree.has_retained_layer {
                self.maybe_open_retained_layer(super::retained::RetainedOpenArgs { node_index: i, scale: s, r_px: r, r_exact, clip_px: clip, fade, fade_origin, parent_rigid: pinh.rigid, has_rounded_clip: rounded.is_some(), is_turned: node_turn.is_some() || own_turn.is_some(), in_cache: active_cache.is_some(), blur, lifted: is_flight || raised, isolate, layer_depth: layers.len() }, fallback_baked, &mut clip, &mut pinh_clips.0, &mut rounded, &mut visible);
                if self.retained_capture_is_node(i) && clip == NO_CLIP { mixed_mask_fade = None; }
            }
            let layers::LayerScope {
                o, skip_paint, in_cache, open_cache, blur_hole, effect_emitted, glyphs_clear,
                hit_clip, hit_fade, hit_origin, primitive_start, surface_start, layer_round,
            } = self.open_node_layers(layers::NodeLayers {
                i, s, now, p: &p, pinh: &pinh, pinh_clips, pcold: &pcold, r, r_exact: r_paint_exact, radii, w, h, sc,
                scale_target: p_scale_tracked.then_some(scale_target),
                m, base_own, base_opacity, effective_opacity, paint_own, loop_value, loop_vis, hairline_alpha, mark, visible, dissolve,
                additive_parent, is_flight, allow_cache: !self.paint.is_snapshot(), own_turn, gpu_presence_k, turned_layer_idx,
                node_turn: node_turn.as_ref(), next, scale_motion, vp, paint_state_hash, glyph_count,
                clip: &mut clip, fade: &mut fade, fade_origin: &mut fade_origin, rounded: &mut rounded,
                isolate: &mut isolate, mixed_mask_fade: mixed_mask_fade.as_ref(), layers: &mut layers, active_cache: &mut active_cache,
            });

            let first_instance = self.instances.len();
            let n = &self.tree.nodes[i];
            // Native input readiness follows focus, not entrance opacity. An input
            // mounting at opacity zero still needs its IME area in this frame.
            let input_caret = n.input.as_ref().filter(|input| input.edit.focused && self.can_focus(i) && !self.node_disabled(i))
                .filter(|_| !self.motion.flights().iter().any(|f| n.key.as_deref() == Some(&f.source_key)
                    && f.alphas(f.destination, now, self.reduced_motion).0 > 0.0))
                .and_then(|_| input_caret(n, self.tree.tables.node_inset(n), r, sc, s, gliding, &mut self.edit.input_scroll));
            if let Some((_, area)) = input_caret {
                if n.input.as_ref().is_some_and(|input| !input.edit.is_secure()) && !self.is_node_read_only(i) {
                    self.ime_area = Some(transform_ime_area(area, node_turn, s));
                    self.edit.ime_option_as_alt = crate::OptionAsAlt::None;
                    self.edit.ime_purpose = crate::ImePurpose::Normal;
                }
            } else if n.ime_cursor() && self.ime_area.is_none() && self.allowed(i) && !self.subtree_exiting(i) {
                self.ime_area = Some(transform_ime_px(r, node_turn, s));
                self.edit.ime_option_as_alt = n.ime_option_as_alt();
                self.edit.ime_purpose = n.ime_purpose();
            }
            let paint_visible = clip[2] > clip[0] && clip[3] > clip[1] && if in_cache {
                let cr = direct_shape_turn.map_or_else(
                    || paint_content::clip::expand_text_line_layout_x(n, self.tree.tables.node_inset(n), r, sc, s),
                    |(angle, pivot)| Turn::from_layer(crate::render::LayerTransform::Rotate { angle, pivot }, [r[0], r[1], w, h], NO_CLIP).bbox(r),
                );
                cr[2] >= clip[0] - filter_margin - 2.0
                    && cr[0] <= clip[2] + filter_margin + 2.0
                    && cr[3] >= clip[1] - filter_margin - 2.0
                    && cr[1] <= clip[3] + filter_margin + 2.0
            } else {
                visible
            };
            let painted = !skip_paint && effective_opacity > 0.001 && o > 0.001 && paint_visible;
            let loop_drawn = has_loop && (((visible || loop_vis) && (base_opacity >= 1.0 / 255.0 || painted)) || in_cache || self.paint.keep.cycles.open_slide_owns(i));
            if loop_drawn && !loop_still { self.paint.keep.cycles.note_drawn_loop(i); }
            if painted && (n.looping.is_some() || loop_value.is_some()) { self.paint.fast.had_painted_loop = true; }
            debug_assert!(!pinh.anchor_hidden(), "anchored overlay {:?} reached paint without a resolved anchor", n.path);
            // Unpulled out of sight, a video still counts, so a scroll across a clip edge doesn't commit.
            #[cfg(feature = "media")]
            if !painted && let Some((surface, _)) = &n.vis.surface { video_signature = crate::runtime::hooks::fold_unpulled_video(video_signature, surface); }
            self.paint.node_animated_icon = false;
            self.paint.node_image = paint_keep::NodeImage::None;
            let un_snapped_offset = n.vis.offset != [0.0; 2] && !own_offset_snapped && !no_off_snap;
            let shape_origin = if off_d_rest == [0.0; 2] {
                [rect_pt[0], rect_pt[1]]
            } else {
                [r_paint_exact[0] / s, r_paint_exact[1] / s]
            };
            if marquee_snap && loop_drawn {
                let mq_ok = can_snap && !snap_disabled && !gliding && !isolate && !skip_paint && !in_cache && unscaled && own_offset_snapped && node_turn.is_none();
                let key_ix = self.tree.has_above.then(|| self.tree.key_index_for(&self.tree.nodes, self.commit.commit_gen())).flatten();
                self.paint.note_marquee(&self.tree.nodes, (self.tree.has_above, key_ix), &self.motion, &self.scene, self.instances.len(), s, self.viewport, &pinh, &pcold, i, mq_ok, [clip, fade, fade_origin]);
            }
            let (faded_slot, text_start) = if painted {
                let leaf_vp = self.paint.retained_leaf_vp_px(vp, self.instances.len());
                self.paint_or_snapshot_node_box(primitives::NodePaint {
                    i, s, now, pinh: &pinh, pinh_clip: pinh_clips.0, pcold: &pcold, r, r_exact: r_paint_exact, raw_edges,
                    shape: (snaps, shape_origin, shape_size),
                    radii, w, h, sc, scale_ratio: 1.0, baked_stroke_scale: 1.0,
                    o: o * hairline_alpha,
                    base_own, hairline_alpha, effective_opacity, base_opacity,
                    draw: p.draw,
                    m, clip, hit_clip, fade, fade_origin, rounded, vp: leaf_vp, pressed, press_to, loop_value, blur_hole,
                    effect_emitted, cover, scale_motion, scale_lands_at_one,
                    snap_rest: snap_rest.as_ref(),
                    next, default_ring, primitive_start, mark, isolate, in_cache, skip_paint, in_open_layer: !layers.is_empty(),
                    loop_vis, gliding, pos_gliding, unscaled, un_snapped_offset, turn_index, direct_shape_turn,
                    // An inactive window's field keeps its focus and its IME area but draws no
                    // caret, as a native field and a browser's: keys go to another window.
                    caret: input_caret.map(|(caret, _)| caret).filter(|_| self.caret_window_focused()),
                    video_clock, sel_ranges: &sel_ranges, mark_ranges: &mark_ranges, video_signature: &mut video_signature, glyph_count: &mut glyph_count,
                })
            } else {
                (None, None)
            };
            self.finish_node_paint(finish::NodeFinish {
                i, n_nodes, s, p: &p, pinh: &pinh, pinh_clip: pinh_clips.0, pcold: &pcold, parent_cold, parent_clip_id, first_instance,
                primitive_start, surface_start, faded_slot, text_start, glyphs_clear, r, r_exact,
                r_paint_exact, rect_pt, screen_r, sc, scale_target, scale_lands_at_one, p_scale_tracked, unscaled,
                can_snap, gliding, pos_gliding, steps, snap_disabled, opens_snap_layer, snap_layer, snap_rest,
                off_d_rest, un_snapped_offset, direct_shape_turn, clip, fade, fade_origin, rounded, layer_round,
                hit_clip, hit_fade, hit_origin, mark, o, effective_opacity, hit_opacity, kids_fade,
                group, hover_owner, group_hidden, pressed, press_to, press_k: if screen_text { 1.0 } else { press_k }, press_anchor,
                hit_press_off, press_off_by, anchor, anchor_to,
                exact_anchor: sp.has_exact_anchor.then_some([sp.exact_anchor_y, sp.exact_anchor_to_y]), blur, m, visible, isolate,
                in_cache, open_cache, skip_paint, is_flight, raised, own_scale_moving,
                scale_motion, cover, own_turn, node_turn, turn_index, growth_bottom,
                in_open_layer: !layers.is_empty(), own_faded: paint_own < 1.0 || cycle_iso, loop_drawn, layers: &mut layers,
            });
            if self.tree.has_retained_layer { self.activate_retained_viewport_children(i, layers.len()); }
        }
        if !retry && !self.paint.is_masked_snapshot_pass() && self.tree.has_retained_layer {
            self.keep_close(None, &mut layers, &mut active_cache, &mut glyph_count);
            self.close_layers(None, &mut layers, &mut active_cache, &mut glyph_count);
            if self.take_retained_fallback_retry(&mut layers) { retry = true; continue; }
        }
        break self.finish_paint_frame(layers, active_cache, glyph_count, video_signature, ambient);
        }
    }
}

/// Maps a logical-point `[x, y, w, h]` IME area through `node_turn` (device-pixel edges) at `s`.
pub(in crate::runtime) fn transform_ime_area(area: [f32; 4], node_turn: Option<Turn>, s: f32) -> [f32; 4] {
    if !(s.is_finite() && s > 0.0) { return [0.0; 4]; }
    match node_turn {
        Some(t) => transform_ime_px([area[0] * s, area[1] * s, (area[0] + area[2].max(0.0)) * s, (area[1] + area[3].max(0.0)) * s], Some(t), s),
        None if area.iter().all(|v| v.is_finite()) => area,
        None => [0.0; 4],
    }
}

/// Maps device-pixel edges `r` through `node_turn` into a finite logical-point `[x, y, w, h]` IME area.
pub(in crate::runtime) fn transform_ime_px(r: [f32; 4], node_turn: Option<Turn>, s: f32) -> [f32; 4] {
    if !(s.is_finite() && s > 0.0) { return [0.0; 4]; }
    let r_px = [r[0], r[1], r[2].max(r[0]), r[3].max(r[1])];
    let b = node_turn.map_or(r_px, |t| t.bbox(r_px));
    let out = app_ime::area([b[0], b[1], b[2].max(b[0]), b[3].max(b[1])], s);
    if out.iter().all(|v| v.is_finite()) { out } else { [0.0; 4] }
}
