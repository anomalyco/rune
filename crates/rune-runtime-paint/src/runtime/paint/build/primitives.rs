//! Per-node GPU primitive emission: native materials, outer and inset shadows, fills, gradients,
//! video/native surfaces, borders, effect slots, focus rings/outlines and leaf content.
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

#[doc(hidden)] pub mod cold;

/// Everything `RuntimeCore::paint_node_box` reads about one node's paint: its pose, clip,
/// opacity, interaction tracks and the frame's shared ranges and counters.
#[doc(hidden)] pub struct NodePaint<'a> {
    #[doc(hidden)] pub i: usize,
    #[doc(hidden)] pub s: f32,
    #[doc(hidden)] pub now: f64,
    #[doc(hidden)] pub pinh: &'a Inh,
    #[doc(hidden)] pub pinh_clip: [f32; 4],
    #[doc(hidden)] pub pcold_buf: Option<&'a InhCold>,
    #[doc(hidden)] pub r: [f32; 4],
    #[doc(hidden)] pub r_exact: [f32; 4],
    #[doc(hidden)] pub raw_edges: [f32; 4],
    #[doc(hidden)] pub shape: (bool, [f32; 2], [f32; 2]),
    #[doc(hidden)] pub radii: [f32; 4],
    #[doc(hidden)] pub w: f32,
    #[doc(hidden)] pub h: f32,
    #[doc(hidden)] pub sc: f32,
    #[doc(hidden)] pub scale_ratio: f32,
    #[doc(hidden)] pub baked_stroke_scale: f32,
    #[doc(hidden)] pub o: f32,
    #[doc(hidden)] pub base_own: f32,
    #[doc(hidden)] pub hairline_alpha: f32,
    #[doc(hidden)] pub effective_opacity: f32,
    #[doc(hidden)] pub base_opacity: f32,
    #[doc(hidden)] pub draw: f32,
    #[doc(hidden)] pub m: f32,
    #[doc(hidden)] pub clip: [f32; 4],
    #[doc(hidden)] pub ring_clip: [f32; 4],
    #[doc(hidden)] pub hit_clip: [f32; 4],
    #[doc(hidden)] pub fade: [f32; 4],
    #[doc(hidden)] pub fade_origin: [f32; 4],
    #[doc(hidden)] pub rounded: Option<([f32; 4], [f32; 4])>,
    #[doc(hidden)] pub vp: [f32; 4],
    #[doc(hidden)] pub pressed: f32,
    #[doc(hidden)] pub press_to: Option<Color>,
    #[doc(hidden)] pub loop_value: Option<f32>,
    #[doc(hidden)] pub blur_hole: Option<f32>,
    #[doc(hidden)] pub effect_emitted: bool,
    #[doc(hidden)] pub cover: Option<(f32, [f32; 2])>,
    #[doc(hidden)] pub scale_motion: ScaleMotion,
    #[doc(hidden)] pub scale_lands_at_one: bool,
    #[doc(hidden)] pub snap_rest: Option<&'a pixel_snap::Parent>,
    #[doc(hidden)] pub next: Option<usize>,
    #[doc(hidden)] pub default_ring: Option<usize>,
    #[doc(hidden)] pub primitive_start: usize,
    #[doc(hidden)] pub mark: u32,
    #[doc(hidden)] pub isolate: bool,
    #[doc(hidden)] pub in_cache: bool,
    #[doc(hidden)] pub skip_paint: bool,
    #[doc(hidden)] pub in_open_layer: bool,
    #[doc(hidden)] pub loop_vis: bool,
    #[doc(hidden)] pub gliding: bool,
    #[doc(hidden)] pub pos_gliding: bool,
    #[doc(hidden)] pub unscaled: bool,
    #[doc(hidden)] pub un_snapped_offset: bool,
    #[doc(hidden)] pub turn_index: u32,
    #[doc(hidden)] pub direct_shape_turn: Option<(f32, [f32; 2])>,
    #[doc(hidden)] pub caret: Option<[f32; 4]>,
    #[doc(hidden)] pub video_clock: super::finish::VideoClock,
    #[doc(hidden)] pub sel_ranges: &'a [(usize, usize, usize)],
    #[doc(hidden)] pub mark_ranges: &'a [(usize, usize, usize)],
    #[doc(hidden)] pub video_signature: &'a mut u64,
    #[doc(hidden)] pub glyph_count: &'a mut usize,
}

impl PaintBuildPrimitivesCoreExt for RuntimeCore {
    fn paint_node_box(&mut self, node: NodePaint<'_>) -> (Option<usize>, Option<usize>, [f32; 4]) {
        let sel = node.sel_ranges;
        self.paint_node_box_inner(node, crate::runtime::paint::content::SelRanges::Unsorted(sel))
    }
}

#[inline]
pub(crate) fn paint_node_box_with(
    core: &mut RuntimeCore,
    node: NodePaint<'_>,
    sel_ranges: crate::runtime::paint::content::SelRanges<'_>,
) -> (Option<usize>, Option<usize>, [f32; 4]) {
    debug_assert!(sel_ranges.same_slice(node.sel_ranges));
    core.paint_node_box_inner(node, sel_ranges)
}

trait PaintNodeBoxInner {
    fn paint_node_box_inner(&mut self, node: NodePaint<'_>, sel_ranges: crate::runtime::paint::content::SelRanges<'_>) -> (Option<usize>, Option<usize>, [f32; 4]);
}

