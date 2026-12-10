//! Per-node isolated paint walk shared by `RuntimeCore::prepare_subtree_capture`,
//! `RuntimeCore::paint_at_scale`, and `RuntimeCore::paint_subtree_at_scale`.

use super::{IsolatedScaleMode, WalkScope};
use super::super::*;

impl RuntimeCore {
    pub(in crate::runtime::paint::build) fn paint_isolated_nodes(
        &mut self,
        order: &[usize],
        mode: IsolatedScaleMode,
        scope: WalkScope<'_>,
    ) -> Result<([f32; 2], (u32, u32)), String> {
        let _blend = crate::theme::scope(self.paint.srgb_blend);
        let s = self.env.scale;
        let snap_px = |v: f32| grid(v, s) * s;
        let n_nodes = self.tree.nodes.len();
        let now = self.t;
        let video_clock = crate::video::Clock::Virtual(self.clock);
        let mut video_signature = 0u64;
        let mut glyph_count = 0usize;
        let sel_ranges = self.painted_selection_ranges();
        let mark_ranges = self.mark_ranges();
        let default_ring = self.default_ring_owner();
        let flying = !self.motion.flying.is_empty();
        let tree_order = !self.paint.layer_paint_order.is_empty();
        let track_marks = self.track_marks;
        let emit_caret = !mode.is_live() && self.caret_window_focused();
        let base_root_inh = mode.base_root_inh(self.root_inh());

        let (subtree_root, subtree_key, subtree_inh) = match scope {
            WalkScope::Window { .. } => (None, "", None),
            WalkScope::Subtree { key, root_idx, root_pinh, root_pcold } => {
                (Some(root_idx), key, Some((root_pinh, root_pcold)))
            }
        };
        let mut origin_px = [0.0f32; 2];
        let mut target_size = match scope {
            WalkScope::Window { size } => size,
            WalkScope::Subtree { .. } => (0, 0),
        };
        let mut vp = match scope {
            WalkScope::Window { size } => [0.0, 0.0, size.0 as f32, size.1 as f32],
            WalkScope::Subtree { .. } => NO_CLIP,
        };

        let mut layers: Vec<(usize, usize, usize)> = Vec::new();
        let mut active_cache: Option<ActiveCache> = None;

        for (pos, &i) in order.iter().enumerate() {
            let is_sub_root = subtree_root == Some(i);
            let node_id = self.tree.nodes[i].id;
            let node_parent = self.tree.nodes[i].parent();
            let is_flight = flying && self.motion.flying.iter().any(|f| f.0 == node_id);
            let flight_in_place = is_flight
                && self.tree.nodes[i].vis.flight_in_place
                && !self.motion.launches().launched(node_id);
            let lift = !is_sub_root && is_flight && !flight_in_place;
            let raised = !is_sub_root
                && (self.tree.nodes[i].vis_flags.raise()
                    || (tree_order && self.paint.is_lifted_anchor(i)))
                && !lift;
            if lift || raised {
                self.close_layers(None, &mut layers, &mut active_cache, &mut glyph_count);
            }
            if !is_sub_root {
                self.close_layers_for_node(i, node_parent, &mut layers, &mut active_cache, &mut glyph_count);
            }

            let Some(mut p) = self.scene.presented(node_id) else {
                if is_sub_root {
                    return Err(format!("element {subtree_key:?} has no presented layout"));
                }
                continue;
            };
            let presented_y = p.rect.y;
            let (mut pinh, mut pcold_buf) = if let (true, Some((r_inh, r_cold))) = (is_sub_root, subtree_inh) {
                (r_inh, Some(r_cold))
            } else {
                let h = node_parent.map_or(base_root_inh, |pr| self.paint.inh_scratch[pr]);
                (h, None)
            };
            let n = &self.tree.nodes[i];
            let snap_disabled = pinh.snap_off() || n.vis_flags.no_pixel_snap();
            if snap_disabled && let Some(exact) = self.scene.exact_rect(n.id) {
                p.rect = exact;
            }
            let parent_cold = pinh.cold;
            if self.tree.nodes[i].hidden || pinh.anchor_hidden() || crate::runtime::commit::inline::is_elided_inline_child(&self.tree.nodes, i) {
                if is_sub_root {
                    return Err(format!("element {subtree_key:?} is hidden"));
                }
                pinh.set_anchor_hidden(true);
                self.paint.inh_scratch[i] = pinh;
                self.paint.drawn[i] = [0.0; 4];
                self.paint.seen[i] = false;
                continue;
            }

            if !is_sub_root && parent_cold != 0 {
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
            if !is_sub_root
                && let Some(span) = n.sticky.as_ref().and_then(|st| st.reveal)
                && let Some(pr) = n.parent()
            {
                let held = if self.tree.has_sticky {
                    self.scroll.stuck.get(pr).map_or(0.0, |&st| sticky::max_stuck(st))
                } else {
                    0.0
                };
                let shown = (held / span).clamp(0.0, 1.0);
                pinh.opacity *= shown;
                pinh.paint_opacity *= shown;
            }
            let row_dy = (f64::from(self.paint.row_dy.get(i).copied().unwrap_or(0.0)) + self.virtual_growth_origin(i)) as f32;
            pinh.dy += row_dy;
            pinh.grow_rigid(row_dy);

            if !is_sub_root && let Some(a) = self.tree.nodes[i].above.as_ref() {
                if let Some(j) = anchor_index_live_in(
                    &self.tree.nodes,
                    self.tree.key_index_for(&self.tree.nodes, self.commit.commit_gen()),
                    i,
                    a,
                    |idx| self.subtree_exiting(idx),
                ) {
                    let mut pc = pcold_buf.unwrap_or_else(|| *self.paint.inh_cold_of(&pinh));
                    if let Some(ratio) = mode.ratio() {
                        self.anchored_inh_scaled(i, j, a, &p, ratio, &mut pinh, &mut pc);
                    } else {
                        let saved = self.anchored_inh(i, j, a, &p, &mut pinh, &mut pc);
                        self.paint.last_anchor_targets.insert(node_id, saved);
                    }
                    pcold_buf = Some(pc);
                } else if self.subtree_exiting(i)
                    && let Some((mut target, mut k, mut bounds)) = self.paint.last_anchor_targets.get(&node_id).copied()
                {
                    if let Some(r) = mode.ratio() {
                        (target, k, bounds) = (target.map(|v| v * r), k * r, bounds.map(|v| v * r));
                    }
                    let mut pc = pcold_buf.unwrap_or_else(|| *self.paint.inh_cold_of(&pinh));
                    self.anchored_inh_at(i, a, target, k, bounds, ScaleMotion::Still, &p, &mut pinh, &mut pc);
                    pcold_buf = Some(pc);
                } else {
                    pinh.set_anchor_hidden(true);
                    pinh.opacity = 0.0;
                    pinh.paint_opacity = 0.0;
                    pinh.hit_opacity = 0.0;
                    self.paint.inh_scratch[i] = pinh;
                    continue;
                }
            }

            let kids_fade = if !is_sub_root && self.tree.has_sticky {
                let kf = self.apply_sticky_inh(i, node_parent, &p, &mut pinh, &mut pcold_buf, &layers);
                if let Some(ratio) = mode.ratio().filter(|&r| r != 1.0)
                    && let Some(&(_, top)) = self.scroll.sticky_bands.iter().find(|b| Some(b.0) == node_parent)
                {
                    pinh.paint_clip[1] = top * ratio;
                }
                kf
            } else {
                1.0
            };

            if raised {
                let mut pc = pcold_buf.unwrap_or_else(|| *self.paint.inh_cold_of(&pinh));
                self.reopen_raised_layers(node_parent, subtree_root, &mut pinh, &mut pc, &mut layers, s);
                pcold_buf = Some(pc);
            }

            let flight_dest = if is_flight {
                let mut pc = pcold_buf.unwrap_or_else(|| *self.paint.inh_cold_of(&pinh));
                let (root_dy, target_y) = (self.root_y_offset(), self.tree.nodes[i].target[1]);
                let dest = self.motion.flight_inh(
                    &self.tree.nodes, &self.paint, &self.scene, self.commit.commit_gen(), node_id,
                    node_parent, !is_sub_root && !flight_in_place, presented_y, target_y, root_dy, s, false, &mut pinh, &mut pc,
                );
                pcold_buf = Some(pc);
                dest
            } else {
                None
            };

            let pcold = pcold_buf.unwrap_or_else(|| *self.paint.inh_cold_of(&pinh));
            let n = &self.tree.nodes[i];
            let mark = if n.vis.mark != 0 { n.vis.mark } else { pinh.mark };
            let mut own = p.opacity;
            let g_now = group_factor(
                &self.scene,
                self.kbd.focus.keyboard(),
                self.kbd.focus.path(),
                n,
                group_lit(&self.scene, n, pinh.group),
            );
            own *= g_now;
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
            let track = self.motion.loop_track(n.id);
            let lnow = if track.is_some() { self.scene.store().node_time(n.id) } else { self.t };
            let loop_value = track.map(|l| l.sample_at(lnow, self.clock, self.reduced_motion));
            if fades(n.looping.as_deref().copied()) && let Some(v) = loop_value {
                own *= v;
            }
            let effective_opacity = (own * pinh.opacity).clamp(0.0, 1.0);
            let next = order.get(pos + 1).copied();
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
                        && (next.is_some_and(|j| self.tree.nodes[j].parent() == Some(i))
                            || n.vis.resolve_shape(shape_size, s, self.paint.passive_shape_mode).is_some_and(|sh| sh.overlaps())
                            || (n.vis.layer_opacity < 1.0 && own_paints(n) >= 2))));
            let (mut clip, mut fade) = (pinh.paint_clip, pcold.paint_fade);
            let mut fade_origin = pcold.paint_fade_origin;
            let mut rounded = pcold.rounded;

            let press_k = pose::interaction_scale(&self.scene, n);
            let has_press_offset = n.handlers.get().is_some_and(|h| h.press_offset.is_some());
            let press_off = if has_press_offset {
                [self.scene.get(n.id, P_PRESS_OX).unwrap_or(0.0), self.scene.get(n.id, P_PRESS_OY).unwrap_or(0.0)]
            } else {
                [0.0; 2]
            };
            let sequence = track.filter(|_| {
                matches!(n.looping.as_ref().map(|l| l.kind), Some(rune_motion::LoopKind::Sequence(_)))
            });
            let static_k = (if n.scale_track() { self.scene.get(n.id, P_SCALE).unwrap_or(n.static_scale) } else { n.static_scale }) * n.vis.uniform_scale_xy();
            let own_sc_rest = p.transform.scale.x
                * press_k
                * sequence.and_then(|l| l.pose(lnow, self.reduced_motion)).map_or(1.0, |pose| pose.scale);
            let (screen_units, own_sc, sc, scale_motion) =
                mode.resolve_node_scale(n, pcold.screen_units, is_flight, &pinh, own_sc_rest * static_k);
            if press_off != [0.0; 2] {
                pinh.dx += press_off[0];
                pinh.dy += press_off[1];
            }
            let pivot = match n.vis.origin {
                Some([ox, oy]) => [p.rect.x + ox * p.rect.w, p.rect.y + oy * p.rect.h],
                None => [p.anchor.x, p.anchor.y],
            };
            let centre = [pivot[0] + pinh.dx, pivot[1] + pinh.dy];
            let centre_to = [
                pcold.anchor_to[0] + (centre[0] - pcold.anchor[0]) * pinh.scale,
                pcold.anchor_to[1] + (centre[1] - pcold.anchor[1]) * pinh.scale,
            ];
            let (anchor, anchor_to) = if (own_sc - 1.0).abs() > 1e-5 {
                (centre, centre_to)
            } else {
                (pcold.anchor, pcold.anchor_to)
            };
            let blur = pcold.blur + p.blur * sc;
            let text_bleed = n.text_spec().map_or(0.0, TextSpec::paint_bleed_pt);
            let filter_margin = blur * s * 3.0 + (n.vis.effect.map_or(0.0, |e| e.bleed) + text_bleed) * sc * s;

            let mut raw_edges = p.rect.edges();
            raw_edges[0] += pinh.dx;
            raw_edges[2] += pinh.dx;
            raw_edges[1] += pinh.dy;
            raw_edges[3] += pinh.dy;
            if row_h >= 0.0 {
                raw_edges[3] = raw_edges[1] + row_h;
            }
            raw_edges = pose::apply_size_frac(raw_edges, n.vis.origin, size_frac);
            let mut rect_pt = if let Some(dest) = flight_dest {
                pose::flight_frame(&self.scene, n, &p, own_sc, row_h, dest)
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
                for (axis, target) in [n.local.w * size_frac[0].unwrap_or(1.0), n.local.h * size_frac[1].unwrap_or(1.0)].into_iter().enumerate() {
                    let target = grid(if mode.is_live() { target } else { target * sc }, s);
                    if ((rect_pt[axis + 2] - rect_pt[axis]) - target).abs() * s < 1.0 / 32.0 {
                        rect_pt[axis + 2] = rect_pt[axis] + target;
                    }
                }
            }
            let cover = if is_flight && n.local.w > 0.0 && n.local.h > 0.0 {
                pose::flight_cover(self.motion.launches(), node_id, n, rect_pt, sc)
            } else {
                None
            };
            let r_exact = if snap_disabled { rect_pt.map(|v| v * s) } else { rect_pt.map(snap_px) };
            let own_rotate_y = presented_rotate_y(&self.scene, n);
            let can_snap = !snap_disabled && p.transform.rotate == 0.0 && own_rotate_y == 0.0 && !n.vis.has_layer_affine();
            let unscaled = (sc - 1.0).abs() <= 1e-5 && anchor == anchor_to;
            let ratio_aligned = mode.ratio().is_some_and(|rt| (own_sc - 1.0).abs() <= 1e-5 && (sc - rt).abs() <= 1e-5 && anchor == anchor_to);
            let mut r = if can_snap && (unscaled || ratio_aligned) {
                r_exact.map(f32::round)
            } else {
                r_exact
            };
            let hairline_alpha = if n.vis.cold.get().is_some_and(|c| c.hairline) {
                let (hr, a) = pixel_snap::hairline(r, r_exact);
                r = hr;
                a
            } else {
                1.0
            };
            let (w, h) = ((r[2] - r[0]).max(0.0), (r[3] - r[1]).max(0.0));

            let turn_pivot = pose::turn_pivot(flight_dest, n.vis.origin, rect_pt, centre_to, s);
            let own_turn = resolve_own_turn(p.transform.rotate, own_rotate_y, &n.vis, turn_pivot, sc * s);
            let (node_turn, turn_index) = if pinh.turn == 0 && own_turn.is_none() {
                (None, 0)
            } else {
                let mut outer_clip = intersect(pinh.clip, clip);
                if let Some((mask, _)) = rounded {
                    outer_clip = intersect(outer_clip, mask);
                }
                compose_turn(&mut self.paint.turn_scratch, pinh.turn, own_turn, ([r[0], r[1], w, h], outer_clip))
            };

            let mut screen_r = [r[0], r[1], r[2].max(r[0]), r[3].max(r[1])];
            if let Some(t) = node_turn {
                screen_r = t.bbox(screen_r);
            }
            if is_sub_root {
                let (x0, y0, x1, y1) = (screen_r[0].floor(), screen_r[1].floor(), screen_r[2].ceil(), screen_r[3].ceil());
                let (w_px, h_px) = mode.validate_subtree_dims((x1 - x0).max(0.0), (y1 - y0).max(0.0), subtree_key)?;
                origin_px = [x0, y0];
                target_size = (w_px, h_px);
                vp = [x0, y0, x0 + w_px as f32, y0 + h_px as f32];
            }

            if let Some(lt) = own_turn {
                if !node_turn.is_some_and(Turn::is_singular) {
                    open_turned_layer(
                        &mut self.instances,
                        &mut layers,
                        (i, self.surfaces.len()),
                        [r[0], r[1], w, h],
                        lt,
                        (&mut clip, &mut fade, &mut fade_origin, &mut rounded),
                    );
                } else {
                    (clip, fade, fade_origin, rounded) = (NO_CLIP, [0.0; 4], NO_CLIP, None);
                }
                pinh.clip = NO_CLIP;
            }
            self.paint.drawn[i] = [screen_r[0] / s, screen_r[1] / s, (screen_r[2] - screen_r[0]) / s, (screen_r[3] - screen_r[1]) / s];
            if cover.is_none() {
                self.paint.drawn_scale[i] = sc;
            }
            let radii = p.radius.0.map(|v| v * sc * s);
            if !p.mask.is_none() {
                let ins = p.mask.inset.0.map(|v| v * sc * s);
                let fea = p.mask.feather.0.map(|v| (v * sc * s).clamp(-65504.0, 65504.0));
                clip = [
                    (r[0] + ins[0]).max(clip[0]),
                    (r[1] + ins[1]).max(clip[1]),
                    (r[2] - ins[2]).min(clip[2]),
                    (r[3] - ins[3]).min(clip[3]),
                ];
                inherit_fade(&mut fade, &mut fade_origin, clip, [r[0] + ins[0], r[1] + ins[1], r[2] - ins[2], r[3] - ins[3]], fea);
            }
            let m = filter_margin + 2.0;
            let vis_r = if mode.is_live() { screen_r } else { paint_content::clip::expand_text_line_layout_x(n, screen_r, sc, s) };
            let visible = match node_turn {
                None => {
                    clip[2] > clip[0]
                        && clip[3] > clip[1]
                        && vis_r[2] >= clip[0].max(vp[0]) - m
                        && vis_r[0] <= clip[2].min(vp[2]) + m
                        && vis_r[3] >= clip[1].max(vp[1]) - m
                        && vis_r[1] <= clip[3].min(vp[3]) + m
                }
                Some(t) => !t.is_singular() && {
                    let lc = intersect(pinh.clip, clip);
                    let oc = t.outer_clip;
                    r[2] >= lc[0] - m
                        && r[0] <= lc[2] + m
                        && r[3] >= lc[1] - m
                        && r[1] <= lc[3] + m
                        && screen_r[2] >= oc[0].max(vp[0]) - m
                        && screen_r[0] <= oc[2].min(vp[2]) + m
                        && screen_r[3] >= oc[1].max(vp[1]) - m
                        && screen_r[1] <= oc[3].min(vp[3]) + m
                }
            };
            self.paint.seen[i] = visible;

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
                layer_round,
                ..
            } = self.open_node_layers(layers::NodeLayers {
                i, s, now, p: &p, pinh: &pinh, pcold: &pcold, r, r_exact, radii, w, h, sc,
                scale_target: None,
                m, base_own: 1.0, base_opacity, effective_opacity, paint_own, loop_value: None, loop_vis: false, hairline_alpha, mark, visible, dissolve,
                additive_parent, is_flight, allow_cache: false, own_turn,
                node_turn: node_turn.as_ref(),
                next, scale_motion, vp, paint_state_hash: 0, glyph_count,
                clip: &mut clip,
                fade: &mut fade,
                fade_origin: &mut fade_origin,
                rounded: &mut rounded,
                isolate: &mut isolate,
                layers: &mut layers,
                active_cache: &mut active_cache,
            });

