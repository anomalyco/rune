//! Paint a resolved node into the isolated target and store what its children inherit.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

impl PaintBuildScaledWalkNodeCoreExt for RuntimeCore {
    /// Checks whether every descendant in `i + 1..end` is provably invisible under `clip` (empty
    /// or strictly outside `vp` by `clip_gap > 2.0`), or strictly contained inside unclipped
    /// offscreen `screen_r` (`screen_gap > 4.0`) with zero out-of-flow or excess-bleed children.
    #[allow(clippy::too_many_arguments)]
    fn try_cull_offscreen_subtree(
        &self,
        pass: &PaintPass,
        i: usize,
        p: &rune_motion::Presented,
        screen_r: [f32; 4],
        clip: [f32; 4],
        vp: [f32; 4],
        blur: f32,
        sc: f32,
        own_sc: f32,
        anchor: [f32; 2],
        anchor_to: [f32; 2],
        size_frac: [Option<f32>; 2],
        screen_units: crate::el::ScreenScale,
        screen_fit: pose::ScreenFit,
        row_h: f32,
        mask: f32,
        visible: bool,
    ) -> Option<usize> {
        let s = pass.scale;
        let empty_clip = !(clip[2] > clip[0] && clip[3] > clip[1]);
        let clip_gap = (vp[0] - clip[2])
            .max(clip[0] - vp[2])
            .max(vp[1] - clip[3])
            .max(clip[1] - vp[3]);
        let clipped_cull = empty_clip || clip_gap > 2.0;
        let n = self.tree.node(i);
        let screen_gap = (vp[0] - screen_r[2])
            .max(screen_r[0] - vp[2])
            .max(vp[1] - screen_r[3])
            .max(screen_r[1] - vp[3]);
        let unclipped_cull = !clipped_cull
            && !visible
            && screen_gap > 4.0
            && self.scene.exiting().is_empty()
            && !self.tree.has_sticky
            && !self.tree.has_dissolve
            && self.motion.loops_is_empty()
            && self.paint.row_dy.is_empty()
            && self.paint.row_h.is_empty()
            && self.paint.row_mask.is_empty()
            && self.commit.virtuals.is_empty()
            && n.scroll.is_none()
            && !n.scroll_axes.x()
            && size_frac == [None, None]
            && screen_fit == pose::ScreenFit::Scaled
            && row_h < 0.0
            && mask < 0.0
            && anchor == anchor_to
            && (own_sc - 1.0).abs() <= 1e-5
            && { let t = self.node_target(i); (p.rect.x - t[0]).abs() < 0.5 && (p.rect.y - t[1]).abs() < 0.5 && (p.rect.x + p.rect.w - t[2]).abs() < 0.5 && (p.rect.y + p.rect.h - t[3]).abs() < 0.5 };
        if !clipped_cull && !unclipped_cull {
            return None;
        }
        if self.scene.store().active_len() != 0 {
            return None;
        }
        let end = subtree_end_fast(&self.tree, &self.paint.keep.or_init().recs, i);
        if end <= i + 1 {
            return None;
        }
        super::cold::certify_offscreen_subtree_cull(self, pass, super::cold::OffscreenCullCtx {
            i, end, empty_clip, clipped_cull, unclipped_cull, clip_gap, screen_gap,
            base_bleed: blur * s * 3.0, scale_px: sc * s, screen_units,
        })
    }

    #[inline(never)]
    fn paint_isolated_node(
        &mut self,
        pass: &mut PaintPass,
        target: &mut CaptureTarget,
        node: IsolatedNode<'_>,
        pcold_buf: &mut Option<InhCold>,
        next: Option<usize>,
    ) -> Result<Option<usize>, String> {
        self.paint_isolated_node_with(pass, target, node, pcold_buf, next, crate::runtime::selectable::SortedSelectionRanges::EMPTY)
    }
}

#[inline]
pub(super) fn paint_isolated_node_sorted(
    core: &mut RuntimeCore,
    pass: &mut PaintPass,
    target: &mut CaptureTarget,
    node: IsolatedNode<'_>,
    pcold_buf: &mut Option<InhCold>,
    next: Option<usize>,
    sel_ranges: crate::runtime::selectable::SortedSelectionRanges<'_>,
) -> Result<Option<usize>, String> {
    core.paint_isolated_node_with(pass, target, node, pcold_buf, next, sel_ranges)
}

