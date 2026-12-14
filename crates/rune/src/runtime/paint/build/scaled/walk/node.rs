//! Paint a resolved node into the isolated target and store what its children inherit.

use super::*;

impl RuntimeCore {
    pub(super) fn paint_isolated_node(
        &mut self,
        pass: &mut PaintPass,
        target: &mut CaptureTarget,
        node: IsolatedNode<'_>,
        next: Option<usize>,
    ) -> Result<(), String> {
        let IsolatedNode {
            index: i, subtree_key, p, mut pinh, mut pinh_clips, mut pcold, parent_cold, parent_clip_id, kids_fade,
            snap_disabled, is_flight, flight_dest,
        } = node;
        let s = pass.scale;
        let mode = pass.mode;
        let snap_px = |v: f32| grid(v, s) * s;
        let is_sub_root = subtree_key.is_some();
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
                        || (n.vis.layer_opacity < 1.0 && own_paints(n) + usize::from(n.vis.shadows.is_empty() && self.motion.has_retreating_shadows(n.id)) >= 2))));
        let (mut clip, mut fade) = (pinh_clips.1, pcold.paint_fade);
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
        let (screen_units, screen_fit, own_sc, sc, scale_motion) =
            mode.resolve_node_scale(n, pcold.screen_units, is_flight, &pinh, own_sc_rest * static_k);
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
        let centre_to = [
            pcold.anchor_to[0] + (centre[0] - pcold.anchor[0]) * pinh.scale,
            pcold.anchor_to[1] + (centre[1] - pcold.anchor[1]) * pinh.scale,
        ];
        let (anchor, anchor_to) = if screen_fit == pose::ScreenFit::Box {
            pose::rebase_screen_box(&mut pinh, &mut pcold, centre, centre_to, sc, mode.ratio().unwrap_or(1.0))
        } else if (own_sc - 1.0).abs() > 1e-5 {
            (centre, centre_to)
        } else {
            (pcold.anchor, pcold.anchor_to)
        };
        let blur = pcold.blur + p.blur * sc;
        let text_bleed = n.text_spec().map_or(0.0, TextSpec::paint_bleed_pt);
        let shadow_margin = self.shadow_bleed_px(n.id, &n.vis.shadows, 1.5, false, sc * s);
        let mb_margin = if self.reduced_motion {
            0.0
        } else {
            let base = n.vis.cold.get().and_then(|c| c.motion_blur.as_deref()).map_or(0.0, |m| m.max_radius());
            let live_cap = if base == 0.0
                && n.cold.get().is_some_and(|c| {
                    c.live.iter().any(|b| {
                        matches!(b.property, crate::live::Property::MotionBlur | crate::live::Property::MotionBlurAffine)
                    })
                })
            {
                crate::el::motion::MotionBlur::NONE.max_radius()
            } else {
                base
            };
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
            for (axis, target) in [n.local.w * size_frac[0].unwrap_or(1.0), n.local.h * size_frac[1].unwrap_or(1.0)].into_iter().enumerate() {
                let target = grid(if mode.is_live() { target } else { target * sc }, s);
                if ((rect_pt[axis + 2] - rect_pt[axis]) - target).abs() * s < 1.0 / 32.0 {
                    rect_pt[axis + 2] = rect_pt[axis] + target;
                }
            }
        }
        let cover = if is_flight && n.local.w > 0.0 && n.local.h > 0.0 {
            pose::flight_cover(self.motion.launches(), n.id, n, rect_pt, sc)
        } else {
            None
        };
        let r_exact = if snap_disabled { rect_pt.map(|v| v * s) } else { rect_pt.map(snap_px) };
        let (own_rotate_x, own_rotate_y) = (presented_rotate_x(&self.scene, n), presented_rotate_y(&self.scene, n));
        let can_snap = !snap_disabled && p.transform.rotate == 0.0 && own_rotate_x == 0.0 && own_rotate_y == 0.0 && !n.vis.has_transform_3d() && !n.vis.has_layer_affine();
        let unscaled = (sc - 1.0).abs() <= 1e-5 && anchor == anchor_to;
        let ratio_aligned = mode.ratio().is_some_and(|rt| ((own_sc - 1.0).abs() <= 1e-5 || screen_fit == pose::ScreenFit::Box) && (sc - rt).abs() <= 1e-5 && anchor == anchor_to);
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
        let own_turn = resolve_own_turn(p.transform.rotate, own_rotate_x, own_rotate_y, &n.vis, turn_pivot, sc * s);
        let (node_turn, turn_index) = if pinh.turn == 0 && own_turn.is_none() {
            (None, 0)
        } else {
            let mut outer_clip = intersect(pinh_clips.0, clip);
            if let Some((mask, _)) = rounded {
                outer_clip = intersect(outer_clip, mask);
            }
            compose_turn(&mut self.paint.turn_scratch, pinh.turn, own_turn, ([r[0], r[1], w, h], outer_clip))
        };

        let mut screen_r = [r[0], r[1], r[2].max(r[0]), r[3].max(r[1])];
        if let Some(t) = node_turn {
            screen_r = t.bbox(screen_r);
        }
        if let Some(key) = subtree_key {
            target.fit_subtree(mode, key, screen_r)?;
        }
        let vp = target.viewport;

        let mut turned_layer_idx = None;
        if let Some(lt) = own_turn {
            if !node_turn.is_some_and(Turn::is_singular) {
                if is_flight { let fs = self.fade_stops(); layers::maybe_isolate_flight_fade_stops(i, n.id, true, false, false, self.motion.flight_clips(), fs, [r[0], r[1], w, h], (&mut clip, &mut fade, &mut fade_origin), &mut self.instances, &mut pass.layers, self.surfaces.len()); }
                turned_layer_idx = Some(open_turned_layer(
                    &mut self.instances,
                    &mut pass.layers,
                    (i, self.surfaces.len()),
                    [r[0], r[1], w, h],
                    lt,
                    (&mut clip, &mut fade, &mut fade_origin, &mut rounded),
                ));
            } else {
                (clip, fade, fade_origin, rounded) = (NO_CLIP, [0.0; 4], NO_CLIP, None);
            }
            pinh_clips.0 = NO_CLIP;
        }
        self.paint.drawn[i] = [screen_r[0] / s, screen_r[1] / s, (screen_r[2] - screen_r[0]) / s, (screen_r[3] - screen_r[1]) / s];
        if cover.is_none() {
            self.paint.set_drawn_scale(i, sc, self.tree.nodes.len());
        }
        let radii = p.radius.0.map(|v| v * sc * s);
        let mut unused_growth = None;
        let mixed_mask_fade = if !p.mask.is_none() {
            self.apply_node_mask_and_row_fade(
                i, &p, r, sc * s, -1.0, false, None, &mut unused_growth,
                (&mut clip, &mut fade, &mut fade_origin),
            )
        } else {
            None
        };
        let scale_ratio = mode.ratio().unwrap_or(1.0);
        let target_s = s * scale_ratio;
        let stroke_user_sc = if screen_units.non_scaling_strokes && sc > 1e-6 * scale_ratio {
            1.0
        } else if scale_ratio == 1.0 {
            sc
        } else {
            sc / scale_ratio
        };
        let outline_margin = self
            .node_focus_ring(i, pass.default_ring)
            .or(n.vis.outline)
            .filter(|ol| ol.width > 0.0)
            .map_or(0.0, |ol| {
                let ow = pixel_snap::line_width(ol.width * target_s) * stroke_user_sc;
                let g = (pixel_snap::line_width(ol.offset * target_s) * stroke_user_sc + ow).max(0.0);
                let slant = n.vis.slant;
                if slant != 0.0 && h > 0.0 {
                    let t = slant.clamp(-(w / h), w / h);
                    (g * ((1.0 + t * t).sqrt() + t.abs())).max(g)
                } else {
                    g
                }
            });
        let m = filter_margin + outline_margin + 2.0;
        let vis_r = if mode.is_live() { screen_r } else { paint_content::clip::expand_text_line_layout_x(n, self.tree.tables.node_inset(n), screen_r, sc, s) };
        let visible = match node_turn {
            None => clip[2] > clip[0] && clip[3] > clip[1] && target.visible(vis_r, clip, m),
            Some(t) => !t.is_singular()
                && overlaps(r, intersect(pinh_clips.0, clip), m)
                && target.visible(screen_r, t.outer_clip, m),
        };
        self.paint.seen.set(i, visible);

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
            i, s, now: pass.now, p: &p, pinh: &pinh, pinh_clips, pcold: &pcold, r, r_exact, radii, w, h, sc,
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
        let caret = if painted && pass.emit_caret {
            let n = &self.tree.nodes[i];
            n.input
                .as_ref()
                .filter(|inp| inp.edit.focused && self.can_focus(i) && !self.node_disabled(i))
                .and_then(|_| input_caret(n, self.tree.tables.node_inset(n), r, sc, s, false, &mut self.edit.input_scroll).map(|(c, _)| c))
        } else {
            None
        };
        let (faded_slot, text_start) = if painted {
            self.paint_node_box(primitives::NodePaint {
                i, s, now: pass.now, pinh: &pinh, pinh_clip: pinh_clips.0, pcold: &pcold, r, r_exact, raw_edges,
                shape: (can_snap, [rect_pt[0], rect_pt[1]], shape_size),
                radii, w, h, sc, scale_ratio: mode.ratio().unwrap_or(1.0), baked_stroke_scale: 1.0,
                o: o * hairline_alpha,
                base_own: 1.0, hairline_alpha, effective_opacity, base_opacity,
                draw: p.draw,
                m, clip, hit_clip, fade, fade_origin, rounded, vp, pressed, press_to, loop_value, blur_hole,
                effect_emitted, cover, scale_motion, scale_lands_at_one: false,
                snap_rest: None,
                next, default_ring: pass.default_ring, primitive_start, mark, isolate, in_cache, skip_paint, in_open_layer: true,
                loop_vis: false,
                gliding: false,
                pos_gliding: false,
                unscaled,
                un_snapped_offset: self.tree.nodes[i].vis.offset != [0.0; 2] && !(unscaled && self.tree.nodes[i].vis.cold.get().is_some_and(|c| c.no_offset_snap)),
                turn_index,
                direct_shape_turn: None,
                caret,
                video_clock: pass.video_clock,
                sel_ranges: &pass.sel_ranges,
                mark_ranges: &pass.mark_ranges,
                video_signature: &mut pass.video_signature,
                glyph_count: &mut pass.glyph_count,
            })
        } else {
            (None, None)
        };

        let eff_brightness = self.node_eff_brightness(i, pcold.brightness);
        if (eff_brightness - 1.0).abs() > 1e-6 {
            blend::apply_instances_brightness(&mut self.instances[first_instance..], eff_brightness, self.paint.srgb_blend);
        }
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
        if let Some(matrix) = eff_color_matrix {
            blend::apply_instances_color_matrix(&mut self.instances[first_instance..], matrix, self.paint.srgb_blend);
        }
        if first_instance < self.instances.len() && fade.map(f32::to_bits) != [0u32; 4] {
            let packed_fade = crate::render::pack_fade(fade, fade_origin, clip);
            for instance in &mut self.instances[first_instance..] {
                instance.fade = if instance.clip == clip {
                    packed_fade
                } else {
                    crate::render::pack_fade(fade, fade_origin, instance.clip)
                };
            }
        }
        if let Some(ts) = text_start
            && self.tree.nodes[i].input.is_none()
            && self.tree.nodes[i]
                .text()
                .is_some_and(|spec| spec.truncate_fade || spec.cold.live.is_some())
        {
            let text_clip = if self.tree.nodes[i].collapsing() && !self.tree.nodes[i].clips_both_axes() {
                intersect(clip, r)
            } else {
                clip
            };
            self.clip_text_instances(i, Some(ts), (r, r_exact), sc, text_clip, fade, fade_origin);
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
        if pass.track_marks {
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
            let allow_layer = !skip_paint && effective_opacity > 0.001 && o > 0.001;
            let allow_sfb = allow_layer && !in_cache;
            self.apply_child_clip_fade(
                i, [r[0], r[1], w, h], axes, fade_axes.mask_fade(f), rs, sc * s, p.rect.edges()[3],
                false, allow_layer, allow_sfb, rounded,
                (&mut clip, &mut fade, &mut fade_origin), &mut pass.layers,
            );
        } else if n.collapsing() {
            clip = intersect(r, clip);
        }
        let mask = self.paint.row_mask.get(i).copied().unwrap_or(-1.0);
        if mask >= 0.0 {
            let mut next_clip = clip;
            next_clip[3] = next_clip[3].min(r[3]);
            let lift_top = self.paint.row_lifts.iter().any(|&(ri, _)| ri == i)
                .then(|| self.fold_lift_clip_top_px(i, r, sc * s));
            if let Some(top) = lift_top {
                next_clip[1] = next_clip[1].max(top);
            }
            let fea = [0.0, 0.0, 0.0, self.growth_feather(i)];
            let allow_layer = !skip_paint && effective_opacity > 0.001 && o > 0.001;
            let isolated = self.maybe_isolate_mixed_fade_layer(
                i, [r[0], r[1], w, h], allow_layer, next_clip, r, fea,
                (&mut clip, &mut fade, &mut fade_origin), &mut pass.layers,
            );
            clip = next_clip;
            if (isolated & (1u8 << 3)) != 0 {
                clip[3] = r[3];
            }
            inherit_fade(&mut fade, &mut fade_origin, clip, r, fea);
        }
        paint_content::clip::trim_round_mask(&mut clip, &mut rounded, false);

        let n = &self.tree.nodes[i];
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
                pinh.scale_tracked() && !has_cover && screen_fit == pose::ScreenFit::Scaled,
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
            outer = Some([pinh_clips.0, pcold.fade, pcold.fade_origin]);
        }
        let full_clip = intersect(hit_clip, clip);
        inherit_fade(&mut hit_fade, &mut hit_origin, full_clip, fade_origin, fade);
        if node_turn.is_some() {
            if self.paint.unturned_drawn.is_empty() {
                self.paint.unturned_drawn.resize(pass.n_nodes, ([0.0; 4], NO_CLIP));
            }
            self.paint.unturned_drawn[i] = (r.map(|v| v / s), full_clip);
        }
        (next_cold.first_fade, next_cold.fade, next_cold.fade_origin, next_cold.paint_fade, next_cold.paint_fade_origin) = (kids_fade, hit_fade, hit_origin, fade, fade_origin);
        (next_cold.rounded, next_cold.outer, next_cold.anchor, next_cold.anchor_to, next_cold.blur, next_cold.brightness, next_cold.color_matrix, next_cold.smart_invert_exempt) = (rounded, outer, anchor, anchor_to, blur, eff_brightness, eff_color_matrix, smart_invert_exempt);
        (next_cold.cover, next_cold.pressed, next_cold.press_to, next_cold.snap_parent, next_cold.screen_units) = (cover_offset, pressed, press_to, None, screen_units);
        let clip_id = self.paint.store_inh_clips(if is_sub_root { inh::CLIP_DEFAULT } else { parent_clip_id }, full_clip, clip, &mut next_cold);
        let cold_idx = self.paint.store_inh_cold(if is_sub_root { 0 } else { parent_cold }, next_cold);
        self.paint.inh_scratch[i] = Inh {
            opacity: effective_opacity,
            paint_opacity: o,
            hit_opacity: pinh.hit_opacity * kids_fade,
            scale,
            dx,
            dy,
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
            clip_id,
        };
        Ok(())
    }
}
