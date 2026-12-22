//! Per-node semantic command emission for [`Runtime::frame_snapshot`].
//!
//! Mirrors the colour resolution, border/outline rules, and painter order of
//! `paint/build/primitives.rs` and `paint/content/{mod,shape,icon}.rs` without pushing GPU
//! `Instance`s or rasterizing into the glyph / image atlases.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;
use super::super::*;

mod cold;

impl PaintBuildSnapshotNodeCoreExt for RuntimeCore {
    #[cold]
    #[inline(never)]
    fn snapshot_node_box(&mut self, node: primitives::NodePaint<'_>) -> [f32; 4] {
        let sel = node.sel_ranges;
        self.snapshot_node_box_inner(node, crate::runtime::paint::content::SelRanges::Unsorted(sel))
    }

    #[cold]
    #[inline(never)]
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
        let n = self.tree.node(i);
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

    #[cold]
    #[inline(never)]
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
        let n = self.tree.node(i);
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

    #[cold]
    #[inline(never)]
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
        let Some(spec) = self.tree.node(i)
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
        let n = self.tree.node(i);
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
            cold::push_fill(rec, i, key.clone(), "dot_cycle", shape, color);
        }
        if needs_content_clip {
            rec.pop_one();
        }
        if continuous && !continuous_already_warned && any_rounded_dot {
            rec.warn("continuous_corners", key.as_deref());
        }
    }
}

#[inline]
pub(crate) fn snapshot_node_box_with(
    core: &mut RuntimeCore,
    node: primitives::NodePaint<'_>,
    sel_ranges: crate::runtime::paint::content::SelRanges<'_>,
) -> [f32; 4] {
    debug_assert!(sel_ranges.same_slice(node.sel_ranges));
    core.snapshot_node_box_inner(node, sel_ranges)
}

trait SnapshotNodeBoxInner {
    fn snapshot_node_box_inner(&mut self, node: primitives::NodePaint<'_>, sel_ranges: crate::runtime::paint::content::SelRanges<'_>) -> [f32; 4];
}

impl SnapshotNodeBoxInner for RuntimeCore {
    #[cold]
    #[inline(never)]
    fn snapshot_node_box_inner(&mut self, node: primitives::NodePaint<'_>, sel_ranges: crate::runtime::paint::content::SelRanges<'_>) -> [f32; 4] {
        let primitives::NodePaint {
            i, s, pinh, pinh_clip, pcold_buf, r, r_exact, raw_edges, shape: (snaps, _, shape_size),
            radii, w, h, sc, o, effective_opacity, base_opacity, m, clip, hit_clip, rounded,
            vp, pressed, press_to, loop_value, effect_emitted, cover, scale_motion,
            scale_lands_at_one, snap_rest, default_ring, turn_index, direct_shape_turn,
            caret, sel_ranges: _, mark_ranges, loop_vis, gliding, unscaled, un_snapped_offset,
            #[cfg(feature = "media")] now,
            #[cfg(feature = "media")] video_clock,
            #[cfg(feature = "media")] video_signature,
            ..
        } = node;
        let inv_s = inv_scale(s);
        let srgb = self.paint.srgb_blend;
        let n = self.tree.node(i);
        let o = (o * n.vis.paint_alpha).clamp(0.0, 1.0);
        let key_arc: Option<Arc<str>> = n.key.as_deref().map(Arc::from);
        let node_id = n.id;
        let has_area = w > 0.0 && h > 0.0;
        let continuous_already_warned = n.vis_flags.continuous_corners()
            && (radii.iter().any(|&v| v > 0.0)
                || ((n.vis.clip_corners.is_some() || n.vis.clip_radius.is_some())
                    && rounded.is_some_and(|(_, cr)| cr.iter().any(|&v| v != 0.0))));

        let wrapped_turn = direct_shape_turn.is_some_and(|(angle, pivot)| cold::push_wrapped_turn(self, angle, pivot, inv_s));

        // System material diagnostic + fallback tracking (resolve fallback fill matching headless path).
        if self.tree.node(i).material.is_some() && effective_opacity * self.tree.node(i).vis.paint_alpha > 0.001 {
            cold::warn_system_material(self, (node_id, key_arc.as_deref()), r, (clip, hit_clip, vp), turn_index);
        }

        let stuck_k = self.stuck_shadow_alpha(i);
        let focus_flat = self.tree.node(i).focus.flat_within && self.focus_within(i);
        let n = self.tree.node(i);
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
        let has_visible_shadow = (!n.vis.shadows.is_empty() || stuck_k > 0.0 || (!focus_flat && self.motion.has_retreating_shadows(node_id)))
            && cold::has_visible_shadow(self, i, node_id, stuck_k, focus_flat);
        if (has_visible_shadow || n.vis.slant != 0.0)
            && let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut())
        {
            if has_visible_shadow { rec.warn("shadow", key_arc.as_deref()); }
            if self.tree.node(i).vis.slant != 0.0 { rec.warn("slant", key_arc.as_deref()); }
        }

