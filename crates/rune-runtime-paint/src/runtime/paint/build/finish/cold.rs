//! Outlined cold helpers for `begin_paint_frame`, `finish_paint_frame`, and `finish_node_paint`.
//!
//! Moving rare per-frame and per-node branches out of line keeps the hot paint walk compact so
//! WebAssembly engines compile the first-frame paint path quickly without paying for cold
//! features (sticky headers, flights, color filters, soft-fade clips, scroll/growth setup,
//! matched-flight covers, turned layers, and retained chrome spans).

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

#[doc(hidden)] pub struct SlowInhColdArgs<'a> {
    #[doc(hidden)] pub pinh: &'a Inh,
    #[doc(hidden)] pub pcold_buf: Option<&'a InhCold>,
    #[doc(hidden)] pub parent_cold: u32,
    #[doc(hidden)] pub parent_clip_id: u16,
    #[doc(hidden)] pub next_cold_opt: Option<InhCold>,
    #[doc(hidden)] pub full_clip: [f32; 4],
    #[doc(hidden)] pub clip: [f32; 4],
    #[doc(hidden)] pub kids_fade: f32,
    #[doc(hidden)] pub hit_fade: [f32; 4],
    #[doc(hidden)] pub hit_origin: [f32; 4],
    #[doc(hidden)] pub fade: [f32; 4],
    #[doc(hidden)] pub fade_origin: [f32; 4],
    #[doc(hidden)] pub rounded: Option<([f32; 4], [f32; 4])>,
    #[doc(hidden)] pub outer: Option<[[f32; 4]; 3]>,
    #[doc(hidden)] pub anchor: [f32; 2],
    #[doc(hidden)] pub anchor_to: [f32; 2],
    #[doc(hidden)] pub exact_anchor: Option<[f64; 2]>,
    #[doc(hidden)] pub blur: f32,
    #[doc(hidden)] pub eff_brightness: f32,
    #[doc(hidden)] pub eff_color_matrix: Option<crate::color_matrix::ColorMatrix>,
    #[doc(hidden)] pub smart_invert_exempt: bool,
    #[doc(hidden)] pub cover_offset: [f32; 2],
    #[doc(hidden)] pub pressed: f32,
    #[doc(hidden)] pub press_to: Option<Color>,
    #[doc(hidden)] pub group_rect: [f32; 4],
    #[doc(hidden)] pub group_hidden: bool,
    #[doc(hidden)] pub scale: f32,
    #[doc(hidden)] pub scale_motion: ScaleMotion,
    #[doc(hidden)] pub held_moving: bool,
    #[doc(hidden)] pub cover_some: bool,
    #[doc(hidden)] pub scale_target: f32,
    #[doc(hidden)] pub scale_lands_at_one: bool,
    #[doc(hidden)] pub press_off_by: [f32; 2],
    #[doc(hidden)] pub off_d_rest: [f32; 2],
    #[doc(hidden)] pub snap_layer: u32,
    #[doc(hidden)] pub growth_bottom: Option<f32>,
    #[doc(hidden)] pub next_screen_units: crate::el::ScreenScale,
    #[doc(hidden)] pub next_snap_parent: Option<pixel_snap::Parent>,
}

impl PaintBuildFinishColdCoreExt for RuntimeCore {
    #[cold]
    #[inline(never)]
    fn paint_flight_glyph_pages_cold(&self) -> u32 {
        let mut pinned_pages = 0u32;
        for f in self.motion.flights() {
            for q in &f.glyphs {
                if q.kind() == Some(crate::render::Kind::Glyph) {
                    pinned_pages |= 1u32 << (q.params[2] as u32).min(31);
                }
            }
        }
        pinned_pages
    }

