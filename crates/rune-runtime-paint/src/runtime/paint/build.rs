//! Frame paint pass: `Scene` presented poses, clips, layers and text → GPU `Instance`s.
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

#[doc(hidden)] pub mod cold;
#[doc(hidden)] pub mod drag_preview;
#[doc(hidden)] pub mod finish;
#[doc(hidden)] pub use finish::StickyFrameTable;
#[doc(hidden)] pub mod hit_geom;
#[doc(hidden)] pub mod layers;
#[doc(hidden)] pub mod motion_cold;
#[doc(hidden)] pub mod pose;
#[doc(hidden)] pub mod primitives;
#[doc(hidden)] pub mod scaled;
#[doc(hidden)] pub mod scroll_pose;
#[doc(hidden)] pub mod slow_paths;
#[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub mod snapshot;
#[cfg(not(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers"))))]
#[path = "build/snapshot"]
#[doc(hidden)] pub mod snapshot {
    #[path = "stub.rs"]
    #[doc(hidden)] pub mod stub;
    #[doc(hidden)] pub use rune_runtime::runtime::paint::build::snapshot::types;
    pub use types::{
        CaretKind, FrameSnapshot, PaintCluster, PaintCommand, PaintTextRun, RoundedBox,
        SnapshotFrame, UnsupportedPaint,
    };
    #[doc(hidden)] pub use stub::SnapshotRecorder;
    #[doc(hidden)] pub use stub::open_turned_or_snapshot;
}
#[doc(hidden)] pub mod spatial_scope;
#[doc(hidden)] pub mod subtree;