impl PaintNodeBoxInner for RuntimeCore {
    fn paint_node_box_inner(&mut self, node: NodePaint<'_>, sel_ranges: crate::runtime::paint::content::SelRanges<'_>) -> (Option<usize>, Option<usize>, [f32; 4]) {
        let NodePaint {
            i, s, now, pinh, pinh_clip, pcold_buf, r, r_exact, raw_edges, shape: (snaps, origin_pt, shape_size),
            radii, w, h, sc, scale_ratio, baked_stroke_scale, o, base_own, hairline_alpha, effective_opacity, base_opacity, draw, m, clip, ring_clip, hit_clip, fade, fade_origin, rounded,
            vp, pressed, press_to, loop_value, blur_hole, effect_emitted, cover, scale_motion, scale_lands_at_one,
            snap_rest, next, default_ring, primitive_start, mark, isolate, in_cache, skip_paint, in_open_layer,
            loop_vis, gliding, pos_gliding, unscaled, un_snapped_offset, turn_index, direct_shape_turn, caret, video_clock, sel_ranges: _, mark_ranges,
            video_signature, glyph_count,
        } = node;
        let turned = turn_index != 0;
        let n = self.tree.node(i);
        if n.is_contents_active() {
            return (None, None, [0.0; 4]);
        }
        let vc = n.vis.cold.get();
        let vr = vc.and_then(|c| c.rare.get());
        let vre = vr.and_then(|r| r.extra.get());
        let mut faded_slot = None;
        // Disabled styling is distributed to each authored paint leaf at build time.
        // Keep this local to emission: it neither propagates to children nor opens scopes.
        let o = o * vre.map_or(1.0, |e| e.paint_alpha);
        let srgb = self.paint.srgb_blend;
        // Subtree blur runs once after rasterization, never on each primitive as well.
        let (blur, k_px, target_s) = (0.0, sc * s, s * scale_ratio);
        let non_scaling = n.vis.resolve_screen_units(pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh)).screen_units).non_scaling_strokes;
        let (stroke_sc, stroke_user_sc) = if !non_scaling && scale_ratio == 1.0 {
            let ss = sc * baked_stroke_scale;
            (ss, ss)
        } else {
            resolve_stroke_scales_cold(non_scaling, sc, scale_ratio, baked_stroke_scale)
        };
        // `El::focus_within_flat`: focus inside drops its own shadows and hover paint.
        let focus_flat = n.focus.flat_within && self.focus_within(i);
        let hov_v = if !focus_flat && (n.vis.tracks_hover_paint() || self.scene.store().is_animating(n.id, P_HOVER_C)) {
            self.scene_get(n.id, P_HOVER).unwrap_or(0.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let prs_v = if n.vis.tracks_press() || self.scene.store().is_animating(n.id, P_PRESS_C) {
            self.scene_get(n.id, P_PRESS).unwrap_or(0.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let (group_fill, group_border, group_radius, hover_radius) =
            vre.map_or((None, None, None, None), |e| (e.group_fill, e.group_border, e.group_radius, e.hover_radius));
        let pmod = *self.paint.inh_mod_of(pinh);
        let grp_v = if group_fill.is_some() || group_border.is_some() || group_radius.is_some() {
            group_paint_lit(&self.scene, self.kbd.focus.keyboard(), self.kbd.focus.path(), n, pmod.group)
        } else { 0.0 };
        let radii = paint_tracks::resolve_radius(
            radii,
            (group_radius, grp_v),
            (if focus_flat { None } else { hover_radius }, hov_v),
            k_px,
        );
        let material_cand = n.material.is_some().then(|| {
            super::cold::record_node_material_cold(
                &mut self.paint, n, effective_opacity, (r, w, h, radii), (clip, hit_clip, vp), turn_index, in_cache,
            )
        });
        let native_material = material_cand.as_ref().and_then(|m| m.native_hole);
        let stuck_k = self.stuck_shadow_alpha(i);
        let stuck_shadows: (f32, &[crate::el::Shadow]) = match &n.sticky {
            Some(s) if stuck_k > 0.0 => (stuck_k, &s.shadows),
            _ => (0.0, &[]),
        };
        let fill_tracks = (
            (group_fill, grp_v),
            (if focus_flat { None } else { vc.and_then(|c| c.hover_fill) }, hov_v),
            (vc.and_then(|c| c.press_fill), prs_v),
        );
        let ((resolved_fill, fill_replace_w), wayland_blur_hole, windows_blur_hole) =
            if let Some(cand) = material_cand {
                let cutouts = vre.map_or(&[][..], |e| e.cutouts.as_slice());
                super::cold::resolve_material_fill_cold(
                    &mut self.paint, &self.scene, self.env.system_dark, cand,
                    (n.id, n.vis.fill), fill_tracks, o, ([r[0], r[1], w, h], clip, hit_clip),
                    (cutouts, k_px, in_cache),
                )
            } else {
                (paint_tracks::replace_color(self.color(n.id, P_FILL, n.vis.fill), fill_tracks.0, fill_tracks.1, fill_tracks.2), None, None)
            };
        let slant = vre.map_or(0.0, |e| e.slant);
        let slant_uv = if slant != 0.0 { [slant, 0.0, 0.0, -1.0] } else { [0.0; 4] };
        let has_any_shadow = vr.is_some_and(|r| !r.shadows.is_empty()) || !stuck_shadows.1.is_empty() || self.motion.has_retreating_shadows(n.id);
        if has_any_shadow {
            self.paint_node_outer_shadows_cold(
                i, r, w, h, radii, o, srgb, k_px, slant, clip, fade, rounded, pinh, pcold_buf,
                resolved_fill, fill_replace_w, stuck_k, focus_flat, native_material, wayland_blur_hole, windows_blur_hole, blur_hole,
            );
        }
        let n = self.tree.node(i);
        // Shadows keep circular corners; the element's own shapes take the sign, and
        // negative radii draw continuous corners (shader.wgsl `sd_rounded`).
        let radii = if n.vis_flags.continuous_corners() { radii.map(|v| -v) } else { radii };
        let content_clip = if n.collapsing() && !n.clips_both_axes() {
            intersect(clip, r)
        } else {
            clip
        };
        let has_native_view = n.cold.get().is_some_and(|c| c.native_view.is_some());
        let under_punched = if has_native_view {
            self.record_native_view_for_paint_cold(i, r, radii, effective_opacity, pinh_clip, content_clip, fade, fade_origin, vp, turn_index, in_open_layer, isolate, in_cache)
        } else {
            false
        };
        let n = self.tree.node(i);
        let overlay = if n.focus.highlight.is_some() || n.focus.fill.is_some() || hov_v > 0.0 || prs_v > 0.0 {
            resolve_overlay_cold(self, i, (focus_flat, srgb), (hov_v, prs_v))
        } else {
            [0.0; 4]
        };
        let vc = n.vis.cold.get();
        let vr = vc.and_then(|c| c.rare.get());
        let vre = vr.and_then(|r| r.extra.get());
        let has_gradient = vr.is_some_and(|r| r.gradient.is_some());
        let layered = has_gradient || vr.is_some_and(|r| r.radial.is_some()) || vc.is_some_and(|c| c.has_surface());
        let base_color = |c: Color| blend::flat_base(c, srgb, !layered && n.vis.border_width() == 0.0 && c.a * o < 1.0);
        let base = if native_material.is_some() || under_punched { [0.0; 4] } else { base_color(resolved_fill) };
        let fill = if layered { base } else { over(overlay, base) }.map(|c| c * o);
        let bw = pixel_snap::line_width(n.vis.border_width() * target_s) * stroke_user_sc;
        let focus_border = n.focus.border.filter(|_| self.focus_ring_visible(i));
        let (hover_border, press_border) = vre.map_or((None, None), |e| (e.hover_border, e.press_border));
        let resolve_border = |rest| paint_tracks::replace_color(rest, (group_border, grp_v), (if focus_flat { None } else { hover_border }, hov_v), (press_border, prs_v));
        let (resolved_border, border_replace_w) = if let Some(fb) = focus_border {
            (fb, 1.0)
        } else if bw > 0.0 {
            resolve_border(self.color(n.id, P_BORDER, n.vis.border()))
        } else {
            (Color::TRANSPARENT, 0.0)
        };
        let border = if bw > 0.0 { premul(resolved_border, o, srgb) } else { [0.0; 4] };
        // A gradient border draws as KIND_GRADIENT with a width: `border` top, `uv` bottom.
        // After a switch back to `border`, it stays a gradient until both stops meet.
        let border_bottom = if bw > 0.0 && focus_border.is_none() && (vre.is_some_and(|e| e.border_bottom.is_some()) || self.scene.store().has(n.id, P_BORDER_BOTTOM)) {
            resolve_border_bottom_cold(self, i, (o, srgb, border_replace_w), border, ((group_border, grp_v), (if focus_flat { None } else { hover_border }, hov_v), (press_border, prs_v)))
        } else {
            None
        };
        let (border_kind, border_uv) = border_bottom.map_or((KIND_RECT, [0.0; 4]), |b| (KIND_GRADIENT, b));
        let border_a = border[3].max(border_uv[3]);
        let raw_border_a = if bw > 0.0 && o > 0.0 { border_a / o } else { 0.0 };
        let mut recorded_plain_rect = false;
        // A box with zero width or height has no area to fill or border; emitting it lets
        // `sd_rounded` shade a one-pixel line at up to half strength on fractional device pixels.
        let has_area = w > 0.0 && h > 0.0;
        // A dashed ring is its own instance over the fill, which then draws without a ring.
        let border_dash = vre.and_then(|e| e.border_dash);
        let dashed = border_dash.filter(|_| has_area && bw > 0.0 && border_a > 0.0005).map(|dg| {
            self.build_dashed_border_cold(i, dg, r, w, h, radii, border, border_bottom, bw, blur, s, stroke_sc, loop_value, clip, fade)
        });
        // Per-side widths (`El::border_sides`), each snapped as `bw` is; the widest is `bw`.
        let sides = vr.and_then(|r| r.border_sides).filter(|_| bw > 0.0).map(|ws| ws.map(|v| pixel_snap::line_width(v * target_s) * stroke_user_sc));
        let padding = sides.unwrap_or([bw; 4]);
        let has_border_linear = bw > 0.0 && focus_border.is_none() && border_replace_w < 1.0 && border_dash.is_none() && vre.is_some_and(|e| e.border_linear.is_some());
        let emit_border_linear = has_area && has_border_linear && has_visible_border_linear_cold(n, o);
        let (bw, border, border_kind, border_uv, border_a) =
            if border_dash.is_some() || has_border_linear { (0.0, [0.0; 4], KIND_RECT, [0.0; 4], 0.0) } else { (bw, border, border_kind, border_uv, border_a) };
        // The border's own instance, `o` in `params.w` so the shader knows how much it
        // hides the fill under it (shader.wgsl `border_over`). With inset shadows it draws
        // apart, over them, as CSS layers an inset box-shadow between background and border.
        let upright_border = slant != 0.0 && bw > 0.0 && border_a > 0.0005 && (sides.is_some() || border_kind != KIND_RECT);
        let ring = Instance {
            rect: [r[0], r[1], w, h],
            radii,
            fill: [0.0; 4],
            border,
            params: [bw, border_kind, blur * s, o],
            uv: if border_kind != KIND_RECT { border_uv } else if bw > 0.0 { sides.unwrap_or(slant_uv) } else { slant_uv },
            clip,
            fade: crate::render::pack_fade(fade, clip, clip),
        };
        let apart = has_area && bw > 0.0 && border_a > 0.0005 && has_any_shadow && has_inset_shadow_cold(self, n, stuck_k);
        // Dimmed, an opaque fill and its gradient draw as one opaque gradient, so they fade
        // together as a layer at that opacity would (CSS `opacity`), not one through the other.
        let flat = layered && o < 1.0 && base[3] >= 1.0 && has_gradient;
        if layered {
            self.paint_layered_fill_and_surface_cold(cold::LayeredFillArgs {
                i, r, w, h, radii, base, fill, fill_replace_w, overlay, ring, apart, has_area,
                upright_border, slant_uv, slant, flat, border_a, blur, s, k_px, o, srgb, now,
                clip, fade, fade_origin, loop_value, video_clock, video_signature,
            });
        } else if apart {
            if fill[3] > 0.0005 { push_apart_fill_cold(&mut self.instances, fill, ring, upright_border, slant_uv); }
        } else if has_area && (fill[3] > 0.0005 || border_a > 0.0005) {
            if let Some(turn) = direct_shape_turn { push_direct_turn_box_cold(&mut self.instances, [r[0], r[1], w, h], radii, (fill, border), (bw, o), turn, (clip, fade)); }
            else if fill == [0.0; 4] && border_kind == KIND_RECT && bw > 0.0 && sides.is_none() {
                #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
                let box_start = self.instances.len() as u32;
                push_ring_inst(&mut self.instances, ring);
                #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
                if self.tree.node(i).cold.get().is_some_and(|c| !c.live.is_empty()) {
                    maybe_record_direct_fill_cold(self, &DirectFillCheck {
                        i, o, box_start, fill_alpha: 0.0, resolved_alpha: 0.0, fill_replace_w,
                        border_alpha: border_a, border_replace_w,
                        border_plain: group_border.is_none() && focus_border.is_none(),
                        plain_flags: slant == 0.0 && !has_any_shadow && native_material.is_none() && !under_punched
                            && !turned && cover.is_none() && !isolate && !in_cache && !skip_paint && !in_open_layer
                            && overlay == [0.0; 4] && group_fill.is_none(),
                    });
                }
            }
            else if upright_border && fill[3] > 0.0005 { push_upright_slanted_box_cold(&mut self.instances, fill, ring, blur * s, slant_uv); }
            else {
                if n.looping.is_some() {
                    recorded_plain_rect = self.maybe_record_opacity_cycle_rect_cold(cold::OpacityCycleRectArgs {
                        i, next, isolate, in_cache, skip_paint, loop_vis, base_opacity, base_own,
                        hairline_alpha, pmod_paint_opacity: pmod.paint_opacity, loop_value, bw,
                        raw_border_a, overlay, has_group_tracks: group_fill.is_some() || group_border.is_some() || group_radius.is_some(),
                        primitive_start, turned, cover_is_none: cover.is_none(), base, resolved_fill,
                        srgb, ring_rect: ring.rect,
                    });
                }
                #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
                let box_start = self.instances.len() as u32;
                let rect_idx = self.instances.len();
                self.instances.push(Instance { fill, ..ring });
                if !in_open_layer && !isolate && !in_cache && !skip_paint && !turned && bw == 0.0
                    && border_kind == KIND_RECT && overlay == [0.0; 4] && slant == 0.0
                    && !has_any_shadow && native_material.is_none() && !under_punched
                    && cover.is_none() && self.scene.store().active_len() > 0
                {
                    super::layers::presence_blur::maybe_record_motion_rect(self, i, rect_idx, o, base, r);
                }
                #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
                if !recorded_plain_rect && self.tree.node(i).cold.get().is_some_and(|c| !c.live.is_empty()) {
                    maybe_record_direct_fill_cold(self, &DirectFillCheck {
                        i, o, box_start, fill_alpha: fill[3], resolved_alpha: resolved_fill.a, fill_replace_w,
                        border_alpha: border_a, border_replace_w,
                        border_plain: border_kind == KIND_RECT && group_border.is_none() && focus_border.is_none(),
                        plain_flags: slant == 0.0 && !has_any_shadow && native_material.is_none() && !under_punched
                            && !turned && cover.is_none() && !isolate && !in_cache && !skip_paint && !in_open_layer
                            && overlay == [0.0; 4] && group_fill.is_none(),
                    });
                }
            }
        }
        // Inset shadows draw inside the border (CSS's padding box), under it.
        let (inner, inner_radii) = border_paint::inset_box([r[0], r[1], w, h], radii, padding);
        if has_any_shadow && inner[2] > 0.0 && inner[3] > 0.0 {
            push_inset_shadows_cold(self, i, (stuck_k, o, k_px), (focus_flat, srgb), (inner, inner_radii), (clip, fade));
        }
        if apart {
            if sides.is_none() && border_kind == KIND_RECT { push_ring_inst(&mut self.instances, ring); } else { self.instances.push(ring); }
        }
        self.instances.extend(dashed);
        if emit_border_linear {
            self.paint_border_linear_gradient_cold(i, r, w, h, radii, inner, inner_radii, o, srgb, clip, fade);
        }
        if !effect_emitted && let Some(effect) = self.tree.node(i).vis.cold.rare_extra_get().and_then(|e| e.effect) {
            let id = self.tree.node(i).id;
            faded_slot = emit_effect_slot_cold(self, (id, effect, mark), [r[0], r[1], w, h], radii, (clip, fade), (s, sc), (o, slant));
        }
        let focus_ring = self.node_focus_ring(i, default_ring);
        if let Some(ol) = focus_ring.or_else(|| self.tree.node(i).vis.cold.rare_extra_get().and_then(|e| e.outline)) {
            self.paint_focus_ring_or_outline_cold(
                i, focus_ring.is_some(), ol, r, w, h, radii, s, sc, target_s, stroke_user_sc, o, srgb, slant, ring_clip, fade,
            );
        }
        let n = self.tree.node(i);
        let has_web_image = n.vis.cold.rare_extra_get().is_some_and(|e| e.web_image.is_some());
        let border_inset = if has_area && (border_a > 0.0005 || dashed.is_some() || emit_border_linear) { padding } else { [0.0; 4] };
        let rot_has_children = next.is_some_and(|j| self.tree.node(j).parent() == Some(i));
        let rot_in_layer = !rot_has_children && (isolate || in_cache || skip_paint || turned);
        let rot_eligible = !rot_has_children
            && !rot_in_layer
            && loop_vis && base_opacity >= 1.0 / 255.0
            && cover.is_none()
            && n.handlers.get().is_none() && n.focus.get().is_none()
            && !n.vis_flags.hit() && n.help.is_none();
        let (pc_rigid_err, pc_phase, pc_phase_err, pc_corr, pc_gliding, pc_still, pc_contain, pc_steady) = {
            let pc = pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh));
            (pc.scroll_rigid_err, pc.snap_phase, pc.snap_phase_err, pc.rigid_corr, pc.rigid_gliding, pc.still, pc.snap_contain, pc.snap_steady)
        };
        let rigid = [pixel_snap::quantize_px(pinh.rigid[0] * s), scroll_pose::quantize_rigid_y(pinh.rigid[1], pc_rigid_err, pc_phase, pc_phase_err, s)];
        let eff_shift = pixel_snap::rigid_shift_px(rigid, pc_corr, pc_gliding);
        let snap_disabled = pinh.snap_off() || n.vis_flags.no_pixel_snap();
        let moving_to_one = scale_motion == ScaleMotion::Moving && scale_lands_at_one && (pc_still.0 - 1.0).abs() <= 1e-5;
        let contain_px = pc_contain.map(|v| v * s);
        let contain_shift = [(contain_px[0] + 0.5).floor() - contain_px[0], (contain_px[1] + 0.5).floor() - contain_px[1]];
        let steady = pc_steady.map(|v| pixel_snap::quantize_px(v * s));
        let (exact_off, still_exact, still_r) = if moving_to_one {
            resolve_moving_to_one_cold(self, &MovingToOneArgs {
                i, s, sc, r, r_exact, raw_edges, pinh, pcold_buf, snaps, snap_disabled, unscaled,
                un_snapped_offset, cover_is_none: cover.is_none(), snap_rest, rigid, eff_shift, steady, contain_shift,
            })
        } else {
            let exact_off = if pinh.snap_shifted() || un_snapped_offset {
                [0.0; 2]
            } else if let Some(p) = snap_rest.filter(|_| unscaled) {
                let o = p.exact_off(steady);
                [o[0] + contain_shift[0], o[1] + contain_shift[1]]
            } else {
                contain_shift
            };
            (exact_off, None, None)
        };
        let content_start = self.instances.len();
        let icon_start = self.paint.keep.or_init().cycles.icons.len();
        let leaf_cycle_eligible = !recorded_plain_rect && !rot_has_children && !isolate && !in_cache
            && !skip_paint && loop_vis && !turned && cover.is_none() && !layered && !apart
            && focus_ring.is_none() && overlay == [0.0; 4] && !has_native_view;
        let rotated = turn_index
            .checked_sub(1)
            .and_then(|k| self.paint.turn_scratch.get(k as usize))
            .is_some_and(|t| !t.axis_aligned_scale);
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        let ca_caret_eligible = self.paint.native_carets
            && self.tree.node(i).input.is_some()
            && is_ca_caret_eligible_cold(self, &CaCaretCheck {
                i, pinh, pcold_buf, sc, o, fade,
                untransformed: !gliding && !pos_gliding && !pc_gliding[0] && !pc_gliding[1]
                    && !in_open_layer && !isolate && !in_cache && !skip_paint && loop_vis
                    && turn_index == 0 && direct_shape_turn.is_none() && cover.is_none(),
            });
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        let ca_caret_eligible = false;
        let eff_smoothing = self.tree.node(i).vis.cold.rare_extra_get()
            .and_then(|e| e.font_smoothing)
            .or_else(|| pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh)).font_smoothing);
        let saved_smoothing = eff_smoothing.and_then(|mode| {
            let n = self.tree.node(i);
            if n.text_spec().is_none() && n.vis.grid.is_none() {
                return None;
            }
            let prev_req = self.text.font_smoothing();
            let prev_lcd = self.text.atlas.lcd;
            let prev_lcd_wanted = self.text.atlas.lcd_wanted;
            let allow_lcd = prev_lcd && !in_open_layer && !isolate && !in_cache;
            let target = if mode == crate::text::FontSmoothing::System {
                mode
            } else {
                mode.drawn(allow_lcd)
            };
            if target == prev_req && (allow_lcd || !prev_lcd) {
                return None;
            }
            self.text.set_font_smoothing(target);
            if !allow_lcd && self.text.atlas.lcd {
                let gray = self.text.smoothing.drawn(false);
                self.text.set_font_smoothing(gray);
            }
            Some((prev_req, prev_lcd, prev_lcd_wanted))
        });
        let text_start = paint_content::paint_content_with(
            self,
            i,
            paint_content::LeafBox {
                r,
                r_exact,
                // Its exact resting place against its snapped one, inside its containment's
                // own rounding (`LeafBox::exact_off`).
                // Under an un-snapped offset (press offset, or offset in a scaled/rotated/opted-out
                // subtree), zero `exact_off` so text moves with its box. Unscaled pixel-snapped
                // `El::offset` targets sit on whole device pixels, keeping `exact_off` invariant.
                exact_off,
                raw_size: [raw_edges[2] - raw_edges[0], raw_edges[3] - raw_edges[1]],
                origin_pt,
                shape_size,
                direct_turn: direct_shape_turn,
                rotated,
                rigid,
                rigid_shift: eff_shift,
                rigid_gliding: pc_gliding,
                snaps,
                radii,
                sc, stroke_sc,
                o,
                draw,
                clip: content_clip,
                fade,
                group: pmod.group,
                pressed,
                press_to,
                loop_value,
                cover,
                scale_motion,
                rest: pc_still.0,
                still_exact,
                still_r,
                moving_to_one,
                gliding,
                pos_gliding,
                rot_in_layer,
                rot_eligible,
                loop_vis,
                caret,
                shown: if (!turned || (direct_shape_turn.is_some() && pmod.turn == 0)) && !in_cache { [content_clip[1].max(vp[1] - m), content_clip[3].min(vp[3] + m)] } else { [content_clip[1], content_clip[3]] },
                shown_x: if (!turned || (direct_shape_turn.is_some() && pmod.turn == 0)) && !in_cache { [content_clip[0].max(vp[0] - m), content_clip[2].min(vp[2] + m)] } else { [content_clip[0], content_clip[2]] },
                ca_caret_eligible,
                caret_mark: mark,
            },
            sel_ranges,
            mark_ranges,
            glyph_count,
        );
        if let Some((prev_req, prev_lcd, prev_lcd_wanted)) = saved_smoothing {
            self.text.set_font_smoothing(prev_req);
            self.text.atlas.lcd = prev_lcd;
            self.text.atlas.lcd_wanted = prev_lcd_wanted;
        }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        if eff_smoothing.is_some() && let Some(fast) = self.paint.fast.get_mut() { fast.pending_live_text = None; }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        if let Some(ts) = text_start
            && eff_smoothing.is_none()
            && !recorded_plain_rect
            && press_to.is_none()
            && !turned && cover.is_none() && !isolate && !in_cache && !skip_paint && !in_open_layer
            && self.tree.node(i).cold.get().is_some_and(|c| !c.live.is_empty())
        {
            maybe_record_direct_text_cold(self, i, o, ts);
        }
        if !recorded_plain_rect && self.wants_leaf_opacity_slot(i) {
            self.maybe_record_leaf_cycle(paint_keep::cycle::LeafCycleInfo {
                node: i,
                primitive_start,
                content_start,
                icon_start,
                o,
                base_own,
                base_opacity,
                pinh_paint_opacity: pmod.paint_opacity,
                hairline_alpha,
                loop_value,
                has_area,
                fill_base: base,
                border_base_a: raw_border_a,
                eligible: leaf_cycle_eligible,
            });
        }
        if self.tree.node(i).vis.cold.rare_extra_get().is_some_and(|e| e.dot_cycle.is_some()) {
            paint_dot_cycle_cold(self, DotCycleArgs { i, r, w, h, sc, o, hairline_alpha, effective_opacity, base_opacity, pinh, pcold_buf, content_clip, fade, vp, mark, isolate, in_cache, skip_paint, in_open_layer, loop_vis, turn_index, direct_shape_turn, cover });
        }
        if has_web_image {
            self.record_web_image(i, r, radii, border_inset, effective_opacity, pinh_clip, content_clip, turn_index);
        }
        #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
        if self.paint.paint_rank.is_some() && !in_cache && !skip_paint && unscaled && (scale_motion == ScaleMotion::Still || moving_to_one) && !turned && cover.is_none() && self.tree.node(i).vis.cold.rare_extra_get().is_none_or(|e| e.growth_card.is_none()) { self.record_pixel_probe(i, raw_edges.map(|v| v * s), r, content_start); }
        (faded_slot, text_start, border_inset)
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildPrimitivesCoreExt {
    fn paint_node_box(&mut self, node: NodePaint<'_>) -> (Option<usize>, Option<usize>, [f32; 4]);
}

#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
struct DirectFillCheck {
    i: usize, o: f32, box_start: u32, fill_alpha: f32, resolved_alpha: f32, fill_replace_w: f32,
    border_alpha: f32, border_replace_w: f32, border_plain: bool, plain_flags: bool,
}

#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
struct CaCaretCheck<'a> { i: usize, pinh: &'a Inh, pcold_buf: Option<&'a InhCold>, sc: f32, o: f32, fade: [f32; 4], untransformed: bool }

struct MovingToOneArgs<'a> {
    i: usize, s: f32, sc: f32, r: [f32; 4], r_exact: [f32; 4], raw_edges: [f32; 4],
    pinh: &'a Inh, pcold_buf: Option<&'a InhCold>, snaps: bool, snap_disabled: bool,
    unscaled: bool, un_snapped_offset: bool, cover_is_none: bool, snap_rest: Option<&'a pixel_snap::Parent>,
    rigid: [f32; 2], eff_shift: [f32; 2], steady: [f32; 2], contain_shift: [f32; 2],
}

