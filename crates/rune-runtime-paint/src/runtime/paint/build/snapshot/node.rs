//! Per-node semantic command emission for [`Runtime::frame_snapshot`].
//!
//! Mirrors the colour resolution, border/outline rules, and painter order of
//! `paint/build/primitives.rs` and `paint/content/{mod,shape,icon}.rs` without pushing GPU
//! `Instance`s or rasterizing into the glyph / image atlases.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;
use super::super::*;

impl PaintBuildSnapshotNodeCoreExt for RuntimeCore {
    #[cold]
    #[inline(never)]
    fn snapshot_node_box(&mut self, node: primitives::NodePaint<'_>) -> [f32; 4] {
        let primitives::NodePaint {
            i, s, now, pinh, pinh_clip, pcold_buf, r, r_exact, raw_edges, shape: (snaps, _, shape_size),
            radii, w, h, sc, o, effective_opacity, base_opacity, m, clip, hit_clip, rounded,
            vp, pressed, press_to, loop_value, effect_emitted, cover, scale_motion,
            scale_lands_at_one, snap_rest, default_ring, turn_index, direct_shape_turn,
            caret, video_clock, sel_ranges, mark_ranges, video_signature, loop_vis, gliding,
            unscaled, un_snapped_offset, ..
        } = node;
        let inv_s = inv_scale(s);
        let srgb = self.paint.srgb_blend;
        let n = &self.tree.nodes[i];
        let o = (o * n.vis.paint_alpha).clamp(0.0, 1.0);
        let key_arc: Option<Arc<str>> = n.key.as_deref().map(Arc::from);
        let node_id = n.id;
        let has_area = w > 0.0 && h > 0.0;
        let continuous_already_warned = n.vis_flags.continuous_corners()
            && (radii.iter().any(|&v| v > 0.0)
                || ((n.vis.clip_corners.is_some() || n.vis.clip_radius.is_some())
                    && rounded.is_some_and(|(_, cr)| cr.iter().any(|&v| v != 0.0))));

        let wrapped_turn = direct_shape_turn.map(|(angle, pivot)| turn_matrix_pt(angle, pivot, inv_s));
        if let Some(mat) = wrapped_turn
            && let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut())
        {
            rec.push(PaintCommand::PushTransform(mat));
        }

        // System material diagnostic + fallback tracking (resolve fallback fill matching headless path).
        let has_material = self.tree.nodes[i].material.is_some();
        if has_material && effective_opacity * self.tree.nodes[i].vis.paint_alpha > 0.001 {
            self.paint.snapshot_warn("system_material", key_arc.as_deref());
            if cold::material_box_in_view(&self.paint, r, clip, hit_clip, vp, turn_index, false) {
                self.paint.material_fallbacks.push(node_id);
            }
        }