impl PaintBuildCoreExt for RuntimeCore {
    fn build(&mut self) -> bool {
        let (_paint_time, _blend) = (crate::runtime::host_hooks::frame_profile_scope(crate::frame::profile::Phase::Paint), crate::theme::scope(self.paint.srgb_blend));
        self.motion.landed.flush_pending();
        let s = self.env.scale;
        if spatial::spatial_nodes_enabled() && !self.paint.is_masked_snapshot_pass() {
            let prev_hit = self.tree.hit_geom_gen;
            if self.try_spatial_pure_scroll(s) {
                return self.finish_spatial_pure_scroll_interaction(self.tree.hit_geom_gen != prev_hit);
            }
        }
        let (snap_px, mut retry, mut retained_retried) = (|v: f32| grid(v, s) * s, false, false);
        loop {
        let finish::PaintFrameInit {
            video_clock, mut video_signature, n_nodes, sel_ranges, mark_ranges,
            now, vp, mut glyph_count, mut ambient, mut layers,
            paint_state_hash, flying, tree_order, default_ring, build_guard: _build_guard, mut active_cache,
        } = self.begin_paint_frame(s, retry);
        // One past the subtree the last one copied from the last paint.
        let (has_loops, blur_allowed) = (!self.motion.loops_is_empty(), self.host.blur_allowed());
        let is_snapshot = self.paint.is_snapshot();
        let has_snapshot = is_snapshot && self.paint.fast.get().is_some_and(|fast| fast.snapshot.is_some());
        let is_cpu = self.host.renderer_kind.is_cpu();
        let cohort_ok = !is_snapshot && !is_cpu && blur_allowed;
        let mut has_static_scales = self.paint.static_scales.get().is_some_and(|scales| !scales.is_empty());
        let (mut skip_to, mut slide_outer) = (0, None::<(usize, [f32; 4], [f32; 4])>);
        let mut origin_stack = [(0usize, NodeId(0), [0.0f64; 2]); 64];
        let mut origin_len = 0usize;
        for paint_index in 0..n_nodes {
            if paint_index < skip_to { continue; }
            let i = if tree_order { self.paint.layer_paint_order[paint_index] as usize } else { paint_index };
            if self.paint.paint_rank.is_some() {
                self.record_paint_rank_cold(n_nodes, i, paint_index);
            }
            let node_id = self.tree.node(i).id;
            let node_parent = self.tree.node(i).parent();
            // A lifted flight paints outside every ancestor's layer, above the whole window.
            // `El::matched_in_place` keeps the flight in its destination's paint order and layers.
            let is_flight = flying && self.motion.flying.iter().any(|f| f.0 == node_id);
            let flight_in_place = is_flight && self.tree.node(i).vis.flight_in_place && !self.motion.launches().launched(node_id);
            let lift = is_flight && !flight_in_place;
            let raised = (self.tree.node(i).vis_flags.raise() || (tree_order && self.paint.is_lifted_anchor(i))) && !lift;
            if lift || raised {
                self.keep_close(None, &mut layers, &mut active_cache, &mut glyph_count);
                self.close_layers(None, &mut layers, &mut active_cache, &mut glyph_count);
            }
            self.keep_close(Some(node_parent), &mut layers, &mut active_cache, &mut glyph_count);
            self.close_layers_for_node(i, node_parent, &mut layers, &mut active_cache, &mut glyph_count);
            if self.paint.spatial.has_open() || ((lift || raised) && self.paint.spatial.is_active_entries()) { self.close_spatial_scopes_for_node(node_parent, lift || raised); }
            if !tree_order && !self.paint.spatial.has_open() && !self.commit.eager_scroll_cull.is_empty() && !lift && !raised
                && let Some(len) = self.try_skip_deferred_cull_run(i, node_parent, vp, tree_order)
            { skip_to = paint_index + len; continue; }
            self.keep_open(i, glyph_count);
            let mut pinh = node_parent.map_or_else(|| self.root_inh(), |pr| self.paint.inh_scratch[pr]);
            if self.tree.node(i).hidden() {
                self.skip_hidden_paint_node(i, pinh);
                continue;
            }
            let n = self.tree.node(i);
            if n.material.is_some() { self.paint.has_materials = true; }
            if n.vis.has_surface() { self.paint.fast.or_insert().had_any_surface = true; }
            let next_is_child = if tree_order {
                self.paint
                    .layer_paint_order
                    .get(paint_index + 1)
                    .is_some_and(|&j| self.tree.node(j as usize).parent() == Some(i))
            } else {
                i + 1 < n_nodes && self.tree.node(i + 1).parent() == Some(i)
            };
            let presented_opt = match node_parent {
                None => {
                    origin_len = 0;
                    match self.scene.presented_resting_with_parent_origin(node_id, [0.0, 0.0]) {
                        Some((p, origin)) if p.parent.is_none() => {
                            if next_is_child {
                                origin_stack[0] = (i, node_id, origin);
                                origin_len = 1;
                            }
                            Some(p)
                        }
                        _ => self.scene.presented(node_id),
                    }
                }
                Some(pr) => {
                    while origin_len > 0 && origin_stack[origin_len - 1].0 != pr {
                        origin_len -= 1;
                    }
                    if origin_len > 0 {
                        let (_, pr_id, pr_origin) = origin_stack[origin_len - 1];
                        match self.scene.presented_resting_with_parent_origin(node_id, pr_origin) {
                            Some((p, origin)) if p.parent == Some(pr_id) => {
                                if next_is_child && origin_len < origin_stack.len() {
                                    origin_stack[origin_len] = (i, node_id, origin);
                                    origin_len += 1;
                                }
                                Some(p)
                            }
                            _ => self.scene.presented(node_id),
                        }
                    } else {
                        self.scene.presented(node_id)
                    }
                }
            };
            let Some(mut p) = presented_opt else { continue };
            if !blur_allowed { p.blur = 0.0; }
            let masked_pose = has_snapshot.then(|| self.paint.fast.get().and_then(|fast| fast.snapshot.as_deref()).and_then(|rec| rec.masked_pose(i))).flatten();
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
            if pinh.anchor_hidden() || super::super::commit::inline::is_elided_inline_child(&self.tree.nodes, self.tree.geom(&self.commit.layout), i) {
                self.skip_hidden_paint_node(i, pinh);
                continue;
            }
            let sticky_reveal = n.sticky.as_ref().and_then(|s| s.reveal);
            let mut pinh_clips = self.paint.inh_clips_of(&pinh);
            let mut pcold_buf: Option<InhCold> = None;
            // A stuck header's title (its first child) fades as the next header comes up.
            if parent_cold != 0 && self.paint.inh_cold_of(&pinh).first_fade < 1.0 {
                self.apply_sticky_first_fade_cold(i, node_parent, &mut pinh, &mut pcold_buf);
            }
            // `El::stuck_reveal`: shown as far as its sticky parent has held.
            if let Some(span) = sticky_reveal
                && let Some(pr) = node_parent
            {
                self.apply_sticky_reveal_cold(pr, span, &mut pinh);
            }
            self.apply_row_pose(i, &mut pinh, &mut pcold_buf, s);
            if self.tree.node(i).above.is_some()
                && !self.apply_anchored_overlay_cold(i, node_id, parent_cold, &p, &mut pinh, &mut pcold_buf)
            {
                continue;
            }
            let kids_fade = if self.tree.has_sticky { self.apply_sticky_inh(i, node_parent, &p, &mut pinh, &mut pinh_clips, &mut pcold_buf, &layers) } else { 1.0 };
            if self.paint.spatial.frame_enabled && !self.paint.spatial.promoted_live_rects.is_empty() { self.try_open_spatial_live_rect(i, &p, &pinh, pinh_clips, pcold_buf.as_ref(), &layers, is_flight, raised, s); }
            let node_vp = self.paint.spatial.active_cull_vp(vp);
            let fallback_baked = self.tree.has_retained_layer.then(|| self.maybe_prepare_retained_fallback_paint(i, s, &mut pinh, &mut pcold_buf)).flatten();
            #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
            if tree_order {
                self.paint.keep.or_insert().cur_paint_index = paint_index;
            }
            if self.tree.has_sticky && self.tree.has_retained_layer { self.maybe_open_retained_stationary_span(i); }
            if fallback_baked.is_none()
                && !(self.tree.has_retained_layer && self.is_lazy_chrome_arm_node(i))
                && let Some(len) = self.keep_or_paint(i, &pinh, pinh_clips, pcold_buf.as_ref(), &mut glyph_count, tree_order)
                    .or_else(|| (!self.paint.spatial.is_owner_of_top(i)).then(|| self.try_skip_offscreen_subtree(i, &pinh, pinh_clips, pcold_buf.as_ref(), parent_cold, parent_clip_id, node_vp, s, tree_order)).flatten())
            {
                if self.tree.has_sticky && self.tree.has_retained_layer { self.close_retained_stationary_span_if_node(i); }
                skip_to = paint_index + len;
                continue;
            }
            if raised {
                self.reopen_raised_for_build_cold(node_parent, &mut pinh, &mut pinh_clips, &mut pcold_buf, &mut layers, s);
            }
            let flight_dest = if is_flight {
                self.resolve_flight_inh_cold(i, node_id, node_parent, flight_in_place, presented_y, s, &mut pinh, &mut pinh_clips, &mut pcold_buf)
            } else {
                None
            };
            let pmod = *self.paint.inh_mod_of(&pinh);
            let n = self.tree.node(i);
            let mark = if n.vis.mark != 0 { n.vis.mark } else { pmod.mark };
            let mut own = p.opacity;
            // An actively running presence entrance (not delayed or frozen) takes hits at its
            // pre-entrance opacity from frame 0, while visual paint still fades from 0.
            let entering_own = if p.phase == rune_motion::Phase::Entering && (self.scene.store().is_moving(n.id, prop::PRESENCE) || self.scene.store().is_moving(n.id, prop::PRESENCE_OPACITY)) {
                self.scene.get(n.id, prop::OPACITY).unwrap_or(n.vis.opacity).clamp(0.0, 1.0)
            } else {
                own
            };
            let g_hov = group_factor(&self.scene, self.kbd.focus.keyboard(), self.kbd.focus.path(), n, 1.0);
            let g_now = group_factor(&self.scene, self.kbd.focus.keyboard(), self.kbd.focus.path(), n, group_lit(&self.scene, n, pmod.group));
            let mut hit_own = entering_own * g_hov;
            own *= g_now;
            let pcold_in = pcold_buf.as_ref().unwrap_or_else(|| self.paint.inh_cold_of(&pinh));
            let group_hidden = pcold_in.group_hidden || g_now < g_hov;
            let base_opacity = (own * pinh.opacity).clamp(0.0, 1.0);
            let hover_owner = n.vis.tracks_hover_paint() || n.vis_flags.hover_group();
            let group = if hover_owner {
                self.scene.get(n.id, P_HOVER).unwrap_or(0.0).clamp(0.0, 1.0)
            } else {
                pmod.group
            };
            let (pressed, press_to) = match n.vis.cold.get().and_then(|c| c.press_color) {
                Some(c) => (self.scene.get(n.id, P_PRESS).unwrap_or(0.0).clamp(0.0, 1.0), Some(c)),
                None => (pcold_in.pressed, pcold_in.press_to),
            };
            let (mut clip, mut fade) = (pinh_clips.1, pcold_in.paint_fade);
            let mut fade_origin = pcold_in.paint_fade_origin;
            let mut rounded = pcold_in.rounded;
            // Loops and reveals run on the node's clock (`El::time_scale`).
            let base_own = own;
            let motion_cold::NodeLoopSample {
                has_loop,
                lnow,
                loop_value,
                loop_held,
                loop_still,
                loop_scale,
                own_loop_scaling,
            } = if has_loops
                && let Some(track) = self.motion.loop_track(n.id)
            {
                motion_cold::sample_node_loop_cold(track, &self.scene, n, self.clock, self.reduced_motion, &mut own, &mut hit_own)
            } else {
                motion_cold::NodeLoopSample::none(self.t, self.reduced_motion)
            };
            let effective_opacity = (own * pinh.opacity).clamp(0.0, 1.0);
            let hit_opacity = (hit_own * pmod.hit_opacity).clamp(0.0, 1.0);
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
            let has_children = next.is_some_and(|j| self.tree.node(j).parent() == Some(i));
            let mut isolate = effective_opacity > 0.001 && (p.blur > 0.0 || dissolve
                || additive_parent || (paint_own > 0.001 && (paint_own < 1.0 || cycle_iso)
                    && (has_children
                        || n.vis.resolve_shape(shape_size, s, self.paint.passive_shape_mode).is_some_and(|sh| sh.overlaps())
                        || (n.vis.layer_opacity < 1.0 && own_paints(n) + usize::from(n.vis.shadows.is_empty() && self.motion.has_retreating_shadows(n.id)) >= 2))));
            let nt = self.tree.geom(&self.commit.layout).target(&self.tree.nodes, i);
            let (press_k, state_scale_end, state_scale_anim) = pose::interaction_scales(&self.scene, n, nt);
            let press_xy = presented_press_scale_xy(&self.scene, n, nt);
            let has_press_offset = n.handlers.get().is_some_and(|h| h.press_offset.is_some());
            let press_off = if has_press_offset {
                [self.scene.get(n.id, P_PRESS_OX).unwrap_or(0.0), self.scene.get(n.id, P_PRESS_OY).unwrap_or(0.0)]
            } else {
                [0.0; 2]
            };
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
            let scale_settling = if p_scale_target.is_some()
                || tracked_scale != 1.0
                || has_live_scale
                || has_static_scales
            {
                let res = motion_cold::update_static_scale_cold(&mut self.paint, n.id, p_scale_target, tracked_scale, self.t, self.settled, has_live_scale);
                has_static_scales = self.paint.static_scales.get().is_some_and(|scales| !scales.is_empty());
                res
            } else {
                false
            };
            let own_scale_anim = state_scale_anim || p_scale_anim || own_loop_scaling;
            let presence_anim = store.is_animating(n.id, prop::PRESENCE);
            let presence_scales = presence_anim && self.scene.presence_scales(n.id);
            let prop_scale_anim = store.is_animating(n.id, prop::SCALE);
            let (own_rotate_x, own_rotate_y) = (presented_rotate_x(&self.scene, n), presented_rotate_y(&self.scene, n));
            let own_has_3d = own_rotate_x != 0.0 || own_rotate_y != 0.0 || n.vis.has_transform_3d();
            let other_scale_active = prop_scale_anim || own_scale_anim || scale_settling || has_live_scale
                || (static_k - 1.0).abs() > 1e-5 || (press_k - 1.0).abs() > 1e-5 || press_xy.is_some() || loop_scale.is_some();
            let pcold_sc = pcold_buf.as_ref().unwrap_or_else(|| self.paint.inh_cold_of(&pinh));
            let gpu_presence_k = gpu_presence_scale(
                &self.tree.nodes, self.commit.memo.present_len, i, &p, &pinh, pcold_sc, is_cpu, is_snapshot,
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
                n, n.vis.resolve_screen_units(pcold_sc.screen_units), is_flight, pmod.scale, own_sc, pinh.scale_motion.max(own_motion), own_motion,
            );
            let (screen_box, screen_text, screen_cancel) = (screen_fit == pose::ScreenFit::Box, screen_fit == pose::ScreenFit::Text, screen_fit != pose::ScreenFit::Scaled);
            let scale_lands_at_one = match screen_fit {
                pose::ScreenFit::Text => true,
                pose::ScreenFit::Box => own_scale_lands_at_one,
                pose::ScreenFit::Scaled => pcold_sc.scale_lands_at_one && own_scale_lands_at_one,
            };
            let p_scale_tracked = match screen_fit {
                pose::ScreenFit::Scaled => !has_live_scale && pinh.scale_motion != ScaleMotion::Live && (p_scale_target.is_some() || pinh.scale_tracked()),
                pose::ScreenFit::Box => !has_live_scale && p_scale_target.is_some(),
                pose::ScreenFit::Text => false,
            };
            let scale_target = if p_scale_tracked { (if screen_box { 1.0 } else { pcold_sc.scale_target }) * own_sc_rest * p_scale_target.unwrap_or(static_k) } else { sc };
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
            let press_off_by = [pcold_sc.press_off_by[0] + own_press_by[0], pcold_sc.press_off_by[1] + own_press_by[1]];
            let (in_anchor, in_anchor_to, in_blur) = (pcold_sc.anchor, pcold_sc.anchor_to, pcold_sc.blur);
            let hit_press_off = [press_off[0] * pmod.scale, press_off[1] * pmod.scale];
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
            let centre_to = [in_anchor_to[0] + (centre[0] - in_anchor[0]) * pmod.scale,
                in_anchor_to[1] + (centre[1] - in_anchor[1]) * pmod.scale];
            let (anchor, anchor_to) = if screen_box {
                let pc = pcold_buf.get_or_insert_with(|| *self.paint.inh_cold_of(&pinh));
                pose::rebase_screen_box(&mut self.paint.inh_mods, &mut pinh, pc, centre, centre_to, sc, 1.0)
            } else if (own_sc - 1.0).abs() > 1e-5 { (centre, centre_to) } else { (in_anchor, in_anchor_to) };
            // A pressed element still hits at its resting size, so a press near its edge stays inside.
            let press_anchor = centre_to;
            let blur = in_blur + p.blur * sc;
            // An effect slot's, text stroke/shadow/line-fill's or outer box-shadow's bleed can reach into view.
            let text_bleed = n.text_spec().map_or(0.0, TextSpec::paint_bleed_pt);
            let shadow_margin = self.shadow_bleed_px(n.id, &n.vis.shadows, 1.5, false, sc * s);
            let mb_margin = if !self.reduced_motion && (n.vis.cold.get().is_some() || n.cold.get().is_some()) {
                motion_cold::motion_blur_margin_cold(n, sc, s)
            } else {
                0.0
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
                pose::update_sticky_frame(&mut self.scroll.sticky_frame, i, n, self.tree.geom(&self.commit.layout).inset(n), raw_edges);
            }
            let base_edges = raw_edges;
            raw_edges = pose::apply_size_frac(raw_edges, n.vis.origin, size_frac);
            // `build()` runs after `Scene` presentation refreshes `Presented.phase` from
            // `presence_public(i)` (resting nodes report `Phase::Present` and `active_presence_blur == 0`).
            if cohort_ok && matches!(p.phase, rune_motion::Phase::Entering | rune_motion::Phase::Exiting { .. }) {
                let cohort_pinh_scale = self.paint.inh_mod_of(&pinh).scale;
                let (pc_anchor, pc_anchor_to) = {
                    let pc = pcold_buf.as_ref().unwrap_or_else(|| self.paint.inh_cold_of(&pinh));
                    (pc.anchor, pc.anchor_to)
                };
                layers::record_presence_blur_cohort_tree(&mut self.paint.presence_blur_cohort, &self.tree, &self.scene, self.commit.memo.present_len, true, i, raw_edges, cohort_pinh_scale, pc_anchor, pc_anchor_to, clip, vp, s, p.blur);
            } else if cohort_ok {
                debug_assert!({
                    let b = self.scene.active_presence_blur(node_id);
                    !(b > 0.0 && b.is_finite())
                }, "Presented.phase must stay synchronized with active_presence_blur during paint");
            }
            // A product of 1 (0.5 inside 2.0) can still move the box.
            let mut rect_pt = if let Some(dest) = flight_dest {
                motion_cold::flight_frame_cold(&self.scene, n, &p, own_sc, row_h, dest, Some(self.pointer.flight_rests_mut()))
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
                for (axis, target) in { let (nw, nh) = self.tree.geom(&self.commit.layout).size(n); [nw * size_frac[0].unwrap_or(1.0), nh * size_frac[1].unwrap_or(1.0)] }.into_iter().enumerate() {
                    let target = grid(target, s);
                    if ((rect_pt[axis + 2] - rect_pt[axis]) - target).abs() * s < 1.0 / 32.0 {
                        rect_pt[axis + 2] = rect_pt[axis] + target;
                    }
                }
            }
            // A matched flight scales its laid-out content uniformly to cover the moving rect,
            // centred: `k` and the centring offset in points. A launch flies at its own size.
            let cover = if is_flight && { let (nw, nh) = self.tree.geom(&self.commit.layout).size(n); nw > 0.0 && nh > 0.0 } {
                motion_cold::flight_cover_cold(self.motion.launches(), node_id, n, self.tree.geom(&self.commit.layout).size(n), rect_pt, sc)
            } else { None };
            let mut r_exact = if snap_disabled { rect_pt.map(|v| v * s) } else { rect_pt.map(snap_px) };
            let base_can_snap = !snap_disabled && p.transform.rotate == 0.0 && !own_has_3d && !n.vis.has_layer_affine() && press_xy.is_none();
            let counter_slide_parent = has_loops.then(|| paint_state::PaintState::slide_counter_parent(&self.tree.nodes, &self.motion, i)).flatten();
            let can_snap = base_can_snap && !(counter_slide_parent.is_some()
                && paint_state::PaintState::slide_glides(&self.tree.nodes, &self.motion, self.reduced_motion, i)
                && !paint_state::PaintState::slide_pair(&self.tree.nodes, &self.motion, i));
            let snap_vp = self.paint.retained_capture_cull_px().unwrap_or(node_vp);
            let snaps = can_snap && (pinh.in_cache() || n.vis_flags.cache() || {
                let m = filter_margin + 2.0;
                r_exact[2].max(r_exact[0]) >= clip[0].max(snap_vp[0]) - m && r_exact[0] <= clip[2].min(snap_vp[2]) + m
                    && r_exact[3].max(r_exact[1]) >= clip[1].max(snap_vp[1]) - m && r_exact[1] <= clip[3].min(snap_vp[3]) + m
            });
            let unscaled = (sc - 1.0).abs() <= 1e-5 && anchor == anchor_to;
            let animating = p.flags & (rune_motion::flags::ANIMATED | rune_motion::flags::ANCESTOR_ANIMATED) != 0;
            let opens_snap_layer = !screen_cancel && ((own_sc - 1.0).abs() > 1e-5 || (n.above.is_some() && !unscaled));
            let steps = pinh.snap_steps() || n.vis.cold.get().is_some_and(|c| c.motion_snaps);
            let rest = if snaps && animating && !steps {
                self.scene.rest(n.id).or_else(|| {
                    pcold_buf.as_ref().unwrap_or_else(|| self.paint.inh_cold_of(&pinh)).in_scroll
                        .then(|| motion_cold::in_scroll_rest_fallback(&self.scene, n.id, s))
                        .flatten()
                })
            } else {
                None
            };
            let press_gliding = snaps && !steps && press_off_by != [0.0; 2];
            let frac_rest_edges = if snaps && !steps { pose::frac_rest_edges(&self.scene, n, base_edges, raw_edges, size_frac) } else { None };
            let pos_gliding = snaps && (rest.is_some() || press_gliding || frac_rest_edges.is_some());
            let gliding = pos_gliding || (!screen_cancel && snaps && !unscaled);
            let mut self_origin_state = if n.above.is_some() || is_flight || self.paint.self_origin_delta.is_empty() {
                ([0.0; 2], [0.0; 2])
            } else {
                node_parent.map_or(([0.0; 2], [0.0; 2]), |p| self.paint.self_origin_delta[p])
            };
            let (pc_snap_offset, pc_snap_layer, pc_anchor_eq) = {
                let pc = pcold_buf.as_ref().unwrap_or_else(|| self.paint.inh_cold_of(&pinh));
                (pc.snap_offset, pc.snap_layer, pc.anchor == pc.anchor_to)
            };
            let mut off_d_rest = if !base_can_snap || is_flight || n.above.is_some() {
                [0.0; 2]
            } else {
                pc_snap_offset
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
                && pc_snap_layer == 0
                && (self.paint.inh_mod_of(&pinh).scale - 1.0).abs() <= 1e-5
                && pc_anchor_eq
                && n.vis.cold.get().and_then(|c| c.paint_contain) == Some(crate::el::PaintContain::SelfOrigin)
                && {
                    let pc = pcold_buf.get_or_insert_with(|| *self.paint.inh_cold_of(&pinh));
                    cold::apply_self_origin_contain_cold(
                        &self.scene, n.id, s, animating, steps, rest, raw_edges, press_off_by,
                        &mut pinh, pc, &mut self_origin_state,
                    )
                }
            {
                (off_d_rest, off_d_now, off_travel) = ([0.0; 2], [0.0; 2], [0.0; 2]);
                (parent_off_shift, parent_off_travel) = ([0.0; 2], [0.0; 2]);
                (own_offset_snapped, self_contained) = (true, true);
            }
            let cur_pinh_scale = self.paint.inh_mod_of(&pinh).scale;
            let no_off_snap = n.vis.cold.get().is_some_and(|c| c.no_offset_snap)
                && can_snap && !is_flight && unscaled && pc_snap_layer == 0 && (cur_pinh_scale - 1.0).abs() <= 1e-5 && pc_anchor_eq;
            let marquee_snap = n.looping.is_some() && paint_state::PaintState::marquee_snaps(&self.tree.nodes, &self.motion, self.reduced_motion, i);
            if !self_contained && !no_off_snap && can_snap && !is_flight
                && unscaled
                && pc_snap_layer == 0
                && (cur_pinh_scale - 1.0).abs() <= 1e-5
                && pc_anchor_eq
                && (n.looping.is_none() || marquee_snap)
                && let Some(off_now) = self.scene.get(n.id, prop::OFFSET)
            {
                motion_cold::apply_offset_snap_cold(&self.scene, n.id, n.above.is_some(), off_now, s, &mut off_d_rest, &mut off_d_now, &mut off_travel);
                own_offset_snapped = true;
            }
            if self_origin_state != ([0.0; 2], [0.0; 2]) && cover.is_none() {
                motion_cold::store_self_origin_delta_cold(&mut self.paint.self_origin_delta, n_nodes, i, self_origin_state);
            }
            if (off_d_now != off_d_rest || off_travel != [0.0; 2]) && cover.is_none() {
                motion_cold::store_offset_snap_now_cold(&mut self.paint.offset_snap_now, n_nodes, i, (off_d_now, off_travel));
            }
            let pcold_snap: &InhCold = pcold_buf.as_ref().unwrap_or_else(|| {
                pinh.cold.checked_sub(1).and_then(|k| self.paint.inh_cold.get(k as usize)).unwrap_or(&InhCold::DEFAULT)
            });
            let rigid = [pixel_snap::quantize_px(pinh.rigid[0] * s), scroll_pose::quantize_rigid_y(pinh.rigid[1], pcold_snap.scroll_rigid_err, pcold_snap.snap_phase, pcold_snap.snap_phase_err, s)];
            let eff_shift = pixel_snap::rigid_shift_px(rigid, pcold_snap.rigid_corr, pcold_snap.rigid_gliding);
            let exact_snap = !snap_disabled && (off_d_rest != [0.0; 2] || pcold_snap.in_scroll);
            let sz = { let (nw, nh) = self.tree.geom(&self.commit.layout).size(n); [nw * size_frac[0].unwrap_or(1.0), nh * size_frac[1].unwrap_or(1.0)] };
            let sp = scroll_pose::resolve_scroll_pose_y(
                &self.scene, n.id, masked_pose.map(|mp| mp.exact), r_exact, raw_edges.map(snap_px), [pinh.dx, pinh.dy], row_h,
                n.vis.origin, size_frac, sz, off_d_rest, &pinh, cur_pinh_scale, pcold_snap, rigid[1],
                self.paint.pixel_snap.or_init().layer_rigid_y(pcold_snap.snap_layer), if screen_box { sc } else { own_sc }, sc, unscaled, snap_disabled, is_flight, s,
            );
            let mut r_paint_exact = sp.r_paint_exact;
            let (self_origin_px, self_delta_px) = (self_origin_state.0.map(|v| v * s), self_origin_state.1.map(|v| v * s));
            let snap_layer = if can_snap && opens_snap_layer {
                self.paint.pixel_snap.or_insert().layer_with_shift(n.id, (r_paint_exact, sp.unscaled_px, sc), rigid, eff_shift, pcold_snap.snap_shift_int, pinh.in_cache() || n.vis_flags.cache())
            } else {
                pcold_snap.snap_layer
            };
            let cap_thin = !n.in_flow();
            let (mut r, snap_rest) = if !snaps {
                (r_paint_exact, None)
            } else if rest.is_none() && !press_gliding && frac_rest_edges.is_none() && unscaled {
                self.paint.pixel_snap.or_insert().at_rest_shifted(n.id, r_paint_exact, rigid, eff_shift, pcold_snap.snap_parent.filter(|_| !marquee_snap), cap_thin)
            } else {
                motion_cold::snap_moving_node(
                    self.paint.pixel_snap.or_insert(), &self.scene, n, &p,
                    motion_cold::MovingSnapArgs {
                        row_h, exact_snap, unscaled, is_flight, flight_dest_none: flight_dest.is_none(),
                        has_children, rest, size_frac, off_d_rest, off_d_now, off_travel,
                        parent_off_shift, parent_off_travel, pinh: &pinh, pcold: pcold_snap, s, rigid, eff_shift,
                        r_paint_exact: &mut r_paint_exact, sp_unscaled_px: sp.unscaled_px, raw_edges, press_off_by,
                        frac_rest_edges, self_origin_px, self_delta_px, cap_thin, snap_layer, sc, marquee_snap,
                    },
                )
            };
            let pc_growth_bottom = pcold_snap.growth_bottom;
            if row_h >= 0.0 && snaps && unscaled && !snap_disabled && snap_layer == 0 && !is_flight && n.above.is_none()
                && size_frac[1].is_none() && !press_gliding && frac_rest_edges.is_none()
                && let Some(b) = self.growth_row_snapped_bottom_for(
                    i, masked_pose.map(|mp| mp.exact), rest, presented_y, r_paint_exact[3],
                    row_h, off_d_rest[1], &pinh, pcold_snap, rigid[1], s,
                )
            {
                r[3] = b;
            }
            let (hairline_alpha, covers_growth_edge, unclamped_r3) = if n.vis.cold.get().is_some() {
                motion_cold::apply_hairline_and_growth_card_cold(n, r_paint_exact, pc_growth_bottom, sc, s, &mut r, &mut r_exact)
            } else {
                (1.0, false, r[3])
            };
            // Keep the rim opaque even when only the growth feather reaches it.
            // A closer viewport fade and the ancestor clip still belong to the caller.
            if covers_growth_edge && let Some(gb) = pc_growth_bottom
                && (fade_origin[3] - gb).abs() < 0.5
            {
                fade[3] = 0.0;
                fade_origin[3] = NO_CLIP[3];
            }
            let (w, h) = ((r[2] - r[0]).max(0.0), (r[3] - r[1]).max(0.0));
            // `El::rotate`: this subtree draws into a layer turned about its origin.
            // The layer takes the clips from above; the node's own clips apply inside, upright.
            let mut turn_pivot = pose::turn_pivot(flight_dest, n.vis.origin, rect_pt, centre_to, s);
            if flight_dest.is_none() && let Some(py) = sp.pivot_y_px { turn_pivot[1] = py; }
            let own_turn = match gpu_presence_k {
                Some(k) => resolve_presence_scale_turn(k, turn_pivot),
                None => resolve_own_turn(p.transform.rotate, own_rotate_x, own_rotate_y, &n.vis, press_xy, turn_pivot, sc * s),
            };
            let row_mask = self.paint.row_mask_at(i);
            let slow_paths::TurnBuildResult {
                node_turn,
                turn_index,
                direct_shape_turn,
                turned_layer_idx,
            } = if self.paint.inh_mod_of(&pinh).turn == 0 && own_turn.is_none() {
                slow_paths::TurnBuildResult::NONE
            } else {
                let pc = pcold_buf.get_or_insert_with(|| *self.paint.inh_cold_of(&pinh));
                self.apply_node_turn_cold(
                    i, next, &p, &pinh, &mut pinh_clips, pc, (r, w, h, s),
                    own_turn, gpu_presence_k, row_mask, hairline_alpha, default_ring,
                    effective_opacity, paint_own, is_flight,
                    (&mut clip, &mut fade, &mut fade_origin, &mut rounded, &mut isolate),
                    &mut layers,
                )
            };
            // Where the node shows on screen, upright: the turned box's bounds.
            let mut screen_r = [r_exact[0], r_exact[1], r_exact[2].max(r_exact[0]), r_exact[3].max(r_exact[1])];
            if let Some(t) = node_turn { screen_r = t.bbox(screen_r); }
            self.paint.drawn[i] = [screen_r[0] / s, screen_r[1] / s, (screen_r[2] - screen_r[0]) / s, (screen_r[3] - screen_r[1]) / s];
            if cover.is_none() { self.paint.set_drawn_scale(i, sc, n_nodes); }
            let radii = p.radius.0.map(|v| v * sc * s);

            let mut growth_bottom = pc_growth_bottom;
            let mut mixed_mask_fade = if !p.mask.is_none() || row_mask >= 0.0 {
                self.apply_node_mask_and_row_fade(i, &p, r, sc * s, row_mask, &mut growth_bottom, (&mut clip, &mut fade, &mut fade_origin))
            } else { None };
            let m = filter_margin + 2.0;
            let n = self.tree.node(i);
            let vis_r = paint_content::clip::expand_text_line_layout_x(n, self.tree.geom(&self.commit.layout).inset(n), screen_r, sc, s);
            let eff_vp = self.paint.retained_leaf_vp_px(node_vp, self.instances.len());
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
                Some(t) => motion_cold::turned_node_visible_cold(t, direct_shape_turn.is_some(), pinh_clips.0, clip, r, screen_r, node_vp, m),
            };
            self.paint.seen.set(i, visible);

            if has_loops && paint_state::PaintState::slide_pair(&self.tree.nodes, &self.motion, i) { slide_outer = Some((i, clip, pinh_clips.0)); }
            let (loop_clip, loop_pinh_clip) = match (counter_slide_parent, slide_outer) {
                (Some(pr), Some((sp, oc, op))) if sp == pr => (oc, op),
                _ => (clip, pinh_clips.0),
            };
            // A loop at its brightest under one 8-bit step can't be seen: let it sleep.
            let loop_vis = pose::loop_visible(&self.tree.nodes, &self.scene, i, counter_slide_parent, r, loop_clip, loop_pinh_clip, node_vp, filter_margin, s, node_turn, direct_shape_turn.is_some());
            if has_loop && self.frame.live.visible() && base_opacity >= 1.0 / 255.0 && !loop_held && loop_vis {
                self.motion.schedule_loop_wake(&mut self.paint, &self.scene, self.clock, self.time_scale, node_id, lnow, now, &mut ambient);
            }

            if self.tree.has_retained_layer {
                self.maybe_open_retained_for_build_cold(
                    i, s, r, r_exact, pinh.rigid, blur,
                    node_turn.is_some() || own_turn.is_some(),
                    active_cache.is_some(),
                    is_flight || raised,
                    isolate,
                    layers.len(),
                    fallback_baked,
                    (&mut clip, &mut pinh_clips.0, fade, fade_origin, &mut rounded, &mut visible, &mut mixed_mask_fade),
                );
            }
            let layers::LayerScope {
                o, skip_paint, in_cache, open_cache, blur_hole, effect_emitted, glyphs_clear,
                mut hit_clip, hit_fade, hit_origin, primitive_start, surface_start, own_round, layer_round,
            } = self.open_node_layers(layers::NodeLayers {
                i, s, now, p: &p, pinh: &pinh, pinh_clips, pcold_buf: pcold_buf.as_ref(), r, r_exact: r_paint_exact, radii, w, h, sc,
                scale_target: p_scale_tracked.then_some(scale_target),
                m, base_own, base_opacity, effective_opacity, paint_own, loop_value, loop_vis, hairline_alpha, mark, visible, dissolve,
                additive_parent, is_flight, allow_cache: !is_snapshot, own_turn, gpu_presence_k, turned_layer_idx,
                node_turn: node_turn.as_ref(), next, scale_motion, vp: node_vp, paint_state_hash, glyph_count,
                clip: &mut clip, fade: &mut fade, fade_origin: &mut fade_origin, rounded: &mut rounded,
                isolate: &mut isolate, mixed_mask_fade: mixed_mask_fade.as_ref(), layers: &mut layers, active_cache: &mut active_cache,
            });
            if row_mask >= 0.0 { hit_clip[3] = hit_clip[3].min(r[3]); }
            let first_instance = self.instances.len();
            // Native input readiness follows focus, not entrance opacity. An input
            // mounting at opacity zero still needs its IME area in this frame.
            let input_caret = if self.tree.node(i).input.is_some() || self.tree.node(i).ime_cursor() {
                self.resolve_node_ime_caret_cold(i, r, sc, s, now, gliding, node_turn)
            } else {
                None
            };
            let n = self.tree.node(i);
            let paint_visible = clip[2] > clip[0] && clip[3] > clip[1] && if in_cache {
                motion_cold::in_cache_paint_visible_cold(n, self.tree.geom(&self.commit.layout).inset(n), r, w, h, sc, s, clip, filter_margin, direct_shape_turn)
            } else {
                visible
            };
            let painted = !skip_paint && effective_opacity > 0.001 && o > 0.001 && paint_visible;
            let loop_drawn = has_loop && (((visible || loop_vis) && (base_opacity >= 1.0 / 255.0 || painted)) || in_cache || self.paint.keep.or_init().cycles.open_slide_owns(i));
            if loop_drawn && !loop_still { self.paint.keep.or_insert().cycles.note_drawn_loop(i); }
            if painted && (n.looping.is_some() || loop_value.is_some()) { self.paint.fast.or_insert().had_painted_loop = true; }
            debug_assert!(!pinh.anchor_hidden(), "anchored overlay {:?} reached paint without a resolved anchor", n.path);
            // Unpulled out of sight, a video still counts, so a scroll across a clip edge doesn't commit.
            #[cfg(feature = "media")]
            if !painted && let Some((surface, _)) = &n.vis.surface { video_signature = crate::runtime::paint::hooks::fold_unpulled_video(video_signature, surface); }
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
                self.note_marquee_for_build_cold(i, s, &pinh, pcold_buf.as_ref(), mq_ok, [clip, fade, fade_origin]);
            }
            let (faded_slot, text_start, border_inset) = if painted {
                let leaf_vp = self.paint.retained_leaf_vp_px(node_vp, self.instances.len());
                self.paint_or_snapshot_node_box(primitives::NodePaint {
                    i, s, now, pinh: &pinh, pinh_clip: pinh_clips.0, pcold_buf: pcold_buf.as_ref(), r, r_exact: r_paint_exact, raw_edges,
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
                if self.tree.has_retained_layer && !self.paint.is_masked_snapshot_pass()
                    && !skip_paint && paint_visible && !in_cache && node_turn.is_none()
                    && !isolate && !raised && layers.is_empty() && w > 0.0 && h > 0.0
                {
                    self.maybe_emit_lazy_chrome_thumb_cold(i, r, w, h, radii, clip, fade, rounded.is_some(), blur, sc);
                }
                (None, None, [0.0; 4])
            };
            self.finish_node_paint(finish::NodeFinish {
                i, n_nodes, s, p: &p, pinh: &pinh, pinh_clip: pinh_clips.0, pcold_buf: pcold_buf.as_ref(), parent_cold, parent_clip_id, first_instance,
                primitive_start, surface_start, faded_slot, text_start, border_inset, glyphs_clear, r, r_exact,
                r_paint_exact, rect_pt, screen_r, sc, scale_target, scale_lands_at_one, p_scale_tracked, unscaled,
                can_snap, gliding, pos_gliding, steps, snap_disabled, opens_snap_layer, snap_layer, snap_rest,
                off_d_rest, un_snapped_offset, direct_shape_turn, clip, fade, fade_origin, rounded, own_round, layer_round,
                hit_clip, hit_fade, hit_origin, mark, o, effective_opacity, hit_opacity, kids_fade,
                group, hover_owner, group_hidden, pressed, press_to, press_k: if screen_text { 1.0 } else { press_k }, press_xy, press_anchor,
                hit_press_off, press_off_by, anchor, anchor_to,
                exact_anchor: sp.has_exact_anchor.then_some([sp.exact_anchor_y, sp.exact_anchor_to_y]), blur, m, visible, isolate,
                in_cache, open_cache, skip_paint, is_flight, raised, own_scale_moving,
                scale_motion, cover, own_turn, node_turn, turn_index, growth_bottom, unclamped_r3,
                in_open_layer: !layers.is_empty(), own_faded: paint_own < 1.0 || cycle_iso, loop_drawn, layers: &mut layers,
            });
            if self.tree.has_retained_layer { self.activate_retained_viewport_children(i, layers.len()); }
            if self.paint.spatial.needs_retry { break; }
        }
        if self.paint.spatial.needs_retry && self.abort_spatial_pass_for_retry(&mut layers, &mut active_cache) { retry = true; continue; }
        if !retained_retried && !self.paint.is_masked_snapshot_pass() && self.tree.has_retained_layer
            && self.maybe_retry_retained_fallback_cold(&mut layers, &mut active_cache, &mut glyph_count)
        { retry = true; retained_retried = true; continue; }
        break self.finish_paint_frame(layers, active_cache, glyph_count, video_signature, ambient);
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildCoreExt {
    fn build(&mut self) -> bool;
}

/// Maps a logical-point `[x, y, w, h]` IME area through `node_turn` (device-pixel edges) at `s`.
#[doc(hidden)] pub fn transform_ime_area(area: [f32; 4], node_turn: Option<Turn>, s: f32) -> [f32; 4] {
    if !(s.is_finite() && s > 0.0) { return [0.0; 4]; }
    match node_turn {
        Some(t) => transform_ime_px([area[0] * s, area[1] * s, (area[0] + area[2].max(0.0)) * s, (area[1] + area[3].max(0.0)) * s], Some(t), s),
        None if area.iter().all(|v| v.is_finite()) => area,
        None => [0.0; 4],
    }
}

/// Maps device-pixel edges `r` through `node_turn` into a finite logical-point `[x, y, w, h]` IME area.
#[doc(hidden)] pub fn transform_ime_px(r: [f32; 4], node_turn: Option<Turn>, s: f32) -> [f32; 4] {
    if !(s.is_finite() && s > 0.0) { return [0.0; 4]; }
    let r_px = [r[0], r[1], r[2].max(r[0]), r[3].max(r[1])];
    let b = node_turn.map_or(r_px, |t| t.bbox(r_px));
    let out = app_ime::area([b[0], b[1], b[2].max(b[0]), b[3].max(b[1])], s);
    if out.iter().all(|v| v.is_finite()) { out } else { [0.0; 4] }
}