struct DotCycleArgs<'a> {
    i: usize, r: [f32; 4], w: f32, h: f32, sc: f32, o: f32, hairline_alpha: f32,
    effective_opacity: f32, base_opacity: f32, pinh: &'a Inh, pcold_buf: Option<&'a InhCold>,
    content_clip: [f32; 4], fade: [f32; 4], vp: [f32; 4], mark: u32, isolate: bool,
    in_cache: bool, skip_paint: bool, in_open_layer: bool, loop_vis: bool, turn_index: u32,
    direct_shape_turn: Option<(f32, [f32; 2])>, cover: Option<(f32, [f32; 2])>,
}

#[cold]
#[inline(never)]
fn resolve_stroke_scales_cold(non_scaling: bool, sc: f32, scale_ratio: f32, baked_stroke_scale: f32) -> (f32, f32) {
    if non_scaling && sc > 1e-6 * scale_ratio {
        (scale_ratio, 1.0)
    } else if scale_ratio == 1.0 {
        let ss = sc * baked_stroke_scale;
        (ss, ss)
    } else {
        let ss = sc * baked_stroke_scale;
        (ss, ss / scale_ratio)
    }
}

#[cold]
#[inline(never)]
fn resolve_overlay_cold(rt: &RuntimeCore, i: usize, (focus_flat, srgb): (bool, bool), (hov_v, prs_v): (f32, f32)) -> [f32; 4] {
    let n = rt.tree.node(i);
    let mut overlay = [0.0f32; 4];
    if let Some(c) = n.focus.highlight && rt.highlight_visible(i) { overlay = over(premul(c, 1.0, srgb), overlay); }
    if let Some(c) = n.focus.fill && rt.focus_ring_visible(i) { overlay = over(premul(c, 1.0, srgb), overlay); }
    if !focus_flat && (n.vis.hover().a > 0.0 || rt.scene.store().is_animating(n.id, P_HOVER_C)) && hov_v > 0.0 {
        overlay = over(premul(rt.color(n.id, P_HOVER_C, n.vis.hover()), hov_v, srgb), overlay);
    }
    if (n.vis.press().a > 0.0 || rt.scene.store().is_animating(n.id, P_PRESS_C)) && prs_v > 0.0 {
        overlay = over(premul(rt.color(n.id, P_PRESS_C, n.vis.press()), prs_v, srgb), overlay);
    }
    overlay
}