        let stuck_k = self.stuck_shadow_alpha(i);
        let focus_flat = self.tree.nodes[i].focus.flat_within && self.focus_within(i);
        let n = &self.tree.nodes[i];
        let stuck_shadows: &[crate::el::Shadow] = match &n.sticky {
            Some(st) if stuck_k > 0.0 => &st.shadows,
            _ => &[],
        };
        let hov_v = if !focus_flat
            && (n.vis.tracks_hover_paint() || self.scene.store().is_animating(node_id, P_HOVER_C))
        {
            self.scene.get(node_id, P_HOVER).unwrap_or(0.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let prs_v = if n.vis.tracks_press() || self.scene.store().is_animating(node_id, P_PRESS_C) {
            self.scene.get(node_id, P_PRESS).unwrap_or(0.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let (group_fill, group_border, group_radius, hover_radius) =
            n.vis.cold.get().map_or((None, None, None, None), |c| {
                (c.group_fill, c.group_border, c.group_radius, c.hover_radius)
            });
        let grp_v = if group_fill.is_some() || group_border.is_some() || group_radius.is_some() {
            group_paint_lit(&self.scene, self.kbd.focus.keyboard(), self.kbd.focus.path(), n, self.paint.inh_mod_of(pinh).group)
        } else {
            0.0
        };
        let radii = paint_tracks::resolve_radius(
            radii,
            (group_radius, grp_v),
            (if focus_flat { None } else { hover_radius }, hov_v),
            sc * s,
        );
        let shape = rounded_box_pt([r[0], r[1], w, h], radii, inv_s);
        let resolve_fill = |rest| {
            paint_tracks::replace_color(
                rest,
                (group_fill, grp_v),
                (if focus_flat { None } else { n.vis.hover_fill }, hov_v),
                (n.vis.press_fill, prs_v),
            )
        };
        let rest_fill = match n.material {
            Some(_) => self.color(
                node_id,
                P_FILL,
                crate::system_material::fallback_fill(n.vis.fill, self.env.system_dark),
            ),
            None => self.color(node_id, P_FILL, n.vis.fill),
        };
        let (resolved_fill, fill_replace_w) = resolve_fill(rest_fill);

        // Shadows (outer & inset) -> single `"shadow"` diagnostic per element when any is visible.
        let n_own_shadows = n.vis.shadows.len();
        let has_visible_shadow = n.vis.shadows.iter().chain(stuck_shadows).enumerate().any(|(k, sh)| {
            if focus_flat && k < n_own_shadows {
                return false;
            }
            let mut c = if k >= n_own_shadows {
                sh.color.alpha(sh.color.a * stuck_k)
            } else if k < P_SHADOWS.len() {
                self.color(node_id, P_SHADOWS[k], sh.color)
            } else {
                sh.color
            };
            if k < n_own_shadows {
                let la = self.shadow_loop_alpha(node_id, k);
                if la != 1.0 {
                    c = c.alpha(c.a * la);
                }
            }
            c.a > 0.0
        }) || (!focus_flat && self.motion.retreating_shadows_of(node_id).iter().any(|rs| {
            self.color(node_id, P_SHADOWS[rs.slot as usize], rs.shadow.color).a > 0.0
        }));
        let slant = self.tree.nodes[i].vis.slant;
        if let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
            if has_visible_shadow {
                rec.warn("shadow", key_arc.as_deref());
            }
            if slant != 0.0 {
                rec.warn("slant", key_arc.as_deref());
            }
        }

        // Interaction / focus overlays over fill.
        let mut overlay = [0.0f32; 4];
        if let Some(c) = self.tree.nodes[i].focus.highlight && self.highlight_visible(i) {
            overlay = over(premul(c, 1.0, srgb), overlay);
        }
        if let Some(c) = self.tree.nodes[i].focus.fill && self.focus_ring_visible(i) {
            overlay = over(premul(c, 1.0, srgb), overlay);
        }
        let n = &self.tree.nodes[i];
        if !focus_flat
            && (n.vis.hover().a > 0.0 || self.scene.store().is_animating(node_id, P_HOVER_C))
            && hov_v > 0.0
        {
            overlay = over(premul(self.color(node_id, P_HOVER_C, n.vis.hover()), hov_v, srgb), overlay);
        }
        if (n.vis.press().a > 0.0 || self.scene.store().is_animating(node_id, P_PRESS_C)) && prs_v > 0.0 {
            overlay = over(premul(self.color(node_id, P_PRESS_C, n.vis.press()), prs_v, srgb), overlay);
        }

        let has_grad = n.vis.gradient.is_some();
        let has_radial = n.vis.radial.is_some();
        let has_surface = n.vis.has_surface();
        let layered = has_grad || has_radial || has_surface;

        if layered {
            let base_c = scale_color_alpha(resolved_fill, o);
            if has_area && base_c.a > 0.0005
                && let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut())
            {
                rec.push(PaintCommand::fill(rune_runtime::runtime::paint::build::snapshot::types::PaintFillFields {
                    element_index: Some(i),
                    key: key_arc.clone(),
                    role: "surface",
                    shape,
                    color: base_c,
                    text_line_index: None,
                    text_bytes: None,
                    decoration_style: None,
                    composition_target: false,
                }));
            }
            let grad_keep = (1.0 - fill_replace_w).clamp(0.0, 1.0);
            if has_area && has_grad && grad_keep > 0.0005 {
                let g = self.tree.nodes[i].vis.gradient.as_deref().copied().unwrap_or_default();
                let top_a = self.color(node_id, P_GRADIENT[0], g[0]).a * o * grad_keep;
                let bot_a = self.color(node_id, P_GRADIENT[1], g[1]).a * o * grad_keep;
                if top_a > 0.0005 || bot_a > 0.0005 {
                    self.paint.snapshot_warn("gradient", key_arc.as_deref());
                }
            }
            if has_area && grad_keep > 0.0005 && let Some(rg) = &self.tree.nodes[i].vis.radial {
                let feat = match rg.geometry {
                    crate::el::GradientGeometry::Radial { .. } => "radial_gradient",
                    crate::el::GradientGeometry::Linear { .. } => "linear_gradient",
                    crate::el::GradientGeometry::Conic { .. } => "conic_gradient",
                };
                self.paint.snapshot_warn(feat, key_arc.as_deref());
            }
            #[cfg(feature = "media")]
            if self.tree.nodes[i].vis.has_surface() {
                crate::runtime::paint::hooks::snapshot_surface_leaf(
                    self,
                    i,
                    (w, h, now),
                    key_arc.as_deref(),
                    video_clock,
                    video_signature,
                );
            }
            #[cfg(not(feature = "media"))]
            let _ = (now, video_clock, video_signature);
            let ov = overlay.map(|c| c * o);
            if has_area && ov[3] > 0.0005
                && let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut())
            {
                rec.push(PaintCommand::fill(rune_runtime::runtime::paint::build::snapshot::types::PaintFillFields {
                    element_index: Some(i),
                    key: key_arc.clone(),
                    role: "surface",
                    shape,
                    color: unpremul_to_color(ov, srgb),
                    text_line_index: None,
                    text_bytes: None,
                    decoration_style: None,
                    composition_target: false,
                }));
            }
        } else if has_area {
            let final_fill = if overlay[3] <= 0.0 {
                scale_color_alpha(resolved_fill, o)
            } else {
                let base_pre = premul(resolved_fill, 1.0, srgb);
                unpremul_to_color(over(overlay, base_pre).map(|c| c * o), srgb)
            };
            if final_fill.a > 0.0005
                && let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut())
            {
                rec.push(PaintCommand::fill(rune_runtime::runtime::paint::build::snapshot::types::PaintFillFields {
                    element_index: Some(i),
                    key: key_arc.clone(),
                    role: "surface",
                    shape,
                    color: final_fill,
                    text_line_index: None,
                    text_bytes: None,
                    decoration_style: None,
                    composition_target: false,
                }));
            }
        }