            let first_instance = self.instances.len();
            let painted = !skip_paint && effective_opacity > 0.001 && o > 0.001 && visible;
            let caret = if painted && emit_caret {
                let n = &self.tree.nodes[i];
                n.input
                    .as_ref()
                    .filter(|inp| inp.edit.focused && self.can_focus(i) && !self.node_disabled(i))
                    .and_then(|_| input_caret(n, r, sc, s, false, &mut self.edit.input_scroll).map(|(c, _)| c))
            } else {
                None
            };
            let (faded_slot, text_start) = if painted {
                self.paint_node_box(primitives::NodePaint {
                    i, s, now, pinh: &pinh, pcold: &pcold, r, r_exact, raw_edges,
                    shape: (can_snap, [rect_pt[0], rect_pt[1]], shape_size),
                    radii, w, h, sc,
                    o: o * hairline_alpha,
                    base_own: 1.0, hairline_alpha, effective_opacity, base_opacity,
                    draw: p.draw,
                    m, clip, hit_clip, fade, fade_origin, vp, pressed, press_to, loop_value, blur_hole,
                    effect_emitted, cover, scale_motion, scale_lands_at_one: false,
                    snap_rest: None,
                    next, default_ring, primitive_start, mark, isolate, in_cache, skip_paint, in_open_layer: true,
                    loop_vis: false,
                    gliding: false,
                    pos_gliding: false,
                    unscaled,
                    un_snapped_offset: self.tree.nodes[i].vis.offset != [0.0; 2] && !(unscaled && self.tree.nodes[i].vis.cold.get().is_some_and(|c| c.no_offset_snap)),
                    turn_index,
                    direct_shape_turn: None,
                    caret,
                    video_clock,
                    sel_ranges: &sel_ranges,
                    mark_ranges: &mark_ranges,
                    video_signature: &mut video_signature,
                    glyph_count: &mut glyph_count,
                })
            } else {
                (None, None)
            };