#[cold]
#[inline(never)]
fn resolve_border_bottom_cold(rt: &RuntimeCore, i: usize, (o, srgb, border_replace_w): (f32, bool, f32), border: [f32; 4], tracks: ((Option<Color>, f32), (Option<Color>, f32), (Option<Color>, f32))) -> Option<[f32; 4]> {
    let n = rt.tree.node(i);
    let store = rt.scene.store();
    let springing = store.has(n.id, P_BORDER_BOTTOM) && (store.is_animating(n.id, P_BORDER_BOTTOM) || store.is_animating(n.id, P_BORDER));
    let vis_bb = n.vis.cold.rare_extra_get().and_then(|e| e.border_bottom);
    if vis_bb.is_none() && !springing { return None; }
    let rest_bot = rt.color(n.id, P_BORDER_BOTTOM, vis_bb.unwrap_or_else(|| n.vis.border()));
    let b = premul(paint_tracks::replace_color(rest_bot, tracks.0, tracks.1, tracks.2).0, o, srgb);
    ((vis_bb.is_some() && border_replace_w < 1.0) || b != border).then_some(b)
}

#[cold]
#[inline(never)]
fn has_visible_border_linear_cold(n: &Node, o: f32) -> bool {
    n.vis.cold.rare_extra_get().and_then(|e| e.border_linear.as_deref()).is_some_and(|rg| rg.stops.iter().fold(0.0f32, |m, &(_, c)| m.max(c.a)) * o > 0.0005)
}

