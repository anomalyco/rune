//! Outlined cold helpers for `paint_node_box`.
//!
//! Keeps rare box-painting branches (outer box-shadows, native view draws, dashed borders,
//! layered gradients/video surfaces, `OpacityCycle` plain-rect recording, focus rings/outlines,
//! and `moving_to_one` resting-grid projection) out of line so the hot box painter compiles fast
//! on WebAssembly and keeps register pressure low.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

#[doc(hidden)] pub struct LayeredFillArgs<'a> {
    #[doc(hidden)] pub i: usize,
    #[doc(hidden)] pub r: [f32; 4],
    #[doc(hidden)] pub w: f32,
    #[doc(hidden)] pub h: f32,
    #[doc(hidden)] pub radii: [f32; 4],
    #[doc(hidden)] pub base: [f32; 4],
    #[doc(hidden)] pub fill: [f32; 4],
    #[doc(hidden)] pub fill_replace_w: f32,
    #[doc(hidden)] pub overlay: [f32; 4],
    #[doc(hidden)] pub ring: Instance,
    #[doc(hidden)] pub apart: bool,
    #[doc(hidden)] pub has_area: bool,
    #[doc(hidden)] pub upright_border: bool,
    #[doc(hidden)] pub slant_uv: [f32; 4],
    #[doc(hidden)] pub slant: f32,
    #[doc(hidden)] pub flat: bool,
    #[doc(hidden)] pub border_a: f32,
    #[doc(hidden)] pub blur: f32,
    #[doc(hidden)] pub s: f32,
    #[doc(hidden)] pub k_px: f32,
    #[doc(hidden)] pub o: f32,
    #[doc(hidden)] pub srgb: bool,
    #[doc(hidden)] pub now: f64,
    #[doc(hidden)] pub clip: [f32; 4],
    #[doc(hidden)] pub fade: [f32; 4],
    #[doc(hidden)] pub fade_origin: [f32; 4],
    #[doc(hidden)] pub loop_value: Option<f32>,
    #[doc(hidden)] pub video_clock: super::super::finish::VideoClock,
    #[doc(hidden)] pub video_signature: &'a mut u64,
}

#[doc(hidden)] pub struct OpacityCycleRectArgs {
    #[doc(hidden)] pub i: usize,
    #[doc(hidden)] pub next: Option<usize>,
    #[doc(hidden)] pub isolate: bool,
    #[doc(hidden)] pub in_cache: bool,
    #[doc(hidden)] pub skip_paint: bool,
    #[doc(hidden)] pub loop_vis: bool,
    #[doc(hidden)] pub base_opacity: f32,
    #[doc(hidden)] pub base_own: f32,
    #[doc(hidden)] pub hairline_alpha: f32,
    #[doc(hidden)] pub pmod_paint_opacity: f32,
    #[doc(hidden)] pub loop_value: Option<f32>,
    #[doc(hidden)] pub bw: f32,
    #[doc(hidden)] pub raw_border_a: f32,
    #[doc(hidden)] pub overlay: [f32; 4],
    #[doc(hidden)] pub has_group_tracks: bool,
    #[doc(hidden)] pub primitive_start: usize,
    #[doc(hidden)] pub turned: bool,
    #[doc(hidden)] pub cover_is_none: bool,
    #[doc(hidden)] pub base: [f32; 4],
    #[doc(hidden)] pub resolved_fill: Color,
    #[doc(hidden)] pub srgb: bool,
    #[doc(hidden)] pub ring_rect: [f32; 4],
}