            let (eff_brightness, eff_color_matrix) = if mode.is_live() {
                (pcold.brightness, pcold.color_matrix)
            } else {
                let b = self.node_eff_brightness(i, pcold.brightness);
                if (b - 1.0).abs() > 1e-6 {
                    blend::apply_instances_brightness(&mut self.instances[first_instance..], b, self.paint.srgb_blend);
                }
                let cm = self.tree.nodes[i].vis.resolve_color_matrix(pcold.color_matrix);
                if let Some(matrix) = cm {
                    blend::apply_instances_color_matrix(&mut self.instances[first_instance..], matrix, self.paint.srgb_blend);
                }
                (b, cm)
            };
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
            self.clip_text_instances(i, text_start, (r, r_exact), sc, text_clip, fade, fade_origin);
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
            if track_marks {
                self.marks.resize(self.instances.len(), mark);
            }

            let n = &self.tree.nodes[i];
            if let Some(f) = n.vis.clip.or(n.scroll.map(|_| [0.0; 4])) {
                let (axes, fade_axes) = (n.child_clip_axes(), n.clip_axes().unwrap_or(crate::el::ClipAxes::Both));
                let rs = if mode.is_live() {
                    self.paint.slide_anchor(&self.tree.nodes, &self.motion, &self.scene, s, self.reduced_motion, i, rect_pt, r_exact, r, if unscaled { 1.0 } else { sc })
                } else {
                    r
                };
                clip = axes.intersect(clip, rs);
                let allow_sfb = !skip_paint && !in_cache && effective_opacity > 0.001 && o > 0.001;
                let (own, origin) = self.resolve_scroll_fade_with_blur(i, fade_axes.mask_fade(f), rs, sc * s, p.rect.edges()[3], clip, rounded, allow_sfb, &mut layers);
                inherit_fade(&mut fade, &mut fade_origin, clip, origin, own);
            } else if n.collapsing() {
                clip = intersect(r, clip);
            }
            let n = &self.tree.nodes[i];
            let mask = self.paint.row_mask.get(i).copied().unwrap_or(-1.0);
            if mask >= 0.0 {
                clip[3] = clip[3].min(r[3]);
                if self.paint.row_lifts.iter().any(|&(ri, _)| ri == i) {
                    let inset = self.fold_lift_clip_top(i);
                    let top = if inset > 0.0 { (r[1] + inset * sc * s).floor() } else { r[1] };
                    clip[1] = clip[1].max(top);
                }
                inherit_fade(&mut fade, &mut fade_origin, clip, r, [0.0, 0.0, 0.0, self.growth_feather(i)]);
            }