#[cold]
#[inline(never)]
fn has_inset_shadow_cold(rt: &RuntimeCore, n: &Node, stuck_k: f32) -> bool {
    let stuck: &[crate::el::Shadow] = match &n.sticky { Some(s) if stuck_k > 0.0 => &s.shadows, _ => &[] };
    let shadows: &[crate::el::Shadow] = n.vis.cold.rare_get().map_or(&[][..], |r| &r.shadows[..]);
    shadows.iter().chain(stuck).any(|sh| sh.inset)
        || rt.motion.retreating_shadows_of(n.id).iter().any(|rs| rs.shadow.inset && !rs.alpha_cast)
}

#[cold]
#[inline(never)]
fn push_apart_fill_cold(out: &mut Vec<Instance>, fill: [f32; 4], ring: Instance, upright_border: bool, slant_uv: [f32; 4]) {
    let mut under = border_paint::fill_under(Instance { fill, ..ring }, true);
    if upright_border { under.uv = slant_uv; }
    if under.rect[2] > 0.0 && under.rect[3] > 0.0 { out.push(under); }
}

#[cold]
#[inline(never)]
fn push_direct_turn_box_cold(out: &mut Vec<Instance>, rect: [f32; 4], radii: [f32; 4], (fill, border): ([f32; 4], [f32; 4]), (bw, o): (f32, f32), turn: (f32, [f32; 2]), (clip, fade): ([f32; 4], [f32; 4])) {
    crate::runtime::paint::hooks::push_rotated_box(out, rect, radii, fill, border, bw, o, turn, clip, fade);
}