    #[cold]
    #[inline(never)]
    fn begin_sticky_paint_cold(&mut self, n_nodes: usize) {
        self.scroll.stuck.resize(n_nodes, [0.0; 2]);
        self.scroll.sticky_nodes.begin_paint(&self.scroll.stuck);
        let mut holds_sig = 0u64;
        if self.scroll.requests.has_keeps() {
            use std::hash::{Hash, Hasher};
            let mut h = rune_motion::Fx::default();
            let mut hold_count = 0u64;
            for keep in self.scroll.requests.keeps() {
                if let Some(hold) = &keep.hold {
                    hold_count += 1;
                    hold.path.hash(&mut h);
                }
            }
            if hold_count > 0 {
                hold_count.hash(&mut h);
                holds_sig = h.finish().max(1);
            }
        }
        let sticky_key = Some((self.tree.nodes_gen(), holds_sig));
        if self.scroll.sticky_frame.prepare_reusing_ancestors_keyed(n_nodes, sticky_key) {
            let mut rev = RevAllSlots::new(&self.tree);
            while let Some(idx) = rev.next(&self.tree) {
                let n = self.tree.node(idx);
                let has_sticky = n.sticky.is_some();
                if (has_sticky || self.scroll.sticky_frame.is_ancestor(idx))
                    && let Some(pr) = n.parent()
                {
                    self.scroll.sticky_frame.mark_ancestor(pr);
                }
                if has_sticky && !n.hidden() && n.above.is_none() {
                    if let Some((edge, _)) = self.scroll.sticky_x_of(&self.tree.nodes, idx) {
                        let is_x_vp = |a: usize| {
                            let pn = self.tree.node(a);
                            pn.scroll.is_some() && pn.scroll_axes.x()
                        };
                        if std::iter::successors(n.parent(), |&a| self.tree.node(a).parent()).any(is_x_vp) {
                            let side = usize::from(edge == crate::el::StickyEdge::Right);
                            let mut cur = n.parent();
                            while let Some(pr) = cur {
                                if is_x_vp(pr)
                                    || self.scroll.sticky_frame.mark_sticky_x_ancestor(pr, side, n_nodes)
                                {
                                    break;
                                }
                                cur = self.tree.node(pr).parent();
                            }
                        }
                    }
                    if let Some((edge, _, _)) = self.scroll.sticky_y_of(&self.tree.nodes, idx) {
                        let is_y_vp = |a: usize| {
                            let pn = self.tree.node(a);
                            pn.scroll.is_some() && pn.scroll_axes.y()
                        };
                        if std::iter::successors(n.parent(), |&a| self.tree.node(a).parent()).any(is_y_vp) {
                            let side = usize::from(edge == crate::el::StickyEdge::Bottom);
                            let mut cur = n.parent();
                            while let Some(pr) = cur {
                                if is_y_vp(pr)
                                    || self.scroll.sticky_frame.mark_sticky_y_ancestor(pr, side, n_nodes)
                                {
                                    break;
                                }
                                cur = self.tree.node(pr).parent();
                            }
                        }
                    }
                }
            }
            if holds_sig != 0 {
                for keep in self.scroll.requests.keeps() {
                    if let Some(hold) = &keep.hold
                        && let Some(idx) = self.tree.index_of_path(&hold.path)
                    {
                        let hn = self.tree.node(idx);
                        let mut cur = hn.parent();
                        while let Some(pr) = cur {
                            if self.scroll.sticky_frame.is_ancestor(pr) {
                                break;
                            }
                            self.scroll.sticky_frame.mark_ancestor(pr);
                            cur = self.tree.node(pr).parent();
                        }
                        if !hn.hidden() && hn.above.is_none() {
                            let is_y_vp = |a: usize| {
                                let pn = self.tree.node(a);
                                pn.scroll.is_some() && pn.scroll_axes.y()
                            };
                            if std::iter::successors(hn.parent(), |&a| self.tree.node(a).parent()).any(is_y_vp) {
                                let mut cur = hn.parent();
                                while let Some(pr) = cur {
                                    if is_y_vp(pr)
                                        || self.scroll.sticky_frame.mark_sticky_y_ancestor(pr, 0, n_nodes)
                                    {
                                        break;
                                    }
                                    cur = self.tree.node(pr).parent();
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn finish_masked_snapshot_paint_cold(
        &mut self,
        mut layers: Vec<(usize, usize, usize)>,
        mut active_cache: Option<ActiveCache>,
        mut glyph_count: usize,
    ) -> bool {
        self.close_layers(None, &mut layers, &mut active_cache, &mut glyph_count);
        self.paint.layer_scratch = layers;
        self.snapshot_drag_preview();
        false
    }

    #[cold]
    #[inline(never)]
    fn prune_icon_anim_clocks_cold(&mut self) {
        let tree = &self.tree;
        self.paint.icon_anim_clocks.retain(|&(id, scope_id, icon_key), _| {
            let Some(&idx) = tree.node_index.get(&id) else { return false };
            let n = tree.node(idx);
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

    #[cold]
    #[inline(never)]
    fn prune_last_anchor_targets_cold(&mut self) {
        self.paint.last_anchor_targets.retain(|id, _| self.tree.node_index.contains_key(id));
    }

    #[cold]
    #[inline(never)]
    fn warn_material_fallback_cold(&mut self) {
        self.paint.material_fallback_warned = true;
        let fallen = self.paint.material_fallbacks.len();
        let total = self.paint.materials.len() + fallen;
        eprintln!(
            "{}",
            crate::system_material::fallback_notice(fallen, total, self.paint.max_native_materials)
        );
    }

    #[cold]
    #[inline(never)]
    fn apply_node_color_filters_cold(
        &mut self,
        i: usize,
        first_instance: usize,
        eff_brightness: f32,
        eff_color_matrix: Option<crate::color_matrix::ColorMatrix>,
    ) {
        if (eff_brightness - 1.0).abs() > 1e-6 {
            if self.paint.is_snapshot() {
                self.snapshot_apply_brightness(i, eff_brightness);
            } else {
                blend::apply_instances_brightness(
                    &mut self.instances[first_instance..],
                    eff_brightness,
                    self.paint.srgb_blend,
                );
                if let Some(k) = self.paint.keep.get_mut() { k.invalidate_clean_inst_spans_from(first_instance); }
            }
            self.paint.keep.or_insert().cycles.drop_slot_for(i);
        }
        if let Some(matrix) = eff_color_matrix {
            if self.paint.is_snapshot() {
                self.snapshot_apply_color_matrix(i, matrix);
            } else {
                blend::apply_instances_color_matrix(
                    &mut self.instances[first_instance..],
                    matrix,
                    self.paint.srgb_blend,
                );
                if let Some(k) = self.paint.keep.get_mut() { k.invalidate_clean_inst_spans_from(first_instance); }
            }
            self.paint.keep.or_insert().cycles.drop_slot_for(i);
        }
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn apply_node_post_paint_clips_cold(
        &mut self,
        i: usize,
        first_instance: usize,
        primitive_start: usize,
        surface_start: usize,
        faded_slot: Option<usize>,
        text_start: Option<usize>,
        glyphs_clear: bool,
        r: [f32; 4],
        r_paint_exact: [f32; 4],
        sc: f32,
        clip: [f32; 4],
        fade: [f32; 4],
        fade_origin: [f32; 4],
        rounded: Option<([f32; 4], [f32; 4])>,
        layer_round: Option<([f32; 4], [f32; 4])>,
        has_fade: bool,
    ) {
        if self.instances.len() > first_instance {
            if has_fade {
                let packed_fade = crate::render::pack_fade(fade, fade_origin, clip);
                for instance in &mut self.instances[first_instance..] {
                    instance.fade = if instance.clip == clip {
                        packed_fade
                    } else {
                        crate::render::pack_fade(fade, fade_origin, instance.clip)
                    };
                }
                if let Some(k) = self.paint.keep.get_mut() { k.invalidate_clean_inst_spans_from(first_instance); }
            }
            if text_start.is_some() {
                let text_clip = if self.tree.node(i).collapsing() && !self.tree.node(i).clips_both_axes() {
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
            if let Some(k) = self.paint.keep.get_mut() { k.invalidate_clean_inst_spans_from(primitive_start); }
        }
        // A faded effect slot's layer carries its clip; the slot and the layer's end don't.
        if let Some(at) = faded_slot {
            for instance in &mut self.instances[at..at + 2] {
                instance.fade = [0; 4];
            }
            if let Some(k) = self.paint.keep.get_mut() { k.invalidate_clean_inst_spans_from(at); }
        }
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn apply_child_clip_or_fold_cold(
        &mut self,
        i: usize,
        s: f32,
        p: &rune_motion::Presented,
        r: [f32; 4],
        r_paint_exact: [f32; 4],
        rect_pt: [f32; 4],
        sc: f32,
        unscaled: bool,
        o: f32,
        effective_opacity: f32,
        in_cache: bool,
        skip_paint: bool,
        loop_drawn: bool,
        clip: &mut [f32; 4],
        fade: &mut [f32; 4],
        fade_origin: &mut [f32; 4],
        rounded: &mut Option<([f32; 4], [f32; 4])>,
        layers: &mut Vec<(usize, usize, usize)>,
    ) -> [f32; 4] {
        let mut own_child_fade = [0.0f32; 4];
        let n = self.tree.node(i);
        let skip_retained_root_scroll_fade = self.should_skip_retained_root_scroll_fade(i);
        let skip_retained_root_scroll_clip = skip_retained_root_scroll_fade
            || (self.retained_capture_is_node(i)
                && n.scroll.is_some()
                && n.vis.clip.is_none()
                && n.scroll_edges.fade == 0.0
                && self
                    .paint
                    .present
                    .as_deref()
                    .and_then(|p| p.open_capture.as_ref())
                    .is_some_and(|c| c.early_fallback.is_none() && c.spec.scroll.is_some()));
        if let Some(f) = n.vis.clip.or(n.scroll.map(|_| [0.0; 4])) {
            let (axes, fade_axes) = (n.child_clip_axes(), n.clip_axes().unwrap_or(crate::el::ClipAxes::Both));
            let outer = [*clip, *fade, *fade_origin];
            // A sliding window a step moves clips from its anchor's pose (`slide_anchor`).
            let rs = self.paint.slide_anchor(
                &self.tree.nodes,
                self.tree.geom(&self.commit.layout),
                &self.motion,
                &self.scene,
                s,
                self.reduced_motion,
                i,
                rect_pt,
                r_paint_exact,
                r,
                if unscaled { 1.0 } else { sc },
            );
            let allow_layer = !skip_paint && effective_opacity > 0.001 && o > 0.001;
            let allow_sfb = allow_layer && !in_cache && !self.paint.is_snapshot();
            let bounds = [r[0], r[1], (r[2] - r[0]).max(0.0), (r[3] - r[1]).max(0.0)];
            if !skip_retained_root_scroll_fade {
                let vp_bot = if self.paint.spatial.active_rigid_sid().is_some() { self.scene.presented(n.id).map_or_else(|| p.rect.edges()[3], |pr| pr.rect.edges()[3]) } else { p.rect.edges()[3] };
                own_child_fade = self.apply_child_clip_fade(
                    i,
                    bounds,
                    axes,
                    fade_axes.mask_fade(f),
                    rs,
                    sc * s,
                    vp_bot,
                    skip_retained_root_scroll_clip,
                    allow_layer,
                    allow_sfb,
                    *rounded,
                    (clip, fade, fade_origin),
                    layers,
                );
            }
            if loop_drawn {
                let root_inh = self.root_inh();
                self.paint.note_slide(
                    &self.tree.nodes,
                    self.tree.geom(&self.commit.layout),
                    &self.motion,
                    &self.scene,
                    self.instances.len(),
                    s,
                    self.viewport,
                    self.reduced_motion,
                    root_inh,
                    i,
                    outer,
                    rect_pt,
                    rs,
                    (if unscaled { 1.0 } else { sc }, sc),
                );
            }
        } else if n.collapsing() {
            *clip = intersect(r, *clip);
        }
        if self.paint.row_mask_at(i) >= 0.0 && self.paint.row_lifts.iter().any(|&(ri, _)| ri == i) {
            clip[1] = clip[1].max(self.fold_lift_clip_top_px(i, r, sc * s));
        }
        paint_content::clip::trim_round_mask(clip, rounded, false);
        own_child_fade
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn setup_node_inh_cold(
        &mut self,
        i: usize,
        s: f32,
        p: &rune_motion::Presented,
        pinh: &Inh,
        pcold_buf: Option<&InhCold>,
        origin_contain: Option<[f32; 2]>,
        open_cache: bool,
        sc: f32,
        snap_grid: bool,
        r_exact: [f32; 4],
        rect_pt: [f32; 4],
        dx: &mut f32,
        dy: &mut f32,
        next_rigid: &mut [f32; 2],
    ) -> InhCold {
        let pc_orig = *pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh));
        let mut next_cold = pc_orig;
        if let Some(o) = origin_contain {
            next_cold.contain_at(next_rigid, o);
        }
        let mut scroll_y = (None, false);
        let n = self.tree.node(i);
        if n.scroll.is_some()
            && let Some(st) = self.scroll.scrolls.get(&n.id)
        {
            let vp_bot = if self.paint.spatial.active_rigid_sid().is_some() { self.scene.presented(n.id).map_or_else(|| p.rect.edges()[3], |pr| pr.rect.edges()[3]) } else { p.rect.edges()[3] };
            let stuck = self.stuck_offset_with_lag(i, vp_bot);
            let offset = stuck.map_or(st.offset, |(o, _)| o);
            let held = self.bottom_offset(i, vp_bot).is_some_and(|b| (offset - b).abs() < 0.5);
            let exact_f64 = offset + f64::from(st.slack.height());
            let pinned = st.pinned();
            let (drawn, hold) = st.drawn.draw(exact_f64, st.offset, pinned, s);
            // Measure remaining active `Scene` motion (`stuck_lag - rest_lag`) rather than raw
            // `stuck_lag` so static 1/64-px snapping under fractional zoom cannot latch
            // `rigid_gliding` at rest (`Scene::rest` returns `None` when settled).
            let active_lag = if stuck.is_some() {
                let d_top = self
                    .scroll_content(i)
                    .map(|c| self.tree.node(c).id)
                    .and_then(|cid| {
                        let cr = self.scene.rest(cid)?;
                        let cp = self.scene.presented(cid)?;
                        Some(f64::from(cp.rect.edges()[1] - cr.edges()[1]))
                    })
                    .unwrap_or(0.0);
                let d_bot = self
                    .scene
                    .rest(n.id)
                    .and_then(|vr| {
                        Some(f64::from(self.scene.presented(n.id)?.rect.edges()[3] - vr.edges()[3]))
                    })
                    .unwrap_or(0.0);
                d_top - d_bot
            } else {
                0.0
            };
            // A held, slightly short stack can have a negative offset even at rest.
            scroll_y = (Some(drawn), active_lag.abs() * f64::from(s) >= f64::from(pixel_snap::RIGID_EPS));
            let drawn32 = drawn as f32;
            let wide = drawn != f64::from(drawn32)
                || drawn.abs() >= crate::el::virtual_list::VIRTUAL_REBASE_THRESHOLD;
            let id = n.id;
            let commit_gen = self.commit.commit_gen();
            let needs = st.snap_phase.needs_sample(commit_gen, pinned, s);
            let mut phase_quad = if self.paint.is_masked_snapshot_pass() {
                (0.0, 0.0, 0.0, 0)
            } else {
                self.step_scroll_snap(i, id, commit_gen, drawn, exact_f64, pinned, held, hold, needs, s)
            };
            if wide {
                scroll_pose::add_f64_err(dy, &mut next_cold.scroll_dy_err, -drawn);
                scroll_pose::add_f64_err(&mut next_rigid[1], &mut next_cold.scroll_rigid_err, -drawn);
                next_cold.in_scroll = true;
            } else if next_cold.in_scroll {
                scroll_pose::add_f32_err(dy, &mut next_cold.scroll_dy_err, -drawn32);
                scroll_pose::add_f32_err(&mut next_rigid[1], &mut next_cold.scroll_rigid_err, -drawn32);
            } else {
                *dy -= drawn32;
                next_rigid[1] -= drawn32;
                next_cold.in_scroll = true;
            }
            // A fractional scroll settles on the combined offset, even after
            // an instant jump. Only pixel-locked scrolls round per viewport.
            if pc_orig.in_scroll && snap_grid && !pc_orig.rigid_gliding[1]
                && (self.reduced_motion || self.snaps_scroll_y(s))
            {
                // Start the child on the pixel its parent painted. Keep the
                // child's own phase fractional: a pinned fold can cancel
                // that part of the scroll further down the tree.
                let parent = (f64::from(pinh.rigid[1]) + pc_orig.scroll_rigid_err) * f64::from(s)
                    + f64::from(pc_orig.snap_phase) + pc_orig.snap_phase_err;
                let grid = scroll_pose::quantize_rigid_y(
                    pinh.rigid[1], pc_orig.scroll_rigid_err, pc_orig.snap_phase, pc_orig.snap_phase_err, s,
                );
                phase_quad.1 += f64::from((grid + 0.5).floor()) - parent;
            }
            scroll_pose::combine_phase_quad(&mut next_cold, phase_quad);
        }
        if self.tree.node(i).scroll_axes.x() {
            if self.paint.is_masked_snapshot_pass() {
                if let Some(st) = self.scroll.scrolls.get(&self.tree.node(i).id) {
                    let drawn_x = grid(st.x.shift() as f32, s);
                    *dx -= drawn_x;
                    next_rigid[0] -= drawn_x;
                }
            } else if let Some(st) = self.scroll.scrolls.get_mut(&self.tree.node(i).id) {
                st.drawn_x = grid(st.x.shift() as f32, s);
                *dx -= st.drawn_x;
                next_rigid[0] -= st.drawn_x;
            }
        }
        let baked_scroll = self.tree.has_retained_layer
            && self.apply_baked_retained_fallback_scroll(i, s, dx, dy, next_rigid, &mut next_cold);
        if !baked_scroll {
            self.step_node_rigid_glide(i, &pc_orig, &mut next_cold, *next_rigid, scroll_y, s);
        }
        if open_cache && sc > 1e-4 {
            *dx += (r_exact[0] / s - rect_pt[0]) / sc;
            let off_y = (r_exact[1] / s - rect_pt[1]) / sc;
            if next_cold.scroll_dy_err != 0.0 {
                scroll_pose::add_f32_err(dy, &mut next_cold.scroll_dy_err, off_y);
            } else {
                *dy += off_y;
            }
        }
        next_cold
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn apply_node_cover_cold(
        k: f32,
        c: [f32; 2],
        p_rect: rune_motion::Rect,
        pinh_dy: f32,
        pinh_clip: [f32; 4],
        r: [f32; 4],
        rect_pt: [f32; 4],
        pc_fade: [f32; 4],
        pc_fade_origin: [f32; 4],
        clip: &mut [f32; 4],
        hit_clip: &mut [f32; 4],
        scale: &mut f32,
        anchor: &mut [f32; 2],
        anchor_to: &mut [f32; 2],
        dx: &mut f32,
        dy: &mut f32,
        cover_offset: &mut [f32; 2],
        outer: &mut Option<[[f32; 4]; 3]>,
    ) {
        *clip = intersect(*clip, r);
        *hit_clip = intersect(*hit_clip, r);
        let plain = [*dx, *dy];
        *dx = rect_pt[0] - p_rect.x + c[0] / k;
        *dy += rect_pt[1] - p_rect.y - pinh_dy + c[1] / k;
        (*scale, *anchor, *anchor_to) = (k, [rect_pt[0], rect_pt[1]], [rect_pt[0], rect_pt[1]]);
        *cover_offset = [*dx - plain[0], *dy - plain[1]];
        *outer = Some([pinh_clip, pc_fade, pc_fade_origin]);
    }

    #[cold]
    #[inline(never)]
    fn store_unturned_drawn_cold(
        &mut self,
        i: usize,
        n_nodes: usize,
        r: [f32; 4],
        s: f32,
        direct_shape_turn: bool,
        full_clip: [f32; 4],
    ) {
        if self.paint.unturned_drawn.is_empty() {
            self.paint.unturned_drawn.resize(n_nodes, ([0.0; 4], NO_CLIP));
        }
        self.paint.unturned_drawn[i] = (
            r.map(|v| v / s),
            if direct_shape_turn { NO_CLIP } else { full_clip },
        );
    }

    #[cold]
    #[inline(never)]
    fn store_slow_inh_cold(&mut self, a: SlowInhColdArgs<'_>) -> (u16, u32) {
        let mut next_cold = a
            .next_cold_opt
            .unwrap_or_else(|| *a.pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(a.pinh)));
        next_cold.first_fade = a.kids_fade;
        next_cold.fade = a.hit_fade;
        next_cold.fade_origin = a.hit_origin;
        next_cold.paint_fade = a.fade;
        next_cold.paint_fade_origin = a.fade_origin;
        next_cold.rounded = a.rounded;
        next_cold.outer = a.outer;
        next_cold.anchor = a.anchor;
        next_cold.anchor_to = a.anchor_to;
        (next_cold.exact_anchor_y, next_cold.exact_anchor_to_y, next_cold.has_exact_anchor) =
            match a.exact_anchor.filter(|_| !a.cover_some) {
                Some([ea, eat]) => (ea, eat, true),
                None => (0.0, 0.0, false),
            };
        next_cold.blur = a.blur;
        next_cold.brightness = a.eff_brightness;
        next_cold.color_matrix = a.eff_color_matrix;
        next_cold.smart_invert_exempt = a.smart_invert_exempt;
        next_cold.cover = a.cover_offset;
        next_cold.pressed = a.pressed;
        next_cold.press_to = a.press_to;
        next_cold.group_rect = a.group_rect;
        next_cold.group_hidden = a.group_hidden;
        if a.scale_motion == ScaleMotion::Still {
            next_cold.still = (a.scale, a.anchor, a.anchor_to);
        }
        if !a.held_moving {
            next_cold.held = (a.scale, a.anchor, a.anchor_to);
        }
        next_cold.scale_target = if a.cover_some { a.scale } else { a.scale_target };
        next_cold.scale_lands_at_one = if a.cover_some { false } else { a.scale_lands_at_one };
        next_cold.press_off_by = if a.cover_some { [0.0; 2] } else { a.press_off_by };
        next_cold.snap_offset = if a.cover_some { [0.0; 2] } else { a.off_d_rest };
        if a.cover_some {
            next_cold.rigid_corr = [0.0; 2];
            next_cold.rigid_gliding = [false; 2];
        }
        next_cold.snap_layer = if a.cover_some { 0 } else { a.snap_layer };
        next_cold.growth_bottom = a.growth_bottom;
        next_cold.screen_units = a.next_screen_units;
        next_cold.snap_parent = a.next_snap_parent;
        let clip_id = self.paint.store_inh_clips(a.parent_clip_id, a.full_clip, a.clip, &mut next_cold);
        let cold_idx = self.paint.store_inh_cold(a.parent_cold, next_cold);
        (clip_id, cold_idx)
    }

    #[cold]
    #[inline(never)]
    fn finish_sticky_fade_cold(&mut self, i: usize, s: f32, first_instance: usize, faded_slot: Option<usize>) {
        if !self.should_skip_retained_root_scroll_fade(i) {
            let n = self.tree.node(i);
            if n.scroll.is_some()
                && n.scroll_edges.fade_style.below_sticky
                && n.scroll_edges.fade > 0.0
            {
                if n.scroll_axes.x() {
                    self.scroll.sticky_frame.mark_below_sticky_x();
                }
                if n.scroll_axes.y() {
                    self.scroll.sticky_frame.mark_below_sticky_y();
                }
            }
            self.fade_below_header(i, s);
        }
        self.fade_beside_sticky_with_own(i, s, first_instance, faded_slot);
    }

    #[cold]
    #[inline(never)]
    fn record_retained_chrome_span_cold(
        &mut self,
        i: usize,
        first_instance: usize,
        layers: &[(usize, usize, usize)],
    ) {
        if let Some(bridge) = self.paint.present.as_deref_mut()
            && !bridge.frame_captures.is_empty()
        {
            let opened_layer = layers.last().is_some_and(|&(owner, _, _)| owner == i);
            let start = first_instance.min(self.instances.len()) as u32;
            let end = self.instances.len() as u32;
            if start < end || opened_layer {
                bridge.chrome_paint_spans.push((self.tree.node(i).id, start, end, opened_layer));
            }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildFinishColdCoreExt {
    fn paint_flight_glyph_pages_cold(&self) -> u32;
    fn begin_sticky_paint_cold(&mut self, n_nodes: usize);
    fn finish_masked_snapshot_paint_cold(&mut self, layers: Vec<(usize, usize, usize)>, active_cache: Option<ActiveCache>, glyph_count: usize) -> bool;
    fn prune_icon_anim_clocks_cold(&mut self);
    fn prune_last_anchor_targets_cold(&mut self);
    fn warn_material_fallback_cold(&mut self);
    fn apply_node_color_filters_cold(&mut self, i: usize, first_instance: usize, eff_brightness: f32, eff_color_matrix: Option<crate::color_matrix::ColorMatrix>);
    fn apply_node_post_paint_clips_cold(&mut self, i: usize, first_instance: usize, primitive_start: usize, surface_start: usize, faded_slot: Option<usize>, text_start: Option<usize>, glyphs_clear: bool, r: [f32; 4], r_paint_exact: [f32; 4], sc: f32, clip: [f32; 4], fade: [f32; 4], fade_origin: [f32; 4], rounded: Option<([f32; 4], [f32; 4])>, layer_round: Option<([f32; 4], [f32; 4])>, has_fade: bool);
    fn apply_child_clip_or_fold_cold(&mut self, i: usize, s: f32, p: &rune_motion::Presented, r: [f32; 4], r_paint_exact: [f32; 4], rect_pt: [f32; 4], sc: f32, unscaled: bool, o: f32, effective_opacity: f32, in_cache: bool, skip_paint: bool, loop_drawn: bool, clip: &mut [f32; 4], fade: &mut [f32; 4], fade_origin: &mut [f32; 4], rounded: &mut Option<([f32; 4], [f32; 4])>, layers: &mut Vec<(usize, usize, usize)>) -> [f32; 4];
    fn setup_node_inh_cold(&mut self, i: usize, s: f32, p: &rune_motion::Presented, pinh: &Inh, pcold_buf: Option<&InhCold>, origin_contain: Option<[f32; 2]>, open_cache: bool, sc: f32, snap_grid: bool, r_exact: [f32; 4], rect_pt: [f32; 4], dx: &mut f32, dy: &mut f32, next_rigid: &mut [f32; 2]) -> InhCold;
    fn apply_node_cover_cold(k: f32, c: [f32; 2], p_rect: rune_motion::Rect, pinh_dy: f32, pinh_clip: [f32; 4], r: [f32; 4], rect_pt: [f32; 4], pc_fade: [f32; 4], pc_fade_origin: [f32; 4], clip: &mut [f32; 4], hit_clip: &mut [f32; 4], scale: &mut f32, anchor: &mut [f32; 2], anchor_to: &mut [f32; 2], dx: &mut f32, dy: &mut f32, cover_offset: &mut [f32; 2], outer: &mut Option<[[f32; 4]; 3]>);
    fn store_unturned_drawn_cold(&mut self, i: usize, n_nodes: usize, r: [f32; 4], s: f32, direct_shape_turn: bool, full_clip: [f32; 4]);
    fn store_slow_inh_cold(&mut self, a: SlowInhColdArgs<'_>) -> (u16, u32);
    fn finish_sticky_fade_cold(&mut self, i: usize, s: f32, first_instance: usize, faded_slot: Option<usize>);
    fn record_retained_chrome_span_cold(&mut self, i: usize, first_instance: usize, layers: &[(usize, usize, usize)]);
}