        // Border (per-side widths `[top, right, bottom, left]`, single resolved colour, optional dash).
        let stroke_user_sc = if self.tree.nodes[i].vis.resolve_screen_units(pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh)).screen_units).non_scaling_strokes && sc > 1e-6 {
            1.0
        } else {
            sc
        };
        let bw_px = pixel_snap::line_width(self.tree.nodes[i].vis.border_width() * s) * stroke_user_sc;
        let focus_border = self.tree.nodes[i].focus.border.filter(|_| self.focus_ring_visible(i));
        let n = &self.tree.nodes[i];
        let resolve_border = |rest| {
            paint_tracks::replace_color(
                rest,
                (group_border, grp_v),
                (if focus_flat { None } else { n.vis.hover_border }, hov_v),
                (n.vis.press_border, prs_v),
            )
        };
        let (resolved_border, border_replace_w) = if let Some(fb) = focus_border {
            (fb, 1.0)
        } else if bw_px > 0.0 {
            resolve_border(self.color(node_id, P_BORDER, n.vis.border()))
        } else {
            (Color::TRANSPARENT, 0.0)
        };
        let store = self.scene.store();
        let springing = store.has(node_id, P_BORDER_BOTTOM)
            && (store.is_animating(node_id, P_BORDER_BOTTOM) || store.is_animating(node_id, P_BORDER));
        let mut border_bot_a = 0.0f32;
        let has_border_grad = bw_px > 0.0
            && focus_border.is_none()
            && (n.vis.border_bottom.is_some() || springing)
            && {
                let rest_bot = self.color(
                    node_id,
                    P_BORDER_BOTTOM,
                    n.vis.border_bottom.unwrap_or(n.vis.border()),
                );
                let bot = resolve_border(rest_bot).0;
                border_bot_a = bot.a * o;
                (n.vis.border_bottom.is_some() && border_replace_w < 1.0) || bot != resolved_border
            };
        let sides_px = n
            .vis
            .border_sides
            .filter(|_| bw_px > 0.0)
            .map(|ws| ws.map(|v| pixel_snap::line_width(v * s) * stroke_user_sc));
        let padding_px = sides_px.unwrap_or([bw_px; 4]);
        let border_dash = n.vis.border_dash.map(|[d, g]| [d * stroke_user_sc, g * stroke_user_sc]);
        let border_c = scale_color_alpha(resolved_border, o);
        let has_border_linear = bw_px > 0.0 && focus_border.is_none() && border_replace_w < 1.0 && n.vis.border_dash.is_none() && n.vis.border_linear.is_some();
        if has_border_linear {
            border_bot_a = border_bot_a.max(n.vis.border_linear.as_deref().map_or(0.0, |rg| rg.stops.iter().fold(0.0f32, |m, &(_, c)| m.max(c.a))) * o);
        }
        let border_visible = has_area && bw_px > 0.0 && border_c.a > 0.0005;
        let border_inset = if has_area && bw_px > 0.0 && border_c.a.max(border_bot_a) > 0.0005 {
            padding_px
        } else {
            [0.0; 4]
        };
        if let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
            if (has_border_grad || has_border_linear) && has_area {
                rec.warn("border_gradient", key_arc.as_deref());
            }
            if border_visible {
                rec.push(PaintCommand::border(rune_runtime::runtime::paint::build::snapshot::types::PaintBorderFields {
                    element_index: Some(i),
                    shape,
                    widths: padding_px.map(|v| v * inv_s),
                    color: border_c,
                    dash: border_dash,
                }));
            }
            if !effect_emitted && self.tree.nodes[i].vis.effect.is_some() {
                rec.warn("effect", key_arc.as_deref());
            }
        }

        // Outline / keyboard focus ring.
        let focus_ring = self.node_focus_ring(i, default_ring);
        if let Some(ol) = focus_ring.or(self.tree.nodes[i].vis.outline) {
            let c = if focus_ring.is_some() {
                ol.color
            } else {
                self.color(node_id, P_OUTLINE, ol.color)
            };
            let oc = scale_color_alpha(c, o);
            if oc.a > 0.0 && ol.width > 0.0 {
                let mut ol_shape = shape;
                if focus_ring.is_some()
                    && let Some(rr) = self.tree.nodes[i].focus.ring_radius
                {
                    ol_shape.radii = [rr.max(0.0) * sc; 4];
                }
                if let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
                    rec.push(PaintCommand::outline(rune_runtime::runtime::paint::build::snapshot::types::PaintOutlineFields {
                        element_index: Some(i),
                        shape: ol_shape,
                        width: ol.width * sc,
                        offset: ol.offset * sc,
                        color: oc,
                    }));
                }
            }
        }

        // Leaf content (same order as `paint_content`).
        let content_clip = if self.tree.nodes[i].collapsing() && !self.tree.nodes[i].clips_both_axes() {
            intersect(clip, r)
        } else {
            clip
        };
        let turned = turn_index != 0;
        let shown = if !turned {
            [content_clip[1].max(vp[1] - m), content_clip[3].min(vp[3] + m)]
        } else {
            [content_clip[1], content_clip[3]]
        };
        let shown_x = if !turned {
            [content_clip[0].max(vp[0] - m), content_clip[2].min(vp[2] + m)]
        } else {
            [content_clip[0], content_clip[2]]
        };

        if self.tree.nodes[i].vis.grid.is_some() {
            let grid_s = if sc == 1.0 { s } else { s * sc };
            self.snapshot_grid(i, &key_arc, grid_s, inv_s, r, r_exact, content_clip, o);
        }

        let (pc_rigid_err, pc_phase, pc_phase_err, pc_still_0, pc_contain, pc_steady, pc_corr, pc_gliding) = {
            let pc = pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh));
            (pc.scroll_rigid_err, pc.snap_phase, pc.snap_phase_err, pc.still.0, pc.snap_contain, pc.snap_steady, pc.rigid_corr, pc.rigid_gliding)
        };
        let rigid = [
            pixel_snap::quantize_px(pinh.rigid[0] * s),
            scroll_pose::quantize_rigid_y(pinh.rigid[1], pc_rigid_err, pc_phase, pc_phase_err, s),
        ];
        let snap_disabled = pinh.snap_off() || self.tree.nodes[i].vis_flags.no_pixel_snap();
        let moving_to_one = scale_motion == ScaleMotion::Moving
            && scale_lands_at_one
            && (pc_still_0 - 1.0).abs() <= 1e-5;
        let contain_px = pc_contain.map(|v| v * s);
        let contain_shift = [
            (contain_px[0] + 0.5).floor() - contain_px[0],
            (contain_px[1] + 0.5).floor() - contain_px[1],
        ];
        let steady = pc_steady.map(|v| pixel_snap::quantize_px(v * s));
        let exact_off = if pinh.snap_shifted() || un_snapped_offset {
            [0.0; 2]
        } else if let Some(sr) = snap_rest.filter(|_| unscaled) {
            let eo = sr.exact_off(steady);
            [eo[0] + contain_shift[0], eo[1] + contain_shift[1]]
        } else if snaps && !snap_disabled && moving_to_one {
            let eff_shift = pixel_snap::rigid_shift_px(rigid, pc_corr, pc_gliding);
            let rigid_shift: [f32; 2] = core::array::from_fn(|a| {
                let (rg, st) = (rigid[a], steady[a]);
                (eff_shift[a] - rg) - ((st + 0.5).floor() - st) + contain_shift[a]
            });
            core::array::from_fn(|a| {
                let q = pixel_snap::quantize_px(r_exact[a] - rigid[a]) + rigid[a];
                q - r[a] + rigid_shift[a]
            })
        } else {
            contain_shift
        };

        self.fill_visible_by_line(
            i, r, exact_off, sc, cover, scale_motion, pc_still_0, moving_to_one, gliding, shown,
        );

        let group = group_lit(&self.scene, &self.tree.nodes[i], self.paint.inh_mod_of(pinh).group);

        // Vector Shape -> diagnostic.
        if self.tree.nodes[i]
            .vis
            .resolve_shape(shape_size, s, self.paint.passive_shape_mode)
            .is_some()
        {
            self.paint.snapshot_warn("shape", key_arc.as_deref());
        }

        // Pixels image (resolved directly without populating `ImageAtlas`).
        if has_area && let Some(pixels) = self.tree.nodes[i].vis.pixels.clone() {
            self.snapshot_pixels(i, &pixels, r, r_exact, [w, h], sc, snaps, cover.is_some(), o, s, key_arc.as_deref());
        }

        // Icon / positioned text / rich text.
        let text_color = self.tree.nodes[i]
            .vis
            .icon
            .as_ref()
            .map(|(_, c)| *c)
            .or_else(|| self.tree.nodes[i].text().map(|sp| sp.color))
            .map(|c| self.color(node_id, P_TEXT, c));

        if let (Some((ic, _)), Some(tc)) = (self.tree.nodes[i].vis.icon.clone(), text_color) {
            self.snapshot_leaf_icon(
                i, &ic, r, r_exact, [raw_edges[2] - raw_edges[0], raw_edges[3] - raw_edges[1]],
                sc, o, snaps, cover.is_some(), scale_motion, group, tc, pressed, press_to, loop_value, s,
            );
        } else if self.tree.nodes[i].text_spec().is_some_and(|t| t.positioned().is_some()) {
            self.paint.snapshot_warn("positioned_text", key_arc.as_deref());
        } else if self.tree.nodes[i].text().is_some() && self.tree.nodes[i].text_layout().is_some()
            && let Some(tc) = text_color
        {
            let link_fx = self.link_fx(i);
            let leaf_box = text::SnapshotTextArgs {
                i,
                key: key_arc.clone(),
                r,
                r_exact,
                exact_off,
                sc,
                o,
                clip: content_clip,
                group,
                text_color: tc,
                pressed,
                press_to,
                cover,
                scale_motion,
                rest: pc_still_0,
                moving_to_one,
                gliding,
                caret,
                shown,
                shown_x,
            };
            self.snapshot_leaf_text(leaf_box, &link_fx, sel_ranges, mark_ranges);
        }

        if self.tree.nodes[i].vis.cold.get().is_some_and(|c| c.dot_cycle.is_some()) {
            self.snapshot_dot_cycle(
                i, r, [w, h], o, base_opacity, loop_vis, clip, content_clip, inv_s, &key_arc,
                continuous_already_warned,
            );
        }

        if self.tree.nodes[i].vis.cold.get().is_some_and(|c| c.web_image.is_some()) {
            self.record_web_image(
                i, r, radii, border_inset, effective_opacity, pinh_clip, content_clip, turn_index,
            );
            self.paint.snapshot_warn("web_image", key_arc.as_deref());
        }

        if wrapped_turn.is_some()
            && let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut())
        {
            rec.pop_one();
        }
        border_inset
    }

    #[allow(clippy::too_many_arguments)]
    fn snapshot_pixels(
        &mut self,
        i: usize,
        pixels: &crate::pixels::Pixels,
        r: [f32; 4],
        r_exact: [f32; 4],
        size: [f32; 2],
        sc: f32,
        snaps: bool,
        has_cover: bool,
        o: f32,
        s: f32,
        key: Option<&str>,
    ) {
        if !self.paint.is_masked_snapshot_pass() {
            let (pid, pgen) = pixels.signature();
            self.paint.fast.or_insert().headless_pixels.push((i, pid, pgen));
        }
        let inv_s = inv_scale(s);
        let n = &self.tree.nodes[i];
        let has_wrap = n.vis.pixels_wrap.is_some();
        let pixels_tint = n.vis.pixels_tint;
        let (rect_px, crop) = if has_wrap {
            ([r[0], r[1], size[0], size[1]], [0.0, 0.0, 1.0, 1.0])
        } else {
            let snap_u = if snaps && !has_cover {
                (1.0 - (sc - 1.0).abs() * 32.0).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let exact_size = [(r_exact[2] - r_exact[0]).max(0.0), (r_exact[3] - r_exact[1]).max(0.0)];
            let (rect, crop) = crate::pixels::fit_in_exact(
                n.vis.pixels_fit,
                n.vis.surface_place,
                [r[0], r[1], size[0], size[1]],
                exact_size,
                pixels.size(),
                snap_u,
            );
            if crop[2] <= crop[0] || crop[3] <= crop[1] {
                return;
            }
            (rect, crop)
        };
        if rect_px[2] <= 0.0 || rect_px[3] <= 0.0 {
            return;
        }
        let Some((size_px, rgba8)) = pixels_to_rgba_arc(pixels) else { return };
        let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) else { return };
        if has_wrap {
            rec.warn("pixels_wrap", key);
        }
        let (tint, wrap_alpha) = match pixels_tint {
            Some(t) => (Some(scale_color_alpha(t, o)), false),
            None => (None, o < 0.9999),
        };
        if wrap_alpha {
            rec.push(PaintCommand::PushOpacityGroup(o));
        }
        rec.push(PaintCommand::image(rune_runtime::runtime::paint::build::snapshot::types::PaintImageFields {
            element_index: Some(i),
            rect: xywh_pt(rect_px, inv_s),
            size_px,
            rgba8,
            crop,
            tint,
        }));
        if wrap_alpha {
            rec.push(PaintCommand::Pop);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn snapshot_leaf_icon(
        &mut self,
        i: usize,
        ic: &crate::text::IconSource,
        r: [f32; 4],
        r_exact: [f32; 4],
        raw_size: [f32; 2],
        sc: f32,
        o: f32,
        snaps: bool,
        has_cover: bool,
        scale_motion: ScaleMotion,
        group: f32,
        text_color: Color,
        pressed: f32,
        press_to: Option<Color>,
        loop_value: Option<f32>,
        s: f32,
    ) {
        let inv_s = inv_scale(s);
        let (w, h) = ((r[2] - r[0]).max(0.0), (r[3] - r[1]).max(0.0));
        let (w_exact, h_exact) = ((r_exact[2] - r_exact[0]).max(0.0), (r_exact[3] - r_exact[1]).max(0.0));
        let n = &self.tree.nodes[i];
        let node_id = n.id;
        let color = paint_tracks::press_tint(paint_tracks::group_tint(n, text_color, group), press_to, pressed);
        let has_rot_loop = matches!(
            n.looping.as_ref().map(|l| l.kind),
            Some(rune_motion::LoopKind::Rotation | rune_motion::LoopKind::RotationPaced { .. })
        );
        let looped = if has_rot_loop { loop_value.unwrap_or(0.0) } else { 0.0 };
        let base_turn = if self.scene.store().has(node_id, P_ICON_TURN) {
            self.scene.get(node_id, P_ICON_TURN).unwrap_or(n.vis.icon_turn)
        } else {
            n.vis.icon_turn
        };
        let rotation = looped + base_turn;
        let mirror = matches!((n.flow(), n.vis.mirror_rtl), (crate::el::Flow::Rtl, true));
        let icon_one_color = n.vis.icon_one_color;
        if !has_cover && scale_motion == ScaleMotion::Live {
            self.paint.scale_frame = Some(AnotherFrame);
        }
        let exact_side = w_exact.min(h_exact);
        let raw_side = raw_size[0].min(raw_size[1]).max(0.0) * s;
        let snap_u = if snaps && !has_cover && (raw_side - raw_side.round()).abs() < 1.0 / 512.0 {
            (1.0 - (sc - 1.0).abs() * 32.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let drawn = exact_side + (w.min(h) - exact_side) * snap_u;
        if drawn <= 1e-4 {
            return;
        }
        let pos = [(r[0] + r[2] - drawn) * 0.5, (r[1] + r[3] - drawn) * 0.5];
        let rect = xywh_pt([pos[0], pos[1], drawn, drawn], inv_s);
        let kind = crate::runtime::hooks::icon_kind_source(&mut self.text, ic);
        if !self.paint.is_masked_snapshot_pass() && kind == crate::text::IconKind::AnimatedMono {
            self.observe_headless_animated_icon(i, ic, o, color);
        }
        let (tint, wrap_alpha) = if kind == crate::text::IconKind::Color && !icon_one_color {
            let a = (color.a * o).clamp(0.0, 1.0);
            (None, a < 0.9999)
        } else {
            (Some(scale_color_alpha(color, o)), false)
        };
        let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) else { return };
        if wrap_alpha {
            rec.push(PaintCommand::PushOpacityGroup((color.a * o).clamp(0.0, 1.0)));
        }
        if mirror {
            let cx = rect[0] + rect[2] * 0.5;
            rec.push(PaintCommand::PushTransform([-1.0, 0.0, 0.0, 1.0, 2.0 * cx, 0.0]));
        }
        // `PushTransform(MirrorX)` wraps the icon outside its local rotation: since
        // `MirrorX * R(-turn) == R(turn) * MirrorX`, negate `rotation` when mirrored so
        // snapshot consumers match GPU `paint_leaf_icon` (which mirrors first via
        // `Facing::Mirrored` and rotates second by `turn`).
        let rotation = if mirror && rotation != 0.0 { -rotation } else { rotation };
        rec.push(PaintCommand::icon(rune_runtime::runtime::paint::build::snapshot::types::PaintIconFields {
            element_index: Some(i),
            rect,
            name: ic.name_cow(),
            svg: ic.body_cow(),
            view_box: icon_source_view_box(ic),
            tint,
            rotation,
        }));
        if mirror {
            rec.push(PaintCommand::Pop);
        }
        if wrap_alpha {
            rec.push(PaintCommand::Pop);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn snapshot_dot_cycle(
        &mut self,
        i: usize,
        r: [f32; 4],
        size: [f32; 2],
        o: f32,
        base_opacity: f32,
        loop_vis: bool,
        clip: [f32; 4],
        content_clip: [f32; 4],
        inv_s: f32,
        key: &Option<Arc<str>>,
        continuous_already_warned: bool,
    ) {
        let Some(spec) = self.tree.nodes[i]
            .vis
            .cold
            .get()
            .and_then(|c| c.dot_cycle.as_deref())
            .copied()
        else {
            return;
        };
        let (w, h) = (size[0], size[1]);
        if !(spec.view.is_finite()
            && spec.view > 0.0
            && w > 0.0
            && h > 0.0
            && spec.color.a.is_finite()
            && spec.color.a > 0.0)
        {
            return;
        }
        let n = &self.tree.nodes[i];
        let (node_id, continuous, mirror_x) = (
            n.id,
            n.vis_flags.continuous_corners(),
            n.flow() == crate::el::Flow::Rtl,
        );
        let node_time_scale = self.scene.store().node_time_scale(node_id);
        let held = spec.held(self.reduced_motion);
        let wakes = !held
            && loop_vis
            && base_opacity >= 1.0 / 255.0
            && spec.has_animated_dots();
        if !self.paint.is_masked_snapshot_pass() {
            self.arm_dot_cycle_wake(&spec, wakes, node_time_scale, None);
        }
        if content_clip[2] <= content_clip[0] || content_clip[3] <= content_clip[1] {
            return;
        }
        let (ux, uy) = (w / spec.view, h / spec.view);
        let ur = ux.min(uy);
        let sampled_clock = spec.sample_clock(self.clock);
        let needs_content_clip = content_clip != clip
            && is_finite_clip(content_clip)
            && spec.dots.iter().any(|dot| {
                dot.x.is_finite()
                    && dot.y.is_finite()
                    && dot.size.is_finite()
                    && dot.size > 0.0
                    && (dot.x < 0.0
                        || dot.y < 0.0
                        || dot.x + dot.size > spec.view
                        || dot.y + dot.size > spec.view)
            });
        let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) else { return };
        if needs_content_clip {
            rec.push(PaintCommand::PushClip(RoundedBox {
                rect: clip_edges_to_xywh_pt(content_clip, rec.node_open_bounds_px, inv_s),
                radii: [0.0; 4],
            }));
        }
        let mut any_rounded_dot = false;
        for dot in spec.dots {
            if !(dot.x.is_finite() && dot.y.is_finite() && dot.size.is_finite()) {
                continue;
            }
            let (dw, dh) = (dot.size * ux, dot.size * uy);
            if !(dw > 0.0 && dh > 0.0) {
                continue;
            }
            let dot_o = o * paint_keep::cycle::dot_cycle::sample_dot_opacity(dot, sampled_clock, held);
            let color = scale_color_alpha(spec.color, dot_o);
            if color.a <= 0.0005 {
                continue;
            }
            let dx = if mirror_x {
                (spec.view - dot.x - dot.size) * ux
            } else {
                dot.x * ux
            };
            let dy = dot.y * uy;
            let rad = if dot.radius.is_finite() { (dot.radius * ur).max(0.0) } else { 0.0 };
            let shape = rounded_box_pt([r[0] + dx, r[1] + dy, dw, dh], [rad; 4], inv_s);
            if shape.radii[0] > 0.0 {
                any_rounded_dot = true;
            }
            rec.push(PaintCommand::fill(rune_runtime::runtime::paint::build::snapshot::types::PaintFillFields {
                element_index: Some(i),
                key: key.clone(),
                role: "dot_cycle",
                shape,
                color,
                text_line_index: None,
                text_bytes: None,
                decoration_style: None,
                composition_target: false,
            }));
        }
        if needs_content_clip {
            rec.pop_one();
        }
        if continuous && !continuous_already_warned && any_rounded_dot {
            rec.warn("continuous_corners", key.as_deref());
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildSnapshotNodeCoreExt {
    fn snapshot_node_box(&mut self, node: primitives::NodePaint<'_>) -> [f32; 4];
    fn snapshot_pixels(&mut self, i: usize, pixels: &crate::pixels::Pixels, r: [f32; 4], r_exact: [f32; 4], size: [f32; 2], sc: f32, snaps: bool, has_cover: bool, o: f32, s: f32, key: Option<&str>);
    fn snapshot_leaf_icon(&mut self, i: usize, ic: &crate::text::IconSource, r: [f32; 4], r_exact: [f32; 4], raw_size: [f32; 2], sc: f32, o: f32, snaps: bool, has_cover: bool, scale_motion: ScaleMotion, group: f32, text_color: Color, pressed: f32, press_to: Option<Color>, loop_value: Option<f32>, s: f32);
    fn snapshot_dot_cycle(&mut self, i: usize, r: [f32; 4], size: [f32; 2], o: f32, base_opacity: f32, loop_vis: bool, clip: [f32; 4], content_clip: [f32; 4], inv_s: f32, key: &Option<Arc<str>>, continuous_already_warned: bool);
}