#[inline(never)]
fn push_ring_inst(out: &mut Vec<Instance>, ring: Instance) {
    bands::push_ring(out, ring);
}

#[cold]
#[inline(never)]
fn push_upright_slanted_box_cold(out: &mut Vec<Instance>, fill: [f32; 4], ring: Instance, blur_px: f32, slant_uv: [f32; 4]) {
    out.push(Instance { fill, border: [0.0; 4], params: [0.0, KIND_RECT, blur_px, 1.0], uv: slant_uv, ..ring });
    out.push(ring);
}

#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[cold]
#[inline(never)]
fn maybe_record_direct_fill_cold(rt: &mut RuntimeCore, a: &DirectFillCheck) {
    let box_len = (rt.instances.len() as u32).saturating_sub(a.box_start);
    if !a.plain_flags || box_len == 0 { return; }
    let n = rt.tree.node(a.i);
    let node_id = n.id;
    let vc = n.vis.cold.get();
    let vre = vc.and_then(|c| c.rare.get()).and_then(|r| r.extra.get());
    let base_ok = vre.is_none_or(|e| {
            e.border_dash.is_none() && e.outline.is_none() && e.effect.is_none()
                && e.backdrop_blur == 0.0 && e.blend_mode.is_normal()
                && e.cutouts.is_empty() && e.shader.is_none() && e.mask.is_none()
        })
        && n.material.is_none() && n.looping.is_none() && !n.vis_flags.raise()
        && n.above.is_none() && n.matched.is_none()
        && n.vis.hover().a == 0.0 && n.vis.press().a == 0.0
        && n.focus.highlight.is_none() && n.focus.fill.is_none()
        && !rt.scene.store().is_animating(node_id, P_HOVER_C)
        && !rt.scene.store().is_animating(node_id, P_PRESS_C);
    if !base_ok { return; }
    let has_border_width = n.vis.border_width() > 0.0;
    let box_fill_ok = box_len == 1 && a.fill_alpha > 0.0005 && a.fill_replace_w == 0.0
        && vc.is_none_or(|c| c.hover_fill.is_none() && c.press_fill.is_none());
    let box_border_ok = a.border_plain && has_border_width && a.border_alpha > 0.0005
        && a.border_replace_w == 0.0 && n.focus.border.is_none()
        && !rt.scene.store().has(node_id, P_BORDER_BOTTOM)
        && vre.is_none_or(|e| e.hover_border.is_none() && e.press_border.is_none() && e.border_bottom.is_none() && e.border_linear.is_none());
    let wants_box = n.live.iter().any(|b| matches!(b.property, crate::live::Property::Fill | crate::live::Property::Border));
    if wants_box && (box_fill_ok || box_border_ok) {
        rt.record_pending_direct_fill(paint_content::live_fill::PendingDirectFill {
            node_idx: a.i, node_id, o: a.o, box_abs: a.box_start, box_len,
            box_fill_ok, box_border_ok, was_opaque: a.resolved_alpha * a.o >= 1.0,
            has_border_width, text_abs: 0, text_len: 0, text_ok: false,
        });
    }
}