trait PaintIsolatedNodeWith {
    fn paint_isolated_node_with(&mut self, pass: &mut PaintPass, target: &mut CaptureTarget, node: IsolatedNode<'_>, pcold_buf: &mut Option<InhCold>, next: Option<usize>, sel_ranges: crate::runtime::selectable::SortedSelectionRanges<'_>) -> Result<Option<usize>, String>;
}

impl PaintIsolatedNodeWith for RuntimeCore {
    #[inline(never)]
    fn paint_isolated_node_with(
        &mut self,
        pass: &mut PaintPass,
        target: &mut CaptureTarget,
        node: IsolatedNode<'_>,
        pcold_buf: &mut Option<InhCold>,
        next: Option<usize>,
        sel_ranges: crate::runtime::selectable::SortedSelectionRanges<'_>,
    ) -> Result<Option<usize>, String> {
        let IsolatedNode {
            index: i, subtree_key, p, mut pinh, mut pinh_clips, parent_cold, parent_clip_id, kids_fade,
            snap_disabled, is_flight, flight_dest, has_children,
        } = node;
        let s = pass.scale;
        let mode = pass.mode;
        let snap_px = |v: f32| grid(v, s) * s;
        let is_sub_root = subtree_key.is_some();
        let pmod = *self.paint.inh_mod_of(&pinh);
        let n = self.tree.node(i);
        let mark = if n.vis.mark != 0 { n.vis.mark } else { pmod.mark };
        let mut own = p.opacity;
        let g_now = group_factor(
            &self.scene,
            self.kbd.focus.keyboard(),
            self.kbd.focus.path(),
            n,
            group_lit(&self.scene, n, pmod.group),
        );
        own *= g_now;
        let base_opacity = (own * pinh.opacity).clamp(0.0, 1.0);
        let hover_owner = n.vis.tracks_hover_paint() || n.vis_flags.hover_group();
        let group = if hover_owner {
            self.scene_get(n.id, P_HOVER).unwrap_or(0.0).clamp(0.0, 1.0)
        } else {
            pmod.group
        };
        let pcold_in = pcold_buf.as_ref().unwrap_or_else(|| self.paint.inh_cold_of(&pinh));
        let (pressed, press_to) = match n.vis.cold.get().and_then(|c| c.press_color) {
            Some(c) => (self.scene_get(n.id, P_PRESS).unwrap_or(0.0).clamp(0.0, 1.0), Some(c)),
            None => (pcold_in.pressed, pcold_in.press_to),
        };
        let track = if n.looping.is_some() { self.motion.loop_track(n.id) } else { None };
        let lnow = if track.is_some() { self.scene.store().node_time(n.id) } else { self.t };
        let loop_value = track.map(|l| l.sample_at(lnow, self.clock, self.reduced_motion));
        if fades(n.looping.as_deref().copied()) && let Some(v) = loop_value {
            own *= v;
        }
        let effective_opacity = (own * pinh.opacity).clamp(0.0, 1.0);
        let dissolve = self.tree.has_dissolve && self.paint.dissolve_scratch.get(i).copied().unwrap_or(false);
        let additive_parent = self.tree.has_dissolve
            && !is_sub_root
            && n.parent().is_some_and(|pr| self.paint.dissolve_scratch.get(pr).copied().unwrap_or(false));
        let paint_own = own * n.vis.layer_opacity;
        let row_h = self.paint.row_h.get(i).copied().unwrap_or(-1.0);
        let size_frac = pose::size_frac(&self.scene, n);
        let shape_size = [
            p.rect.w.max(0.0) * size_frac[0].unwrap_or(1.0),
            if row_h >= 0.0 { row_h.max(0.0) } else { p.rect.h.max(0.0) } * size_frac[1].unwrap_or(1.0),
        ];
        let mut isolate = effective_opacity > 0.001
            && (p.blur > 0.0
                || dissolve
                || additive_parent
                || (paint_own > 0.001
                    && paint_own < 1.0
                    && (next.is_some_and(|j| self.tree.node(j).parent() == Some(i))
                        || n.vis.resolve_shape(shape_size, s, self.paint.passive_shape_mode).is_some_and(|sh| sh.overlaps())
                        || (n.vis.layer_opacity < 1.0 && own_paints(n) + usize::from(n.vis.shadows.is_empty() && self.motion.has_retreating_shadows(n.id)) >= 2))));
        let (mut clip, mut fade) = (pinh_clips.1, pcold_in.paint_fade);
        let mut fade_origin = pcold_in.paint_fade_origin;
        let mut rounded = pcold_in.rounded;

        let nt = self.node_target(i);
        let press_k = pose::interaction_scale(&self.scene, n, nt);
        let press_xy = presented_press_scale_xy(&self.scene, n, nt);
        let has_press_offset = n.handlers.get().is_some_and(|h| h.press_offset.is_some());
        let press_off = if has_press_offset {
            [self.scene_get(n.id, P_PRESS_OX).unwrap_or(0.0), self.scene_get(n.id, P_PRESS_OY).unwrap_or(0.0)]
        } else {
            [0.0; 2]
        };
        let sequence = track.filter(|_| {
            matches!(n.looping.as_ref().map(|l| l.kind), Some(rune_motion::LoopKind::Sequence(_)))
        });
        let static_k = (if n.scale_track() { self.scene_get(n.id, P_SCALE).unwrap_or(n.static_scale) } else { n.static_scale }) * n.vis.uniform_scale_xy();
        let own_sc_rest = p.transform.scale.x
            * press_k
            * sequence.and_then(|l| l.pose(lnow, self.reduced_motion)).map_or(1.0, |pose| pose.scale);
        let (screen_units, screen_fit, own_sc, sc, scale_motion) =
            mode.resolve_node_scale(n, pcold_in.screen_units, is_flight, &pinh, pmod.scale, own_sc_rest * static_k);
        // A matched flight replaces the inherited target scale with its live screen pose.
        // Map both the frame and its natural-size content into the capture's coordinates.
        let crop_ratio = if flight_dest.is_some() && n.vis.flight_fit == crate::el::motion::FlightFit::CropCentered {
            mode.ratio().unwrap_or(1.0)
        } else { 1.0 };
        let sc = sc * crop_ratio;
        if press_off != [0.0; 2] {
            pinh.dx += press_off[0];
            pinh.dy += press_off[1];
        }
        let pivot = match n.vis.origin {
            Some([ox, oy]) => [p.rect.x + ox * p.rect.w, p.rect.y + oy * p.rect.h],
            None => [p.anchor.x, p.anchor.y],
        };
        let centre = [pivot[0] + pinh.dx, pivot[1] + pinh.dy];
        let (in_anchor, in_anchor_to, in_blur) = (pcold_in.anchor, pcold_in.anchor_to, pcold_in.blur);
        let centre_to = [
            in_anchor_to[0] + (centre[0] - in_anchor[0]) * pmod.scale,
            in_anchor_to[1] + (centre[1] - in_anchor[1]) * pmod.scale,
        ];
        let (anchor, anchor_to) = if screen_fit == pose::ScreenFit::Box {
            let pc = pcold_buf.get_or_insert_with(|| *self.paint.inh_cold_of(&pinh));
            pose::rebase_screen_box(&mut self.paint.inh_mods, &mut pinh, pc, centre, centre_to, sc, mode.ratio().unwrap_or(1.0))
        } else if (own_sc - 1.0).abs() > 1e-5 {
            (centre, centre_to)
        } else {
            (in_anchor, in_anchor_to)
        };
        let blur = in_blur + p.blur * sc;
        let n = self.tree.node(i);
        let text_bleed = n.text_spec().map_or(0.0, TextSpec::paint_bleed_pt);
        let shadow_margin = self.shadow_bleed_px(n.id, &n.vis.shadows, 1.5, false, sc * s);
        let mb_margin = if self.reduced_motion { 0.0 } else if n.vis.cold.get().is_none() && n.cold.get().is_none() {
            (0.0_f32 * sc * s).min(crate::el::motion::MAX_MOTION_BLUR_RADIUS) * 0.5
        } else {
            super::cold::isolated_motion_blur_margin_cold(n, sc, s)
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
        // Scaled anchored overlays rebase `pinh.dx`/`pinh.dy` around their scaled pivot
        // (`anchored_inh_at` with `k != 1`), so refresh `sticky_frame` in this pass's `raw_edges`
        // space rather than reading the live pass's bands (restored by `ScaledGuard::drop`).
        if !mode.is_live() && self.tree.has_sticky && self.scroll.sticky_frame.len() == self.tree.slot_cap() {
            pose::update_sticky_frame(&mut self.scroll.sticky_frame, i, n, self.tree.geom(&self.commit.layout).inset(n), raw_edges);
        }
        raw_edges = pose::apply_size_frac(raw_edges, n.vis.origin, size_frac);
        let mut rect_pt = if let Some(dest) = flight_dest {
            pose::flight_frame(&self.scene, n, &p, own_sc, row_h, dest, None).map(|edge| edge * crop_ratio)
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
        if !snap_disabled {
            for (axis, target) in { let (nw, nh) = self.tree.geom(&self.commit.layout).size(n); [nw * size_frac[0].unwrap_or(1.0), nh * size_frac[1].unwrap_or(1.0)] }.into_iter().enumerate() {
                let target = grid(if mode.is_live() { target } else { target * sc }, s);
                if ((rect_pt[axis + 2] - rect_pt[axis]) - target).abs() * s < 1.0 / 32.0 {
                    rect_pt[axis + 2] = rect_pt[axis] + target;
                }
            }
        }
        let cover = if is_flight && { let (nw, nh) = self.tree.geom(&self.commit.layout).size(n); nw > 0.0 && nh > 0.0 } {
            pose::flight_cover(self.motion.launches(), n.id, n, self.tree.geom(&self.commit.layout).size(n), rect_pt, sc)
        } else {
            None
        };
        let r_exact = if snap_disabled { rect_pt.map(|v| v * s) } else { rect_pt.map(snap_px) };
        let unscaled = (sc - 1.0).abs() <= 1e-5 && anchor == anchor_to;
        let ratio_aligned = mode.ratio().is_some_and(|rt| ((own_sc - 1.0).abs() <= 1e-5 || screen_fit == pose::ScreenFit::Box) && (sc - rt).abs() <= 1e-5 && anchor == anchor_to);
        let store = self.scene.store();
        let has_own_turn_inputs = p.transform.rotate != 0.0
            || press_xy.is_some()
            || n.vis.cold.get().is_some_and(|c| c.rotate_x != 0.0 || c.rotate_y != 0.0 || c.affine.is_some() || c.transform_3d.is_some())
            || (store.track_len() > 0 && (store.get(n.id, P_ROTATE_X).is_some() || store.get(n.id, P_ROTATE_Y).is_some()));
        let (can_snap, r, hairline_alpha, w, h, screen_r, own_turn, node_turn, turn_index, turned_layer_idx) =
            if !has_own_turn_inputs && pmod.turn == 0 {
                let can_snap = !snap_disabled;
                let mut r = if can_snap && (unscaled || ratio_aligned) { r_exact.map(f32::round) } else { r_exact };
                let hairline_alpha = if n.vis.cold.get().is_some_and(|c| c.hairline) {
                    let (hr, a) = pixel_snap::hairline(r, r_exact);
                    r = hr;
                    a
                } else {
                    1.0
                };
                let (w, h) = ((r[2] - r[0]).max(0.0), (r[3] - r[1]).max(0.0));
                let screen_r = [r[0], r[1], r[2].max(r[0]), r[3].max(r[1])];
                if let Some(key) = subtree_key {
                    target.fit_subtree(mode, key, screen_r, sc * s)?;
                }
                (can_snap, r, hairline_alpha, w, h, screen_r, None, None, 0, None)
            } else {
                let super::cold::IsolatedTurnOut { can_snap, r, hairline_alpha, w, h, screen_r, own_turn, node_turn, turn_index, turned_layer_idx } =
                    super::cold::resolve_and_open_isolated_turn_cold(
                        self, pass, target,
                        super::cold::IsolatedTurnCtx {
                            i, subtree_key, rotate: p.transform.rotate, press_xy, snap_disabled,
                            snap_aligned: unscaled || ratio_aligned, r_exact, rect_pt, centre_to,
                            flight_dest, is_flight, sc, parent_turn: pmod.turn,
                        },
                        super::cold::TurnClips { pinh_clip0: &mut pinh_clips.0, clip: &mut clip, fade: &mut fade, fade_origin: &mut fade_origin, rounded: &mut rounded },
                    )?;
                (can_snap, r, hairline_alpha, w, h, screen_r, own_turn, node_turn, turn_index, turned_layer_idx)
            };
        let vp = target.viewport;
        let drawn_rect = [screen_r[0] / s, screen_r[1] / s, (screen_r[2] - screen_r[0]) / s, (screen_r[3] - screen_r[1]) / s];
        if pass.write_drawn {
            self.paint.drawn[i] = drawn_rect;
        } else if self.tree.node(i).scroll.is_some() {
            // Preserve `clamp_to_scroll_viewport_cold` parity at non-unit scale ratios by
            // recording only the few scroll viewports in `saved_scroll_drawn`.
            pass.saved_scroll_drawn.push((i, self.paint.drawn[i]));
            self.paint.drawn[i] = drawn_rect;
        }
        let radii = p.radius.0.map(|v| v * sc * s);
        let mixed_mask_fade = if !p.mask.is_none() {
            super::cold::apply_isolated_mask_cold(self, i, &p, r, sc * s, (&mut clip, &mut fade, &mut fade_origin))
        } else {
            None
        };
        let n = self.tree.node(i);
        let outline_margin = match self.node_focus_ring(i, pass.default_ring).or(n.vis.outline).filter(|ol| ol.width > 0.0) {
            Some(ol) => super::cold::isolated_outline_margin_cold(ol, mode, (s, sc, screen_units.non_scaling_strokes), (n.vis.slant, w, h)),
            None => 0.0,
        };
        let m = filter_margin + outline_margin + 2.0;
        let mut vis_r = if mode.is_live() { screen_r } else { paint_content::clip::expand_text_line_layout_x(n, self.tree.geom(&self.commit.layout).inset(n), screen_r, sc, s) };
        if self.tree.has_secure_nodes
            && (n.in_secure() || n.is_secure())
            && let Some(laid) = n.text_layout()
        {
            let ins = self.tree.geom(&self.commit.layout).inset(n);
            vis_r[2] = vis_r[2].max(vis_r[0] + ins[0] * sc * s + laid.view().full_width() * sc);
        }
        let visible = match node_turn {
            None => clip[2] > clip[0] && clip[3] > clip[1] && target.visible(vis_r, clip, m),
            Some(t) => !t.is_singular()
                && overlaps(r, intersect(pinh_clips.0, clip), m)
                && target.visible(screen_r, t.outer_clip, m),
        };

        // Materialize `pcold_buf` only when `pinh.cold != 0`; default (`0`) borrows `&InhCold::DEFAULT`
        // with zero 280 B stack copy across `open_node_layers`, `paint_node_box`, and filters.
        if pcold_buf.is_none() && pinh.cold != 0 {
            *pcold_buf = Some(*self.paint.inh_cold_of(&pinh));
        }
        let pcold_is_default = pcold_buf.is_none();
        let pcold_ref: &InhCold = pcold_buf.as_ref().unwrap_or(&InhCold::DEFAULT);

        let layers::LayerScope {
            o,
            skip_paint,
            in_cache,
            blur_hole,
            effect_emitted,
            glyphs_clear,
            mut hit_clip,
            mut hit_fade,
            mut hit_origin,
            primitive_start,
            surface_start,
            own_round,
            layer_round,
            ring_clip,
            ..
        } = self.open_node_layers(layers::NodeLayers {
            i, s, now: pass.now, p: &p, pinh: &pinh, pinh_clips, pcold_buf: Some(pcold_ref), r, r_exact, radii, w, h, sc,
            scale_target: None,
            m, base_own: 1.0, base_opacity, effective_opacity, paint_own, loop_value: None, loop_vis: false, hairline_alpha, mark, visible, dissolve,
            additive_parent, is_flight, allow_cache: false, own_turn, gpu_presence_k: None, turned_layer_idx,
            node_turn: node_turn.as_ref(),
            next, scale_motion, vp, paint_state_hash: 0, glyph_count: pass.glyph_count,
            clip: &mut clip,
            fade: &mut fade,
            fade_origin: &mut fade_origin,
            rounded: &mut rounded,
            isolate: &mut isolate,
            mixed_mask_fade: mixed_mask_fade.as_ref(),
            layers: &mut pass.layers,
            active_cache: &mut pass.active_cache,
        });

        let first_instance = self.instances.len();
        let painted = !skip_paint && effective_opacity > 0.001 && o > 0.001 && visible;
        let caret = if painted && pass.emit_caret && self.tree.node(i).input.as_ref().is_some_and(|inp| inp.edit.focused) {
            super::cold::isolated_input_caret_cold(self, i, r, sc, s)
        } else {
            None
        };
        let (faded_slot, text_start, border_inset) = if painted {
            primitives::paint_node_box_with(self, primitives::NodePaint {
                i, s, now: pass.now, pinh: &pinh, pinh_clip: pinh_clips.0, pcold_buf: Some(pcold_ref), r, r_exact, raw_edges,
                shape: (can_snap, [rect_pt[0], rect_pt[1]], shape_size),
                radii, w, h, sc, scale_ratio: mode.ratio().unwrap_or(1.0), baked_stroke_scale: 1.0,
                o: o * hairline_alpha,
                base_own: 1.0, hairline_alpha, effective_opacity, base_opacity,
                draw: p.draw,
                m, clip, ring_clip, hit_clip, fade, fade_origin, rounded, vp, pressed, press_to, loop_value, blur_hole,
                effect_emitted, cover, scale_motion, scale_lands_at_one: false,
                snap_rest: None,
                next, default_ring: pass.default_ring, primitive_start, mark, isolate, in_cache, skip_paint, in_open_layer: true,
                loop_vis: false,
                gliding: false,
                pos_gliding: false,
                unscaled,
                un_snapped_offset: self.tree.node(i).vis.offset != [0.0; 2] && !(unscaled && self.tree.node(i).vis.cold.get().is_some_and(|c| c.no_offset_snap)),
                turn_index,
                direct_shape_turn: None,
                caret,
                video_clock: pass.video_clock,
                sel_ranges: sel_ranges.as_slice(),
                mark_ranges: &pass.mark_ranges,
                video_signature: &mut pass.video_signature,
                glyph_count: &mut pass.glyph_count,
            }, crate::runtime::paint::content::SelRanges::Sorted(sel_ranges))
        } else {
            (None, None, [0.0; 4])
        };

        let eff_font_smoothing = self.tree.node(i).vis.cold.rare_extra_get()
            .and_then(|e| e.font_smoothing)
            .or(pcold_ref.font_smoothing);
        let (eff_brightness, smart_invert_exempt, eff_color_matrix) = {
            let n = self.tree.node(i);
            let store = self.scene.store();
            if pcold_is_default && n.vis.cold.get().is_none() && (store.track_len() == 0 || store.get(n.id, P_BRIGHTNESS).is_none()) {
                (1.0, false, None)
            } else {
                super::cold::resolve_and_apply_isolated_color_filters_cold(self, i, first_instance, pcold_ref)
            }
        };
        if first_instance < self.instances.len() && fade.map(f32::to_bits) != [0u32; 4] {
            super::cold::apply_isolated_pack_fade_cold(&mut self.instances[first_instance..], fade, fade_origin, clip);
        }
        if let Some(ts) = text_start
            && self.tree.node(i).input.is_none()
            && self.tree.node(i).text().is_some_and(|spec| spec.truncate_fade || spec.cold.live.is_some())
        {
            super::cold::clip_isolated_text_instances_cold(self, (i, ts), (r, r_exact), sc, clip, fade, fade_origin);
        }
        paint_content::clip::apply_node_rounded_clip(
            &mut self.instances[primitive_start..],
            &mut self.surfaces[surface_start..],
            clip,
            rounded,
            layer_round,
            glyphs_clear,
            text_start.and_then(|ts| ts.checked_sub(primitive_start)),
        );
        if let Some(at) = faded_slot {
            for instance in &mut self.instances[at..at + 2] {
                instance.fade = [0; 4];
            }
        }
        if let Some(matrix) = eff_color_matrix && self.tree.node(i).vis.pixels.is_some() {
            self.wrap_untinted_image_color_matrix_cold(i, first_instance, text_start, matrix, smart_invert_exempt);
        }
        if pass.track_marks {
            self.marks.resize(self.instances.len(), mark);
        }

        if !has_children {
            return Ok(None);
        }

        border_paint::apply_border_child_clip(r, own_round, border_inset, &mut clip, &mut rounded);
        let n = self.tree.node(i);
        if let Some(f) = n.vis.clip.or(n.scroll.map(|_| [0.0; 4])) {
            super::cold::apply_isolated_child_clip_fade_cold(
                self, pass,
                super::cold::ChildClipFadeCtx {
                    i, f, rect_pt, r_exact, r, w, h, sc, unscaled, bottom: p.rect.edges()[3],
                    allow_layer: !skip_paint && effective_opacity > 0.001 && o > 0.001, in_cache, rounded,
                },
                (&mut clip, &mut fade, &mut fade_origin),
            );
        } else if n.collapsing() {
            clip = intersect(r, clip);
        }
        let mask = self.paint.row_mask.get(i).copied().unwrap_or(-1.0);
        if mask >= 0.0 {
            super::cold::apply_isolated_row_mask_cold(
                self, &mut pass.layers, (i, r, w, h),
                (sc, s, !skip_paint && effective_opacity > 0.001 && o > 0.001),
                (&mut hit_clip, &mut clip, &mut fade, &mut fade_origin),
            );
        }
        paint_content::clip::trim_round_mask(&mut clip, &mut rounded, false);

        if pass.can_cull_subtrees
            && node_turn.is_none()
            && cover.is_none()
            && let Some(skip_end) = self.try_cull_offscreen_subtree(
                pass, i, &p, screen_r, clip, vp, blur, sc, own_sc, anchor, anchor_to, size_frac, screen_units, screen_fit, row_h, mask, visible,
            )
        {
            return Ok(Some(skip_end));
        }

        let n = self.tree.node(i);
        let mut dy = pinh.dy;
        let mut next_rigid = pinh.rigid;
        let paint_contain = match n.vis.cold.get().and_then(|c| c.paint_contain) {
            Some(crate::el::PaintContain::Origin(o)) => Some(o),
            _ => None,
        };
        if n.scroll.is_some()
            && let Some(st) = self.scroll.scrolls.get(&n.id)
        {
            let offset = self.stuck_offset(i, p.rect.edges()[3]).unwrap_or(st.offset);
            let drawn = grid(offset as f32 + st.slack.height(), mode.target_scale(s));
            dy -= drawn;
            next_rigid[1] -= drawn;
        }
        let (mut scale, mut anchor, mut anchor_to, mut dx) = (sc, anchor, anchor_to, pinh.dx);
        if n.scroll_axes.x()
            && let Some(st) = self.scroll.scrolls.get(&n.id)
        {
            dx -= st.drawn_x;
            next_rigid[0] -= st.drawn_x;
        }
        let (mut cover_offset, mut outer) = (pcold_ref.cover, pcold_ref.outer);
        let has_cover = cover.is_some();
        let (next_motion, held_moving, scale_tracked) = if mode.is_live() {
            (
                if has_cover { ScaleMotion::Moving } else { scale_motion },
                pinh.held_moving() || has_cover,
                pinh.scale_tracked() && !has_cover && screen_fit == pose::ScreenFit::Scaled,
            )
        } else {
            (ScaleMotion::Still, false, false)
        };
        if let Some((k, c)) = cover {
            super::cold::rebase_isolated_flight_cover_cold(
                super::cold::FlightCoverCtx {
                    k, c, r, rect_pt, px: p.rect.x, py: p.rect.y, pinh_dy: pinh.dy,
                    pinh_clip0: pinh_clips.0, pcold_fade: pcold_ref.fade, pcold_fade_origin: pcold_ref.fade_origin,
                },
                super::cold::FlightCoverState {
                    clip: &mut clip, hit_clip: &mut hit_clip, dx: &mut dx, dy: &mut dy, scale: &mut scale,
                    anchor: &mut anchor, anchor_to: &mut anchor_to, cover_offset: &mut cover_offset, outer: &mut outer,
                },
            );
        }
        let full_clip = intersect(hit_clip, clip);
        inherit_fade(&mut hit_fade, &mut hit_origin, full_clip, fade_origin, fade);
        if node_turn.is_some() {
            super::cold::record_isolated_unturned_drawn_cold(&mut self.paint.unturned_drawn, pass.n_nodes, i, r, s, full_clip);
        }
        let base_clip_id = if is_sub_root { inh::CLIP_DEFAULT } else { parent_clip_id };
        let keep_default_cold = !is_sub_root
            && parent_cold == 0
            && pcold_is_default
            && paint_contain.is_none()
            && kids_fade == 1.0
            && hit_fade == [0.0; 4]
            && hit_origin == NO_CLIP
            && fade == [0.0; 4]
            && fade_origin == NO_CLIP
            && rounded.is_none()
            && outer.is_none()
            && anchor == [0.0; 2]
            && anchor_to == [0.0; 2]
            && blur == 0.0
            && eff_brightness == 1.0
            && eff_color_matrix.is_none()
            && !smart_invert_exempt
            && eff_font_smoothing.is_none()
            && cover_offset == [0.0; 2]
            && pressed == 0.0
            && press_to.is_none()
            && screen_units == crate::el::ScreenScale::NONE;
        let (clip_id, cold_idx) = if keep_default_cold
            && let Some(cid) = inh::store_inh_clips_inline(&mut self.paint.inh_clips, base_clip_id, full_clip, clip)
        {
            (cid, 0)
        } else {
            super::cold::store_non_default_isolated_inh_cold(&mut self.paint, &mut next_rigid, super::cold::IsolatedInhColdCtx {
                pcold_ref, parent_cold: if is_sub_root { 0 } else { parent_cold }, base_clip_id, paint_contain,
                full_clip, clip, kids_fade, hit_fade, hit_origin, fade, fade_origin, rounded, outer, anchor,
                anchor_to, blur, eff_brightness, eff_color_matrix, smart_invert_exempt, eff_font_smoothing, cover_offset, pressed,
                press_to, screen_units,
            })
        };
        let mod_id = self.paint.store_inh_mod(if is_sub_root { 0 } else { pinh.mod_id }, inh::InhMod {
            paint_opacity: o,
            hit_opacity: pmod.hit_opacity * kids_fade,
            scale,
            group,
            mark,
            turn: turn_index,
        });
        self.paint.inh_scratch[i] = Inh {
            opacity: effective_opacity,
            dx,
            dy,
            rigid: next_rigid,
            cold: cold_idx,
            mod_id,
            clip_id,
            scale_motion: next_motion,
            flags: Inh::pack_flags(
                held_moving,
                scale_tracked,
                false,
                skip_paint,
                false,
                snap_disabled || turn_index != 0,
                pinh.snap_steps(),
                pinh.snap_shifted(),
            ),
        };
        if self.tree.has_sticky {
            self.fade_beside_sticky_at_scale_with_own(i, s, mode.ratio(), false, Some((first_instance, faded_slot)));
        }
        Ok(None)
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildScaledWalkNodeCoreExt {
    fn try_cull_offscreen_subtree(&self, pass: &PaintPass, i: usize, p: &rune_motion::Presented, screen_r: [f32; 4], clip: [f32; 4], vp: [f32; 4], blur: f32, sc: f32, own_sc: f32, anchor: [f32; 2], anchor_to: [f32; 2], size_frac: [Option<f32>; 2], screen_units: crate::el::ScreenScale, screen_fit: pose::ScreenFit, row_h: f32, mask: f32, visible: bool) -> Option<usize>;
    fn paint_isolated_node(&mut self, pass: &mut PaintPass, target: &mut CaptureTarget, node: IsolatedNode<'_>, pcold_buf: &mut Option<InhCold>, next: Option<usize>) -> Result<Option<usize>, String>;
}