            let mut dy = pinh.dy;
            let mut next_rigid = pinh.rigid;
            let mut next_cold = pcold;
            if let Some(crate::el::PaintContain::Origin(o)) = n.vis.cold.get().and_then(|c| c.paint_contain) {
                next_cold.contain_at(&mut next_rigid, o);
            }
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
            let (mut cover_offset, mut outer) = (pcold.cover, pcold.outer);
            let has_cover = cover.is_some();
            let (next_motion, held_moving, scale_tracked) = if mode.is_live() {
                (
                    if has_cover { ScaleMotion::Moving } else { scale_motion },
                    pinh.held_moving() || has_cover,
                    pinh.scale_tracked() && !has_cover,
                )
            } else {
                (ScaleMotion::Still, false, false)
            };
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
            let full_clip = intersect(hit_clip, clip);
            inherit_fade(&mut hit_fade, &mut hit_origin, full_clip, fade_origin, fade);
            if node_turn.is_some() {
                if self.paint.unturned_drawn.is_empty() {
                    self.paint.unturned_drawn.resize(n_nodes, ([0.0; 4], NO_CLIP));
                }
                self.paint.unturned_drawn[i] = (r.map(|v| v / s), full_clip);
            }
            (next_cold.first_fade, next_cold.fade, next_cold.fade_origin, next_cold.paint_fade, next_cold.paint_fade_origin) = (kids_fade, hit_fade, hit_origin, fade, fade_origin);
            (next_cold.rounded, next_cold.outer, next_cold.anchor, next_cold.anchor_to, next_cold.blur, next_cold.brightness, next_cold.color_matrix) = (rounded, outer, anchor, anchor_to, blur, eff_brightness, eff_color_matrix);
            (next_cold.cover, next_cold.pressed, next_cold.press_to, next_cold.snap_parent, next_cold.screen_units) = (cover_offset, pressed, press_to, None, screen_units);
            let cold_idx = self.paint.store_inh_cold(if is_sub_root { 0 } else { parent_cold }, next_cold);
            self.paint.inh_scratch[i] = Inh {
                opacity: effective_opacity,
                paint_opacity: o,
                hit_opacity: pinh.hit_opacity * kids_fade,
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
        }

        self.close_layers(None, &mut layers, &mut active_cache, &mut glyph_count);
        if track_marks {
            self.marks.resize(self.instances.len(), 0);
        }
        Ok((origin_px, target_size))
    }

    fn node_eff_brightness(&self, i: usize, inherited: f32) -> f32 {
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
        (inherited * own_b).max(0.0)
    }
}