impl PaintBuildPrimitivesColdCoreExt for RuntimeCore {
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn paint_node_outer_shadows_cold(
        &mut self,
        i: usize,
        r: [f32; 4],
        w: f32,
        h: f32,
        radii: [f32; 4],
        o: f32,
        srgb: bool,
        k_px: f32,
        slant: f32,
        clip: [f32; 4],
        fade: [f32; 4],
        rounded: Option<([f32; 4], [f32; 4])>,
        pinh: &Inh,
        pcold_buf: Option<&InhCold>,
        resolved_fill: Color,
        fill_replace_w: f32,
        stuck_k: f32,
        focus_flat: bool,
        native_material: Option<f32>,
        wayland_blur_hole: Option<f32>,
        windows_blur_hole: Option<f32>,
        blur_hole: Option<f32>,
    ) {
        let n = self.tree.node(i);
        let stuck_shadows: (f32, &[crate::el::Shadow]) = match &n.sticky {
            Some(s) if stuck_k > 0.0 => (stuck_k, &s.shadows),
            _ => (0.0, &[]),
        };
        let has_box_shadows = n.vis.shadows.iter().enumerate().any(|(k, sh)| !sh.inset && !n.vis.shadow_is_alpha_cast(k))
            || self.motion.retreating_shadows_of(n.id).iter().any(|rs| !rs.shadow.inset && !rs.alpha_cast);
        let has_shadows = has_box_shadows || (n.vis.shadow_outside && !stuck_shadows.1.is_empty());
        let casts = has_shadows
            && native_material.is_none()
            && wayland_blur_hole.is_none()
            && windows_blur_hole.is_none()
            && blur_hole.is_none()
            && (n.material.is_none() || n.vis.shadow_outside);
        let fill_a = if casts { resolved_fill.a } else { 0.0 };
        let grad_opaque = casts && fill_a < 1.0 && fill_replace_w <= 0.0 && (
            n.vis.gradient.as_deref().is_some_and(|g| {
                self.color(n.id, P_GRADIENT[0], g[0]).a >= 1.0
                    && self.color(n.id, P_GRADIENT[1], g[1]).a >= 1.0
            }) || n.vis.radial.as_deref().is_some_and(|rg| {
                rg.stops.len() >= 2 && rg.stops.iter().enumerate().all(|(k, &(_, c))| {
                    let c = if k < P_RADIAL.len() { self.color(n.id, P_RADIAL[k], c) } else { c };
                    c.a >= 1.0
                })
            })
        );
        let solid = casts && (fill_a >= 1.0 || grad_opaque);
        let (pc_cm, pc_rounded) = {
            let pc = pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh));
            (pc.color_matrix, pc.rounded)
        };
        let matrix_opaque = n.vis.resolve_color_matrix(pc_cm).is_none_or(|m| {
            let c = m.as_slice();
            c[15] == 0.0 && c[16] == 0.0 && c[17] == 0.0 && c[18].is_finite() && c[19].is_finite() && c[18] + c[19] >= 1.0
        });
        let box_rect = [r[0], r[1], w, h];
        let box_shape = if n.vis_flags.continuous_corners() { radii.map(|v| -v) } else { radii };
        let round_opaque = shadow_paint::own_round_preserves_opaque_caster(box_rect, box_shape, pc_rounded, rounded);
        let opaque = solid
            && o >= 1.0
            && slant == 0.0
            && !n.vis.has_surface()
            && fade == [0.0; 4]
            && round_opaque
            && matrix_opaque;
        let see_through = casts && !solid && (fill_a > 0.0 || n.vis.shadow_outside);
        let dim_hole = (slant == 0.0 && ((solid && o < 1.0) || see_through)).then(|| {
            crate::system_material::clamp_radius(radii, w, h)
                * if n.vis_flags.continuous_corners() { -1.0 } else { 1.0 }
        });
        let cast = shadow_paint::Caster {
            rect: box_rect,
            radii,
            shape: box_shape,
            k_px,
            opacity: o,
            srgb,
            clip,
            fade,
            hole: native_material
                .or(wayland_blur_hole)
                .or(windows_blur_hole)
                .or(blur_hole)
                .or(dim_hole),
            frame_hole: rounded.is_none() && fade == [0.0; 4] && !self.paint.spatial.has_open() && !pinh.in_cache(),
            opaque,
        };
        shadow_paint::push_node_outer_shadows(
            &mut self.instances,
            &self.scene,
            &self.motion,
            self.reduced_motion,
            n,
            stuck_shadows,
            focus_flat,
            &cast,
        );
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn record_native_view_for_paint_cold(
        &mut self,
        i: usize,
        r: [f32; 4],
        radii: [f32; 4],
        effective_opacity: f32,
        pinh_clip: [f32; 4],
        content_clip: [f32; 4],
        fade: [f32; 4],
        fade_origin: [f32; 4],
        vp: [f32; 4],
        turn_index: u32,
        in_open_layer: bool,
        isolate: bool,
        in_cache: bool,
    ) -> bool {
        let in_isolated_layer = in_open_layer || isolate || in_cache || turn_index != 0;
        let turned_clip = turn_index
            .checked_sub(1)
            .and_then(|k| self.paint.turn_scratch.get(k as usize))
            .map(|t| (t.bbox(r), t.outer_clip));
        self.record_native_view_draw(
            i,
            r,
            radii,
            effective_opacity,
            pinh_clip,
            content_clip,
            fade,
            fade_origin,
            vp,
            turned_clip,
            in_isolated_layer,
        )
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn build_dashed_border_cold(
        &self,
        i: usize,
        [dash, gap]: [f32; 2],
        r: [f32; 4],
        w: f32,
        h: f32,
        radii: [f32; 4],
        border: [f32; 4],
        border_bottom: Option<[f32; 4]>,
        bw: f32,
        blur: f32,
        s: f32,
        stroke_sc: f32,
        loop_value: Option<f32>,
        clip: [f32; 4],
        fade: [f32; 4],
    ) -> Instance {
        let n = self.tree.node(i);
        let base_phase = self.scene_get(n.id, P_DASH_PHASE).unwrap_or(n.vis.border_dash_phase);
        let looped_phase = if matches!(
            n.looping.as_ref().map(|l| l.kind),
            Some(rune_motion::LoopKind::DashPhase | rune_motion::LoopKind::DashPhasePaced { .. })
        ) {
            let frac = loop_value.unwrap_or(0.0);
            if frac >= 1.0 { 0.0 } else { frac * (dash + gap) }
        } else {
            0.0
        };
        Instance {
            rect: [r[0], r[1], w, h],
            radii,
            fill: border,
            border: border_bottom.unwrap_or(border),
            params: [bw, KIND_DASHED, blur * s, 1.0],
            uv: [dash * stroke_sc * s, gap * stroke_sc * s, (base_phase + looped_phase) * stroke_sc * s, 0.0],
            clip,
            fade: crate::render::pack_fade(fade, clip, clip),
        }
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn paint_border_linear_gradient_cold(
        &mut self,
        i: usize,
        r: [f32; 4],
        w: f32,
        h: f32,
        radii: [f32; 4],
        inner: [f32; 4],
        inner_radii: [f32; 4],
        o: f32,
        srgb: bool,
        clip: [f32; 4],
        fade: [f32; 4],
    ) {
        let Some(rg) = self.tree.node(i).vis.border_linear.as_deref() else {
            return;
        };
        let crate::el::GradientGeometry::Linear { angle } = rg.geometry else {
            return;
        };
        let outer = crate::shape::rounded_rect_points([0.0, 0.0, w, h], radii.map(f32::abs));
        if outer.len() < 3 {
            return;
        }
        let mut contours = Vec::with_capacity(2);
        contours.push(outer);
        if inner[2] > 0.0 && inner[3] > 0.0 {
            let hole = crate::shape::rounded_rect_points(
                [inner[0] - r[0], inner[1] - r[1], inner[2], inner[3]],
                inner_radii.map(f32::abs),
            );
            if hole.len() >= 3 {
                contours.push(hole);
            }
        }
        let grad = crate::shape::Gradient::linear_angle(angle, rg.stops.as_ref());
        let (verts, tris) = crate::shape::triangulate_compound(&contours, crate::shape::FillRule::EvenOdd);
        let at = |p: [f32; 2]| [r[0] + p[0], r[1] + p[1]];
        let before = self.instances.len();
        crate::runtime::paint::shape::gradient::push_gradient_triangles(
            &mut self.instances,
            &verts,
            &tris,
            &at,
            &at,
            None,
            &grad,
            o,
            srgb,
            clip,
            fade,
        );
        if self.instances.len() > before {
            self.paint.keep.or_insert().node_unquantized_tri = true;
            self.paint.fast.or_insert().node_unshiftable_shape = true;
        }
    }

    #[cold]
    #[inline(never)]
    fn paint_layered_fill_and_surface_cold(&mut self, a: LayeredFillArgs<'_>) {
        let LayeredFillArgs {
            i, r, w, h, radii, base, fill, fill_replace_w, overlay, ring, apart, has_area,
            upright_border, slant_uv, slant, flat, border_a, blur, s, k_px, o, srgb, now,
            clip, fade, fade_origin, loop_value, video_clock, video_signature,
        } = a;
        let n = self.tree.node(i);
        if has_area && fill[3] > 0.0005 && !flat {
            self.instances.push(Instance {
                rect: [r[0], r[1], w, h],
                radii,
                fill,
                border: [0.0; 4],
                params: [0.0, KIND_RECT, blur * s, 1.0],
                uv: slant_uv,
                clip,
                fade: crate::render::pack_fade(fade, clip, clip),
            });
        }
        let grad_keep = (1.0 - fill_replace_w).clamp(0.0, 1.0);
        let g = n.vis.gradient.as_deref().copied().unwrap_or_default();
        let stop = |c| {
            if flat {
                over(premul(c, grad_keep, srgb), base).map(|v| v * o)
            } else {
                premul(c, o * grad_keep, srgb)
            }
        };
        let top = stop(self.color(n.id, P_GRADIENT[0], g[0]));
        let bottom = stop(self.color(n.id, P_GRADIENT[1], g[1]));
        if has_area && (top[3] > 0.0005 || bottom[3] > 0.0005) {
            self.instances.push(Instance {
                rect: [r[0], r[1], w, h],
                radii,
                fill: top,
                border: [0.0; 4],
                params: [0.0, KIND_GRADIENT, 0.0, 1.0],
                uv: bottom,
                clip,
                fade: crate::render::pack_fade(fade, clip, clip),
            });
        }
        if has_area && grad_keep > 0.0005 && let Some(rg) = &n.vis.radial {
            let segs = rg.stops.len().saturating_sub(1);
            let rmax = radii[0].max(radii[1]).max(radii[2]).max(radii[3]).min(w * 0.5).min(h * 0.5);
            let pad = 1.0 + blur * s * 2.0;
            for seg in 0..segs {
                let c0 = rg.stops[seg].1;
                let c0 = if seg < P_RADIAL.len() { self.color(n.id, P_RADIAL[seg], c0) } else { c0 };
                let c1 = rg.stops[seg + 1].1;
                let c1 = if seg + 1 < P_RADIAL.len() { self.color(n.id, P_RADIAL[seg + 1], c1) } else { c1 };
                let c0 = premul(c0, o * grad_keep, srgb);
                let c1 = premul(c1, o * grad_keep, srgb);
                if c0[3] <= 0.0005 && c1[3] <= 0.0005 {
                    continue;
                }
                let t0_val = rg.stops[seg].0;
                let t1_val = rg.stops[seg + 1].0;
                let (seg_rect, seg_radii, uv) = match rg.geometry {
                    crate::el::GradientGeometry::Radial { center, radius } => {
                        let cx = center[0] * w;
                        let cy = center[1] * h;
                        let rx = (radius[0] * k_px).max(1e-3);
                        let ry = (radius[1] * k_px).max(1e-3);
                        if seg + 1 < segs {
                            let mut lx0 = (cx - t1_val * rx - pad).floor().max(0.0);
                            let mut ly0 = (cy - t1_val * ry - pad).floor().max(0.0);
                            let mut lx1 = (cx + t1_val * rx + pad).ceil().min(w);
                            let mut ly1 = (cy + t1_val * ry + pad).ceil().min(h);
                            if rmax > 0.0 {
                                if lx0 < rmax && (ly0 < rmax || ly1 > h - rmax) { lx0 = 0.0; }
                                if lx1 > w - rmax && (ly0 < rmax || ly1 > h - rmax) { lx1 = w; }
                                if ly0 < rmax && (lx0 < rmax || lx1 > w - rmax) { ly0 = 0.0; }
                                if ly1 > h - rmax && (lx0 < rmax || lx1 > w - rmax) { ly1 = h; }
                                if lx0 == 0.0 && (ly0 == 0.0 || ly1 == h) { lx1 = lx1.max((2.0 * rmax).min(w)); }
                                if lx1 == w && (ly0 == 0.0 || ly1 == h) { lx0 = lx0.min((w - 2.0 * rmax).max(0.0)); }
                                if ly0 == 0.0 && (lx0 == 0.0 || lx1 == w) { ly1 = ly1.max((2.0 * rmax).min(h)); }
                                if ly1 == h && (lx0 == 0.0 || lx1 == w) { ly0 = ly0.min((h - 2.0 * rmax).max(0.0)); }
                            }
                            if lx1 <= lx0 || ly1 <= ly0 {
                                continue;
                            }
                            let br = [
                                if lx0 == 0.0 && ly0 == 0.0 { radii[0] } else { 0.0 },
                                if lx1 == w && ly0 == 0.0 { radii[1] } else { 0.0 },
                                if lx1 == w && ly1 == h { radii[2] } else { 0.0 },
                                if lx0 == 0.0 && ly1 == h { radii[3] } else { 0.0 },
                            ];
                            ([r[0] + lx0, r[1] + ly0, lx1 - lx0, ly1 - ly0], br, [cx - lx0, cy - ly0, rx, ry])
                        } else {
                            ([r[0], r[1], w, h], radii, [cx, cy, rx, ry])
                        }
                    }
                    crate::el::GradientGeometry::Linear { angle } => {
                        let (sin, cos) = angle.sin_cos();
                        // Drop the ~1e-7 `f32::to_radians()` residual on 0°/90°/180°/270° axes.
                        let dx = if sin.abs() <= 2.5e-7 { 0.0 } else { sin };
                        let dy = if cos.abs() <= 2.5e-7 { 0.0 } else { -cos };
                        let span = (dx.abs() * w + dy.abs() * h).max(1e-3);
                        ([r[0], r[1], w, h], radii, [dx / span, dy / span, 0.0, slant])
                    }
                    crate::el::GradientGeometry::Conic { center, from_angle } => {
                        let cx = center[0] * w;
                        let cy = center[1] * h;
                        let base = self.scene_get(n.id, P_CONIC_ANGLE).unwrap_or(from_angle);
                        let looped = if matches!(
                            n.looping.as_ref().map(|l| l.kind),
                            Some(rune_motion::LoopKind::ConicAngle | rune_motion::LoopKind::ConicAnglePaced { .. })
                        ) {
                            let rad = loop_value.unwrap_or(0.0);
                            if rad >= std::f32::consts::TAU { 0.0 } else { rad }
                        } else {
                            0.0
                        };
                        let from = (base + looped).rem_euclid(std::f32::consts::TAU);
                        ([r[0], r[1], w, h], radii, [cx, cy, -1.0, from])
                    }
                };
                let t0 = t0_val + if seg > 0 { 2.0 } else { 0.0 };
                let t1 = t1_val + if seg + 1 < segs { 2.0 } else { 0.0 };
                self.instances.push(Instance {
                    rect: seg_rect,
                    radii: seg_radii,
                    fill: c0,
                    border: c1,
                    params: [t0, KIND_RADIAL, blur * s, t1],
                    uv,
                    clip,
                    fade: crate::render::pack_fade(fade, clip, clip),
                });
            }
        }
        #[cfg(feature = "media")]
        if let Some((surface, fit)) = &n.vis.surface {
            let invert_surface = self.host.system_invert_colors && n.ignores_invert_colors();
            crate::runtime::paint::hooks::paint_surface_leaf(
                crate::runtime::paint::content::video::SurfacePaintCtx {
                    surfaces: &mut self.surfaces,
                    paint: &mut self.paint,
                    motion: &mut self.motion,
                    waker: self.frame.live.waker(),
                    clock: self.clock,
                    time_scale: self.time_scale,
                },
                surface,
                crate::runtime::paint::content::video::SurfaceLeafArgs {
                    fit: *fit,
                    place: n.vis.surface_place,
                    filter: n.vis.image_filter,
                    before_instance: self.instances.len() as u32,
                    invert_surface,
                    rect: [r[0], r[1], w, h],
                    radii,
                    clip,
                    fade,
                    fade_origin,
                    opacity: o,
                    now,
                },
                video_clock,
                video_signature,
            );
        }
        #[cfg(not(feature = "media"))]
        let _ = (now, fade_origin, video_clock, video_signature);
        let ov = overlay.map(|c| c * o);
        if apart && ov[3] > 0.0005 {
            let mut under = border_paint::fill_under(Instance { fill: ov, ..ring }, false);
            if upright_border {
                under.uv = slant_uv;
            }
            if under.rect[2] > 0.0 && under.rect[3] > 0.0 {
                self.instances.push(under);
            }
        } else if has_area && !apart && (ov[3] > 0.0005 || border_a > 0.0005) {
            if upright_border && ov[3] > 0.0005 {
                self.instances.push(Instance {
                    fill: ov,
                    border: [0.0; 4],
                    params: [0.0, KIND_RECT, blur * s, 1.0],
                    uv: slant_uv,
                    ..ring
                });
                self.instances.push(ring);
            } else {
                self.instances.push(Instance { fill: ov, ..ring });
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn maybe_record_opacity_cycle_rect_cold(&mut self, a: OpacityCycleRectArgs) -> bool {
        let n = self.tree.node(a.i);
        if let Some(rune_motion::LoopKind::OpacityCycle(curve)) = n.looping.as_ref().map(|l| l.kind)
            && !self.motion.loop_held(n.id, self.reduced_motion)
            && n.a11y.hidden
            && !a.next.is_some_and(|j| self.tree.node(j).parent() == Some(a.i))
            && !a.isolate
            && !a.in_cache
            && !a.skip_paint
            && a.loop_vis
            && a.base_opacity > 0.0
            && self.paint.keep.or_init().cycles.open.is_none()
            && !self.paint.keep.or_init().cycles.has_open_cycle()
            && a.pmod_paint_opacity > 0.0
            && a.loop_value.is_some_and(|v| v > 0.0)
            && n.vis.layer_opacity == 1.0
            && n.vis.paint_alpha == 1.0
            && a.bw == 0.0
            && a.raw_border_a == 0.0
            && a.overlay == [0.0; 4]
            && !n.vis.tracks_hover_paint()
            && !n.vis.tracks_press()
            && !a.has_group_tracks
            && self.instances.len() == a.primitive_start
            && n.text().is_none()
            && n.vis.icon.is_none()
            && n.vis.grid.is_none()
            && n.vis.outline.is_none()
            && n.input.is_none()
            && !n.vis.has_shape()
            && n.vis.pixels.is_none()
            && n.vis.web_image.is_none()
            && n.vis.effect.is_none()
            && n.vis.backdrop_blur == 0.0
            && n.material.is_none()
            && n.native_view.is_none()
            && n.vis.cold.get().is_none_or(|c| c.shader.is_none() && c.mask.is_none() && c.motion_blur.is_none() && c.render_effect.is_none() && c.glyph_run.is_none())
            && !n.vis_flags.cache()
            && n.vis.shadows.is_empty()
            && !self.motion.has_retreating_shadows(n.id)
            && n.handlers.get().is_none()
            && n.focus.get().is_none()
            && !n.vis_flags.hit()
            && !a.turned
            && a.cover_is_none
            && n.help.is_none()
            && n.sticky.is_none()
            && n.scroll.is_none()
            && let Some((min_stop, _)) = paint_keep::cycle::valid_stops(curve)
            && a.base_opacity * min_stop > 0.001
            && a.base_own * a.pmod_paint_opacity * min_stop > 0.001
            && a.base[3] * (a.base_own * a.pmod_paint_opacity * a.hairline_alpha) * min_stop > 0.0005
        {
            let paint_scale = a.base_own * a.pmod_paint_opacity;
            let ink = blend::flat_base(a.resolved_fill, a.srgb, true);
            let ink_opaque = blend::flat_base(a.resolved_fill, a.srgb, false);
            self.paint.keep.or_insert().cycles.record(
                a.i,
                self.instances.len(),
                curve,
                (ink, ink_opaque, paint_scale * a.hairline_alpha, a.base_opacity, paint_scale),
                a.ring_rect,
                n.key.is_some() || n.trace_name.is_some(),
            );
            return true;
        }
        false
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn paint_focus_ring_or_outline_cold(
        &mut self,
        i: usize,
        is_focus_ring: bool,
        ol: crate::el::Outline,
        r: [f32; 4],
        w: f32,
        h: f32,
        radii: [f32; 4],
        s: f32,
        sc: f32,
        target_s: f32,
        stroke_user_sc: f32,
        o: f32,
        srgb: bool,
        slant: f32,
        clip: [f32; 4],
        fade: [f32; 4],
    ) {
        let n = self.tree.node(i);
        let c = if is_focus_ring { ol.color } else { self.color(n.id, P_OUTLINE, ol.color) };
        let ow = pixel_snap::line_width(ol.width * target_s) * stroke_user_sc;
        let g = pixel_snap::line_width(ol.offset * target_s) * stroke_user_sc + ow;
        let ring_radii = match (is_focus_ring, n.focus.ring_radius) {
            (true, Some(rr)) => {
                let rr = rr * s * sc;
                [if n.vis_flags.continuous_corners() && rr > 0.0 { -rr } else { rr }; 4]
            }
            _ => radii.map(|v| if v != 0.0 { v + g.copysign(v) } else { 0.0 }),
        };
        if c.a > 0.0 && ol.width > 0.0 {
            let max_t = if slant != 0.0 && slant.is_finite() && w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite() {
                w / h
            } else {
                0.0
            };
            let (gx, ol_uv) = if max_t.is_finite() && max_t > 0.0 {
                let t = slant.clamp(-max_t, max_t);
                (g * ((1.0 + t * t).sqrt() + t.abs()), [t, 0.0, 0.0, -1.0])
            } else {
                (g, [0.0; 4])
            };
            self.instances.push(Instance {
                rect: [r[0] - gx, r[1] - g, w + 2.0 * gx, h + 2.0 * g],
                radii: ring_radii,
                fill: [0.0; 4],
                border: premul(c, o, srgb),
                params: [ow, KIND_RECT, 0.0, 1.0],
                uv: ol_uv,
                clip,
                fade: crate::render::pack_fade(fade, clip, clip),
            });
        }
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn resolve_moving_to_one_grid_cold(
        &self,
        i: usize,
        s: f32,
        sc: f32,
        r: [f32; 4],
        r_exact: [f32; 4],
        raw_edges: [f32; 4],
        pinh: &Inh,
        pcold_buf: Option<&InhCold>,
        snaps: bool,
        snap_disabled: bool,
        unscaled: bool,
        un_snapped_offset: bool,
        cover_is_none: bool,
        snap_rest: Option<&pixel_snap::Parent>,
        rigid: [f32; 2],
        eff_shift: [f32; 2],
        steady: [f32; 2],
        contain_shift: [f32; 2],
        rigid_shift: [f32; 2],
    ) -> ([f32; 2], Option<[f32; 4]>, Option<[f32; 4]>) {
        let n = self.tree.node(i);
        let pc = pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh));
        let (pc_still, pc_anchor, pc_anchor_to, pc_snap_off, pc_snap_parent) =
            (pc.still, pc.anchor, pc.anchor_to, pc.snap_offset, pc.snap_parent);
        let own_off_will_snap = if un_snapped_offset
            && snaps
            && !snap_disabled
            && n.above.is_none()
            && n.looping.is_none()
            && let Some(off_now) = self.scene_get(n.id, prop::OFFSET)
        {
            let off_target = if self.scene.store().is_animating(n.id, prop::OFFSET) {
                self.scene.store().target(n.id, prop::OFFSET).unwrap_or(off_now)
            } else {
                off_now
            };
            Some([pixel_snap::offset_delta_px(off_target.x, s), pixel_snap::offset_delta_px(off_target.y, s)])
        } else {
            None
        };
        let effective_unsnapped_offset = un_snapped_offset && own_off_will_snap.is_none();
        let exact_off = if pinh.snap_shifted() || effective_unsnapped_offset {
            [0.0; 2]
        } else {
            match snap_rest.filter(|_| unscaled) {
                Some(p) => {
                    let o = p.exact_off(steady);
                    [o[0] + contain_shift[0], o[1] + contain_shift[1]]
                }
                None if snaps => {
                    let off_d = own_off_will_snap.unwrap_or([0.0; 2]);
                    core::array::from_fn(|a| {
                        let q = pixel_snap::quantize_px(r_exact[a] + off_d[a] - rigid[a]) + rigid[a];
                        q - r[a] + rigid_shift[a]
                    })
                }
                None => contain_shift,
            }
        };
        let has_leaf = n.text().is_some()
            || n.vis.icon.is_some()
            || n.vis.cold.get().is_some_and(|c| c.shape.is_some() || c.shape_builder.is_some());
        let still_exact = (cover_is_none && has_leaf).then(|| {
            let (_, sa, sat) = pc_still;
            if (sc - 1.0).abs() <= 1e-5 && pc_anchor == sa && pc_anchor_to == sat && own_off_will_snap.is_none() {
                return r_exact;
            }
            let mut sr_pt = if sa != sat {
                [
                    sat[0] + (raw_edges[0] - sa[0]),
                    sat[1] + (raw_edges[1] - sa[1]),
                    sat[0] + (raw_edges[2] - sa[0]),
                    sat[1] + (raw_edges[3] - sa[1]),
                ]
            } else {
                raw_edges
            };
            if !snap_disabled {
                for (axis, target) in [raw_edges[2] - raw_edges[0], raw_edges[3] - raw_edges[1]].into_iter().enumerate() {
                    let target = grid(target, s);
                    if ((sr_pt[axis + 2] - sr_pt[axis]) - target).abs() * s < 1.0 / 32.0 {
                        sr_pt[axis + 2] = sr_pt[axis] + target;
                    }
                }
            }
            if snap_disabled {
                sr_pt.map(|v| v * s)
            } else {
                let mut sx = sr_pt.map(|v| grid(v, s) * s);
                let mut od = if n.above.is_none() { pc_snap_off } else { [0.0; 2] };
                if let Some(own) = own_off_will_snap {
                    od[0] += own[0];
                    od[1] += own[1];
                }
                if od != [0.0; 2] {
                    sx[0] += od[0];
                    sx[1] += od[1];
                    sx[2] += od[0];
                    sx[3] += od[1];
                }
                sx
            }
        });
        let still_r = still_exact.filter(|_| n.text().is_some()).map(|still_exact| {
            let still_snapped = if unscaled && snap_rest.is_some() && still_exact == r_exact {
                r
            } else if snaps && !snap_disabled {
                pixel_snap::snap_with_shift(still_exact, [0.0; 4], rigid, eff_shift, pc_snap_parent.map(|p| p.rest()), |_, c| c).0
            } else {
                still_exact
            };
            if n.input.is_some() || pinh.snap_shifted() || effective_unsnapped_offset {
                still_snapped
            } else if !snaps || snap_disabled {
                [
                    still_exact[0] + contain_shift[0],
                    still_exact[1] + contain_shift[1],
                    still_exact[2] + contain_shift[0],
                    still_exact[3] + contain_shift[1],
                ]
            } else {
                let x0 = pixel_snap::quantize_px(still_exact[0] - rigid[0]) + rigid[0] + rigid_shift[0];
                let y0 = pixel_snap::quantize_px(still_exact[1] - rigid[1]) + rigid[1] + rigid_shift[1];
                [x0, y0, x0 + (still_snapped[2] - still_snapped[0]), y0 + (still_snapped[3] - still_snapped[1])]
            }
        });
        (exact_off, still_exact, still_r)
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildPrimitivesColdCoreExt {
    fn paint_node_outer_shadows_cold(&mut self, i: usize, r: [f32; 4], w: f32, h: f32, radii: [f32; 4], o: f32, srgb: bool, k_px: f32, slant: f32, clip: [f32; 4], fade: [f32; 4], rounded: Option<([f32; 4], [f32; 4])>, pinh: &Inh, pcold_buf: Option<&InhCold>, resolved_fill: Color, fill_replace_w: f32, stuck_k: f32, focus_flat: bool, native_material: Option<f32>, wayland_blur_hole: Option<f32>, windows_blur_hole: Option<f32>, blur_hole: Option<f32>);
    fn record_native_view_for_paint_cold(&mut self, i: usize, r: [f32; 4], radii: [f32; 4], effective_opacity: f32, pinh_clip: [f32; 4], content_clip: [f32; 4], fade: [f32; 4], fade_origin: [f32; 4], vp: [f32; 4], turn_index: u32, in_open_layer: bool, isolate: bool, in_cache: bool) -> bool;
    fn build_dashed_border_cold(&self, i: usize, arg0: [f32; 2], r: [f32; 4], w: f32, h: f32, radii: [f32; 4], border: [f32; 4], border_bottom: Option<[f32; 4]>, bw: f32, blur: f32, s: f32, stroke_sc: f32, loop_value: Option<f32>, clip: [f32; 4], fade: [f32; 4]) -> Instance;
    fn paint_border_linear_gradient_cold(&mut self, i: usize, r: [f32; 4], w: f32, h: f32, radii: [f32; 4], inner: [f32; 4], inner_radii: [f32; 4], o: f32, srgb: bool, clip: [f32; 4], fade: [f32; 4]);
    fn paint_layered_fill_and_surface_cold(&mut self, a: LayeredFillArgs<'_>);
    fn maybe_record_opacity_cycle_rect_cold(&mut self, a: OpacityCycleRectArgs) -> bool;
    fn paint_focus_ring_or_outline_cold(&mut self, i: usize, is_focus_ring: bool, ol: crate::el::Outline, r: [f32; 4], w: f32, h: f32, radii: [f32; 4], s: f32, sc: f32, target_s: f32, stroke_user_sc: f32, o: f32, srgb: bool, slant: f32, clip: [f32; 4], fade: [f32; 4]);
    fn resolve_moving_to_one_grid_cold(&self, i: usize, s: f32, sc: f32, r: [f32; 4], r_exact: [f32; 4], raw_edges: [f32; 4], pinh: &Inh, pcold_buf: Option<&InhCold>, snaps: bool, snap_disabled: bool, unscaled: bool, un_snapped_offset: bool, cover_is_none: bool, snap_rest: Option<&pixel_snap::Parent>, rigid: [f32; 2], eff_shift: [f32; 2], steady: [f32; 2], contain_shift: [f32; 2], rigid_shift: [f32; 2]) -> ([f32; 2], Option<[f32; 4]>, Option<[f32; 4]>);
}