        // Interaction / focus overlays over fill.
        let n = self.tree.node(i);
        let overlay = if n.focus.highlight.is_some() || n.focus.fill.is_some() || hov_v > 0.0 || prs_v > 0.0 {
            cold::resolve_overlay(self, i, node_id, (focus_flat, srgb), (hov_v, prs_v))
        } else {
            [0.0; 4]
        };
        let has_grad = n.vis.gradient.is_some();
        if has_grad || n.vis.radial.is_some() || n.vis.has_surface() {
            cold::emit_layered_surface(
                self,
                &cold::LayeredSurfaceArgs {
                    i, node_id, key: &key_arc, has_area, has_grad, shape, resolved_fill, fill_replace_w, overlay, o, srgb,
                    #[cfg(feature = "media")] dims: (w, h, now),
                    #[cfg(feature = "media")] video_clock,
                },
                #[cfg(feature = "media")] video_signature,
            );
        } else if has_area {
            let final_fill = if overlay[3] <= 0.0 {
                scale_color_alpha(resolved_fill, o)
            } else {
                unpremul_to_color(over(overlay, premul(resolved_fill, 1.0, srgb)).map(|c| c * o), srgb)
            };
            if final_fill.a > 0.0005
                && let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut())
            {
                cold::push_fill(rec, i, key_arc.clone(), "surface", shape, final_fill);
            }
        }

        // Border (per-side widths `[top, right, bottom, left]`, single resolved colour, optional dash).
        let stroke_user_sc = if self.tree.node(i).vis.resolve_screen_units(pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh)).screen_units).non_scaling_strokes && sc > 1e-6 {
            1.0
        } else {
            sc
        };
        let bw_px = pixel_snap::line_width(self.tree.node(i).vis.border_width() * s) * stroke_user_sc;
        let focus_border = self.tree.node(i).focus.border.filter(|_| self.focus_ring_visible(i));
        let n = self.tree.node(i);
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
        let has_border_linear = bw_px > 0.0 && focus_border.is_none() && border_replace_w < 1.0 && n.vis.border_dash.is_none() && n.vis.border_linear.is_some();
        let (has_border_grad, border_bot_a) = if bw_px > 0.0 && focus_border.is_none()
            && (n.vis.border_bottom.is_some() || has_border_linear || self.scene.store().has(node_id, P_BORDER_BOTTOM))
        {
            cold::resolve_border_gradient(
                self, i, (node_id, resolved_border), (o, border_replace_w, has_border_linear),
                ((group_border, grp_v), (if focus_flat { None } else { n.vis.hover_border }, hov_v), (n.vis.press_border, prs_v)),
            )
        } else {
            (false, 0.0)
        };
        let sides_px = n.vis.border_sides.filter(|_| bw_px > 0.0).map(|ws| ws.map(|v| pixel_snap::line_width(v * s) * stroke_user_sc));
        let padding_px = sides_px.unwrap_or([bw_px; 4]);
        let border_dash = n.vis.border_dash.map(|[d, g]| [d * stroke_user_sc, g * stroke_user_sc]);
        let border_c = scale_color_alpha(resolved_border, o);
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
            if !effect_emitted && self.tree.node(i).vis.effect.is_some() {
                rec.warn("effect", key_arc.as_deref());
            }
        }

        // Outline / keyboard focus ring.
        let focus_ring = self.node_focus_ring(i, default_ring);
        if let Some(ol) = focus_ring.or(self.tree.node(i).vis.outline) {
            cold::emit_outline(self, i, (node_id, ol, focus_ring.is_some()), shape, (sc, o));
        }

        // Leaf content (same order as `paint_content`).
        let content_clip = if self.tree.node(i).collapsing() && !self.tree.node(i).clips_both_axes() {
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

        if self.tree.node(i).vis.grid.is_some() {
            cold::emit_grid(self, i, &key_arc, (s, sc, inv_s, o), (r, r_exact, content_clip));
        }

        let (pc_rigid_err, pc_phase, pc_phase_err, pc_still_0, pc_contain, pc_steady, pc_corr, pc_gliding) = {
            let pc = pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh));
            (pc.scroll_rigid_err, pc.snap_phase, pc.snap_phase_err, pc.still.0, pc.snap_contain, pc.snap_steady, pc.rigid_corr, pc.rigid_gliding)
        };
        let rigid = [
            pixel_snap::quantize_px(pinh.rigid[0] * s),
            scroll_pose::quantize_rigid_y(pinh.rigid[1], pc_rigid_err, pc_phase, pc_phase_err, s),
        ];
        let snap_disabled = pinh.snap_off() || self.tree.node(i).vis_flags.no_pixel_snap();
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
            cold::moving_to_one_exact_off(rigid, steady, contain_shift, pc_corr, pc_gliding, (r_exact, r))
        } else {
            contain_shift
        };

        self.ensure_text_layout(i);
        self.fill_visible_by_line(
            i, r, exact_off, sc, cover, scale_motion, pc_still_0, moving_to_one, gliding, shown,
        );

        let group = group_lit(&self.scene, self.tree.node(i), self.paint.inh_mod_of(pinh).group);

        // Vector Shape -> diagnostic.
        if self.tree.node(i)
            .vis
            .resolve_shape(shape_size, s, self.paint.passive_shape_mode)
            .is_some()
        {
            self.paint.snapshot_warn("shape", key_arc.as_deref());
        }

        // Pixels image (resolved directly without populating `ImageAtlas`).
        if has_area && let Some(pixels) = self.tree.node(i).vis.pixels.clone() {
            self.snapshot_pixels(i, &pixels, r, r_exact, [w, h], sc, snaps, cover.is_some(), o, s, key_arc.as_deref());
        }

        // Icon / positioned text / rich text.
        let text_color = self.tree.node(i)
            .vis
            .icon
            .as_ref()
            .map(|(_, c)| *c)
            .or_else(|| self.tree.node(i).text().map(|sp| sp.color))
            .map(|c| self.color(node_id, P_TEXT, c));

        if let (Some((ic, _)), Some(tc)) = (self.tree.node(i).vis.icon.clone(), text_color) {
            self.snapshot_leaf_icon(
                i, &ic, r, r_exact, [raw_edges[2] - raw_edges[0], raw_edges[3] - raw_edges[1]],
                sc, o, snaps, cover.is_some(), scale_motion, group, tc, pressed, press_to, loop_value, s,
            );
        } else if self.tree.node(i).text_spec().is_some_and(|t| t.positioned().is_some()) {
            self.paint.snapshot_warn("positioned_text", key_arc.as_deref());
        } else if self.tree.node(i).text().is_some() && self.tree.node(i).text_layout().is_some()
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
            text::snapshot_leaf_text_with(self, leaf_box, &link_fx, sel_ranges, mark_ranges);
        }

        if self.tree.node(i).vis.cold.get().is_some_and(|c| c.dot_cycle.is_some()) {
            self.snapshot_dot_cycle(
                i, r, [w, h], o, base_opacity, loop_vis, clip, content_clip, inv_s, &key_arc,
                continuous_already_warned,
            );
        }

        if self.tree.node(i).vis.cold.get().is_some_and(|c| c.web_image.is_some()) {
            cold::record_web_image_warn(self, i, (r, radii, border_inset), (pinh_clip, content_clip), (effective_opacity, turn_index), key_arc.as_deref());
        }
        if wrapped_turn { cold::pop_wrapped_turn(self); }
        border_inset
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildSnapshotNodeCoreExt {
    fn snapshot_node_box(&mut self, node: primitives::NodePaint<'_>) -> [f32; 4];
    fn snapshot_pixels(&mut self, i: usize, pixels: &crate::pixels::Pixels, r: [f32; 4], r_exact: [f32; 4], size: [f32; 2], sc: f32, snaps: bool, has_cover: bool, o: f32, s: f32, key: Option<&str>);
    fn snapshot_leaf_icon(&mut self, i: usize, ic: &crate::text::IconSource, r: [f32; 4], r_exact: [f32; 4], raw_size: [f32; 2], sc: f32, o: f32, snaps: bool, has_cover: bool, scale_motion: ScaleMotion, group: f32, text_color: Color, pressed: f32, press_to: Option<Color>, loop_value: Option<f32>, s: f32);
    fn snapshot_dot_cycle(&mut self, i: usize, r: [f32; 4], size: [f32; 2], o: f32, base_opacity: f32, loop_vis: bool, clip: [f32; 4], content_clip: [f32; 4], inv_s: f32, key: &Option<Arc<str>>, continuous_already_warned: bool);
}