#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[cold]
#[inline(never)]
fn maybe_record_direct_text_cold(rt: &mut RuntimeCore, i: usize, o: f32, text_start: usize) {
    let text_len = rt.instances.len().saturating_sub(text_start) as u32;
    if text_len == 0 { return; }
    let n = rt.tree.node(i);
    if n.material.is_some() || n.looping.is_some() || n.vis_flags.raise() || n.above.is_some() || n.matched.is_some() {
        return;
    }
    if !n.live.iter().any(|b| b.property == crate::live::Property::TextColor) {
        return;
    }
    let node_id = n.id;
    rt.record_pending_direct_text(i, node_id, o, text_start as u32, text_len);
}

#[cold]
#[inline(never)]
fn push_inset_shadows_cold(rt: &mut RuntimeCore, i: usize, (stuck_k, o, k_px): (f32, f32, f32), (focus_flat, srgb): (bool, bool), inner_box: ([f32; 4], [f32; 4]), (clip, fade): ([f32; 4], [f32; 4])) {
    let n = rt.tree.node(i);
    let stuck_shadows: (f32, &[crate::el::Shadow]) = match &n.sticky { Some(s) if stuck_k > 0.0 => (stuck_k, &s.shadows), _ => (0.0, &[]) };
    shadow_paint::push_node_inset_shadows(&mut rt.instances, &rt.scene, &rt.motion, rt.reduced_motion, n, stuck_shadows, focus_flat, inner_box, o, srgb, k_px, clip, fade);
}

#[cold]
#[inline(never)]
fn emit_effect_slot_cold(rt: &mut RuntimeCore, (id, mut effect, mark): (NodeId, crate::el::effect::EffectSlot, u32), rect: [f32; 4], radii: [f32; 4], (clip, fade): ([f32; 4], [f32; 4]), scales: (f32, f32), (o, slant): (f32, f32)) -> Option<usize> {
    effect.data = paint_slots::resolve_effect_data(&rt.scene, id, effect.data);
    let packed = crate::render::pack_fade(fade, clip, clip);
    let before = rt.instances.len();
    let slot = paint_slots::push_effect(&mut rt.instances, &mut rt.paint.effect_backdrops, (effect, mark), (rect, radii, clip, packed), scales, o, slant);
    if rt.instances.len() > before { rt.paint.has_compositor_markers = true; }
    slot
}

#[cold]
#[inline(never)]
fn resolve_moving_to_one_cold(rt: &RuntimeCore, a: &MovingToOneArgs<'_>) -> ([f32; 2], Option<[f32; 4]>, Option<[f32; 4]>) {
    let rigid_shift: [f32; 2] = core::array::from_fn(|ax| {
        let (rg, st) = (a.rigid[ax], a.steady[ax]);
        (a.eff_shift[ax] - rg) - ((st + 0.5).floor() - st) + a.contain_shift[ax]
    });
    rt.resolve_moving_to_one_grid_cold(a.i, a.s, a.sc, a.r, a.r_exact, a.raw_edges, a.pinh, a.pcold_buf, a.snaps, a.snap_disabled, a.unscaled, a.un_snapped_offset, a.cover_is_none, a.snap_rest, a.rigid, a.eff_shift, a.steady, a.contain_shift, rigid_shift)
}

#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[cold]
#[inline(never)]
fn is_ca_caret_eligible_cold(rt: &RuntimeCore, a: &CaCaretCheck<'_>) -> bool {
    if !(a.untransformed && rt.paint.spatial.cur_sid_of(a.i) == 0 && !rt.paint.is_snapshot()
        && rt.frame.live.visible() && (rt.time_scale - 1.0).abs() <= 1e-5 && rt.paint.srgb_blend
        && rt.motion.flying.is_empty() && rt.motion.flights().is_empty() && !rt.subtree_exiting(a.i)
        && rt.modal_member(a.i) && !(rt.tree.has_cache && rt.paint.cache_inside_scratch.get(a.i).copied().unwrap_or(false))
        && (a.sc - 1.0).abs() <= 1e-5 && a.o.is_finite() && a.o >= 1.0 / 255.0 && a.fade == [0.0; 4])
    { return false; }
    let nc = rt.tree.node(a.i);
    let pc = a.pcold_buf.unwrap_or_else(|| rt.paint.inh_cold_of(a.pinh));
    let vc = nc.vis.cold.get();
    let vre = vc.and_then(|c| c.rare.get()).and_then(|r| r.extra.get());
    (rt.scene.store().node_time_scale(nc.id) - 1.0).abs() <= 1e-5
        && !nc.vis_flags.cache() && pc.brightness == 1.0
        && !rt.scene.store().is_animating(nc.id, P_BRIGHTNESS) && pc.blur == 0.0
        && pc.rounded.is_none() && vc.is_none_or(|c| c.clip_radius.is_none())
        && vre.is_none_or(|e| {
            e.brightness == 1.0 && e.hover_brightness.is_none() && e.press_brightness.is_none()
                && e.blur == 0.0 && e.backdrop_blur == 0.0 && e.clip_corners.is_none()
                && e.slant == 0.0 && e.rotate == 0.0 && e.blend_mode.is_normal()
                && e.cutouts.is_empty() && e.mask.is_none() && e.motion_blur.is_none() && e.render_effect.is_none()
                && e.shader.is_none() && e.effect.is_none()
        })
        && !nc.vis.has_layer_affine() && !nc.vis.has_3d_static()
        && nc.vis.resolve_color_matrix(pc.color_matrix).is_none() && rt.paint.row_mask_at(a.i) < 0.0
        && rt.scene_presented_at(a.i, nc.id).is_none_or(|pr| pr.mask.is_none())
}

#[cold]
#[inline(never)]
fn paint_dot_cycle_cold(rt: &mut RuntimeCore, a: DotCycleArgs<'_>) {
    let pc_dc = a.pcold_buf.copied().unwrap_or_else(|| *rt.paint.inh_cold_of(a.pinh));
    rt.paint_dot_cycle(paint_keep::cycle::dot_cycle::DotCyclePaint { i: a.i, r: a.r, w: a.w, h: a.h, sc: a.sc, o: a.o, hairline_alpha: a.hairline_alpha, effective_opacity: a.effective_opacity, base_opacity: a.base_opacity, pinh: a.pinh, pcold: &pc_dc, content_clip: a.content_clip, fade: a.fade, vp: a.vp, mark: a.mark, isolate: a.isolate, in_cache: a.in_cache, skip_paint: a.skip_paint, in_open_layer: a.in_open_layer, loop_vis: a.loop_vis, turn_index: a.turn_index, direct_shape_turn: a.direct_shape_turn, cover: a.cover });
}
