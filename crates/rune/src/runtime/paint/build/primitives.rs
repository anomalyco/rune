//! Per-node GPU primitive emission: native materials, outer and inset shadows, fills, gradients,
//! video/native surfaces, borders, effect slots, focus rings/outlines and leaf content.
use super::*;

/// Everything `RuntimeCore::paint_node_box` reads about one node's paint: its pose, clip,
/// opacity, interaction tracks and the frame's shared ranges and counters.
pub(super) struct NodePaint<'a> {
    pub(super) i: usize,
    pub(super) s: f32,
    pub(super) now: f64,
    pub(super) pinh: &'a Inh,
    pub(super) pcold: &'a InhCold,
    pub(super) r: [f32; 4],
    pub(super) r_exact: [f32; 4],
    pub(super) raw_edges: [f32; 4],
    pub(super) shape: (bool, [f32; 2], [f32; 2]),
    pub(super) radii: [f32; 4],
    pub(super) w: f32,
    pub(super) h: f32,
    pub(super) sc: f32,
    pub(super) scale_ratio: f32,
    pub(super) o: f32,
    pub(super) base_own: f32,
    pub(super) hairline_alpha: f32,
    pub(super) effective_opacity: f32,
    pub(super) base_opacity: f32,
    pub(super) draw: f32,
    pub(super) m: f32,
    pub(super) clip: [f32; 4],
    pub(super) hit_clip: [f32; 4],
    pub(super) fade: [f32; 4],
    pub(super) fade_origin: [f32; 4],
    pub(super) vp: [f32; 4],
    pub(super) pressed: f32,
    pub(super) press_to: Option<Color>,
    pub(super) loop_value: Option<f32>,
    pub(super) blur_hole: Option<f32>,
    pub(super) effect_emitted: bool,
    pub(super) cover: Option<(f32, [f32; 2])>,
    pub(super) scale_motion: ScaleMotion,
    pub(super) scale_lands_at_one: bool,
    pub(super) snap_rest: Option<&'a pixel_snap::Parent>,
    pub(super) next: Option<usize>,
    pub(super) default_ring: Option<usize>,
    pub(super) primitive_start: usize,
    pub(super) mark: u32,
    pub(super) isolate: bool,
    pub(super) in_cache: bool,
    pub(super) skip_paint: bool,
    pub(super) in_open_layer: bool,
    pub(super) loop_vis: bool,
    pub(super) gliding: bool,
    pub(super) pos_gliding: bool,
    pub(super) unscaled: bool,
    pub(super) un_snapped_offset: bool,
    pub(super) turn_index: u32,
    pub(super) direct_shape_turn: Option<(f32, [f32; 2])>,
    pub(super) caret: Option<[f32; 4]>,
    pub(super) video_clock: crate::video::Clock,
    pub(super) sel_ranges: &'a [(usize, usize, usize)],
    pub(super) mark_ranges: &'a [(usize, usize, usize)],
    pub(super) video_signature: &'a mut u64,
    pub(super) glyph_count: &'a mut usize,
}

impl RuntimeCore {
    /// Whether a `system_material` element's own box (ignoring outer box-shadow bleed) reaches
    /// into its effective clip and viewport. Inside `El::cache()`, only clips inside the cache
    /// cull here; `close_cached_layer` applies the cache's outer clip and viewport on both paint
    /// and elision so cached materials reappear if the cache later translates back into view.
    #[inline]
    fn material_box_in_view(
        &self,
        r: [f32; 4],
        clip: [f32; 4],
        hit_clip: [f32; 4],
        vp: [f32; 4],
        turn_index: u32,
        in_cache: bool,
    ) -> bool {
        if in_cache {
            if let Some(&turn) = turn_index.checked_sub(1).and_then(|k| self.paint.turn_scratch.get(k as usize)) {
                helpers::box_reaches_clip(turn.bbox(r), turn.outer_clip, NO_CLIP)
                    && helpers::box_reaches_clip(r, clip, NO_CLIP)
            } else {
                helpers::box_reaches_clip(r, clip, NO_CLIP)
            }
        } else if let Some(&turn) = turn_index.checked_sub(1).and_then(|k| self.paint.turn_scratch.get(k as usize)) {
            helpers::box_reaches_clip(turn.bbox(r), turn.outer_clip, vp)
                && helpers::box_reaches_clip(r, hit_clip, NO_CLIP)
        } else {
            helpers::box_reaches_clip(r, hit_clip, vp)
        }
    }

    #[inline(always)]
    pub(super) fn paint_node_box(&mut self, node: NodePaint<'_>) -> (Option<usize>, Option<usize>) {
        let NodePaint {
            i, s, now, pinh, pcold, r, r_exact, raw_edges, shape: (snaps, origin_pt, shape_size),
            radii, w, h, sc, scale_ratio, o, base_own, hairline_alpha, effective_opacity, base_opacity, draw, m, clip, hit_clip, fade, fade_origin,
            vp, pressed, press_to, loop_value, blur_hole, effect_emitted, cover, scale_motion, scale_lands_at_one,
            snap_rest, next, default_ring, primitive_start, mark, isolate, in_cache, skip_paint, in_open_layer,
            loop_vis, gliding, pos_gliding, unscaled, un_snapped_offset, turn_index, direct_shape_turn, caret, video_clock, sel_ranges, mark_ranges,
            video_signature, glyph_count,
        } = node;
        let turned = turn_index != 0;
        let n = &self.tree.nodes[i];
        let mut faded_slot = None;
        // Disabled styling is distributed to each authored paint leaf at build time.
        // Keep this local to emission: it neither propagates to children nor opens scopes.
        let o = o * n.vis.paint_alpha;
        let srgb = self.paint.srgb_blend;
        // Subtree blur runs once after rasterization, never on each primitive as well.
        let blur = 0.0;
        let (k_px, target_s) = (sc * s, s * scale_ratio);
        let non_scaling_strokes = n.vis.resolve_screen_units(pcold.screen_units).non_scaling_strokes && sc > 1e-6 * scale_ratio;
        let (stroke_sc, stroke_user_sc) = if non_scaling_strokes { (scale_ratio, 1.0) } else if scale_ratio == 1.0 { (sc, sc) } else { (sc, sc / scale_ratio) };
        let (native_material, wayland_candidate, material_draw) = match n.material {
            // A dimmed-out element, or one whose own box lies wholly outside its clip/viewport
            // (painted only because its box-shadow reaches into view), takes no native view and
            // does not count as a cap fallback.
            Some((material, params))
                if effective_opacity * n.vis.paint_alpha > 0.001
                    && self.material_box_in_view(r, clip, hit_clip, vp, turn_index, in_cache) =>
            {
                if in_cache || self.paint.materials.len() < self.paint.max_native_materials {
                    let radius = crate::system_material::clamp_radius(radii, w, h);
                    let continuous = n.vis_flags.continuous_corners();
                    let material_opacity = effective_opacity * n.vis.paint_alpha;
                    let draw = crate::system_material::MaterialDraw {
                        id: n.id, material, rect: [r[0], r[1], w, h], radius, continuous,
                        opacity: material_opacity, params,
                    };
                    self.paint.materials.push(draw);
                    let hole_r = if continuous { -radius } else { radius };
                    let native = self.paint.native_materials.then_some(hole_r);
                    let wayland = (!self.paint.native_materials && self.paint.wayland_blur_materials)
                        .then_some((radius, hole_r, material_opacity));
                    (native, wayland, Some((draw, hole_r)))
                } else {
                    self.paint.material_fallbacks.push(n.id);
                    (None, None, None)
                }
            }
            _ => (None, None, None),
        };
        #[cfg(not(any(test, all(target_os = "windows", feature = "windows-system-material"))))]
        let _ = material_draw;
        let stuck_k = self.stuck_shadow_alpha(i);
        let stuck_shadows: (f32, &[crate::el::Shadow]) = match &n.sticky {
            Some(s) if stuck_k > 0.0 => (stuck_k, &s.shadows),
            _ => (0.0, &[]),
        };
        // `El::focus_within_flat`: focus inside drops its own shadows and hover fill.
        let focus_flat = n.focus.flat_within && self.focus_within(i);
        let hov_v = if !focus_flat && (n.vis.tracks_hover_paint() || self.scene.store().is_animating(n.id, P_HOVER_C)) {
            self.scene.get(n.id, P_HOVER).unwrap_or(0.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let prs_v = if n.vis.tracks_press() || self.scene.store().is_animating(n.id, P_PRESS_C) {
            self.scene.get(n.id, P_PRESS).unwrap_or(0.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let (group_fill, group_border) = n.vis.cold.get().map_or((None, None), |c| (c.group_fill, c.group_border));
        let grp_v = if group_fill.is_some() || group_border.is_some() {
            group_paint_lit(&self.scene, self.kbd.focus.keyboard(), self.kbd.focus.path(), n, pinh.group)
        } else { 0.0 };
        let resolve_fill = |rest| paint_tracks::replace_color(rest, (group_fill, grp_v), (if focus_flat { None } else { n.vis.hover_fill }, hov_v), (n.vis.press_fill, prs_v));
        let mut wayland_blur_hole = None;
        let mut windows_blur_hole = None;
        #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
        let windows_candidate = (!self.paint.native_materials
            && !self.paint.wayland_blur_materials
            && self.paint.windows_acrylic_materials)
            .then_some(material_draw)
            .flatten();
        #[cfg(not(any(test, all(target_os = "windows", feature = "windows-system-material"))))]
        let windows_candidate: Option<(crate::system_material::MaterialDraw, f32)> = None;
        let (resolved_fill, fill_replace_w) = if native_material.is_some() {
            (Color::TRANSPARENT, 0.0)
        } else if let Some((radius, hole_r, material_opacity)) = wayland_candidate {
            let (resolved, w_rep) = resolve_fill(self.color(n.id, P_FILL, n.vis.fill));
            if resolved.a * o < 1.0 {
                // Translucent tint or missing fill: punch the outer-shadow interior hole and
                // add to Wayland's blur region while opacity stays at or above the threshold.
                wayland_blur_hole = Some(hole_r);
                if material_opacity >= crate::system_material::WAYLAND_BLUR_MIN_OPACITY {
                    self.paint.wayland_material_blurs.push(
                        crate::system_material::WaylandMaterialBlur {
                            rect: [r[0], r[1], w, h], radius, clip, opacity: material_opacity,
                        },
                    );
                }
            }
            (resolved, w_rep)
        } else if let Some((draw, hole_r)) = windows_candidate {
            #[cfg(not(any(test, all(target_os = "windows", feature = "windows-system-material"))))]
            let _ = draw;
            let (resolved, w_rep) = resolve_fill(self.color(n.id, P_FILL, n.vis.fill));
            if resolved.a * o < 1.0 {
                // Wayland-aligned fill rules for Windows 11 Acrylic: opaque fills stay opaque and
                // unblurred; translucent fills tint above Acrylic; empty fills paint transparent so
                // the Acrylic brush supplies the theme-aware tint.
                windows_blur_hole = Some(hole_r);
                #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
                self.paint.windows_material_draws.push(draw);
            }
            (resolved, w_rep)
        } else {
            #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
            if let Some((draw, _)) = material_draw {
                // Even before Windows Acrylic activates (Frame 1 or while effects are off), record
                // non-opaque material elements so opaque-only windows stay Idle with zero DWM/WinRT
                // calls while non-opaque materials can activate on Frame 1 or when effects return.
                if resolve_fill(self.color(n.id, P_FILL, n.vis.fill)).0.a * o < 1.0 {
                    self.paint.windows_material_draws.push(draw);
                }
            }
            let rest_fill = match n.material {
                Some(_) => self.color(n.id, P_FILL, crate::system_material::fallback_fill(n.vis.fill, self.env.system_dark)),
                None => self.color(n.id, P_FILL, n.vis.fill),
            };
            resolve_fill(rest_fill)
        };
        let has_shadows = !n.vis.shadows.is_empty() || (n.vis.shadow_outside && !stuck_shadows.1.is_empty());
        let casts = has_shadows && native_material.is_none() && wayland_blur_hole.is_none() && windows_blur_hole.is_none() && blur_hole.is_none() && (n.material.is_none() || n.vis.shadow_outside);
        let fill_a = if casts { resolved_fill.a } else { 0.0 };
        let solid = casts && fill_a >= 1.0;
        // A solid box hides the middle of its shadows (bands.rs). Dimmed (`El::dim`), translucent,
        // or `El::shadow_outside` boxes leave the middle clear like CSS `box-shadow`; plain
        // unfilled boxes keep the full rect so they can act as shadow-only glows (#596).
        let slant = n.vis.slant;
        let slant_uv = if slant != 0.0 { [slant, 0.0, 0.0, -1.0] } else { [0.0; 4] };
        let opaque = solid && o >= 1.0 && slant == 0.0 && n.vis.gradient.is_none() && n.vis.radial.is_none() && n.vis.surface.is_none();
        let see_through = casts && fill_a < 1.0 && (fill_a > 0.0 || n.vis.shadow_outside);
        let dim_hole = (slant == 0.0 && ((solid && o < 1.0) || see_through)).then(|| crate::system_material::clamp_radius(radii, w, h) * if n.vis_flags.continuous_corners() { -1.0 } else { 1.0 });
        let cast = shadow_paint::Caster {
            rect: [r[0], r[1], w, h], radii, shape: if n.vis_flags.continuous_corners() { radii.map(|v| -v) } else { radii },
            k_px, opacity: o, srgb, clip, fade, hole: native_material.or(wayland_blur_hole).or(windows_blur_hole).or(blur_hole).or(dim_hole), opaque,
        };
        for (k, sh) in n.vis.shadows.iter().chain(stuck_shadows.1).enumerate() {
            let mut c = if k >= n.vis.shadows.len() { sh.color.alpha(sh.color.a * stuck_shadows.0) }
                else if k < P_SHADOWS.len() { self.color(n.id, P_SHADOWS[k], sh.color) } else { sh.color };
            if k < n.vis.shadows.len() {
                let la = self.shadow_loop_alpha(n.id, k);
                if la != 1.0 { c = c.alpha(c.a * la); }
            }
            if c.a <= 0.0 || sh.inset || (focus_flat && k < n.vis.shadows.len()) {
                continue;
            }
            let sh = &if k < n.vis.shadows.len() { self.shadow_at(n.id, k, sh) } else { *sh };
            shadow_paint::push_shadow(&mut self.instances, sh, c, &cast);
        }
        // Shadows keep circular corners; the element's own shapes take the sign, and
        // negative radii draw continuous corners (shader.wgsl `sd_rounded`).
        let radii = if n.vis_flags.continuous_corners() { radii.map(|v| -v) } else { radii };
        let mut overlay = [0.0f32; 4];
        if let Some(c) = n.focus.highlight && self.highlight_visible(i) {
            overlay = over(premul(c, 1.0, srgb), overlay);
        }
        if let Some(c) = n.focus.fill && self.focus_ring_visible(i) {
            overlay = over(premul(c, 1.0, srgb), overlay);
        }
        if !focus_flat && (n.vis.hover().a > 0.0 || self.scene.store().is_animating(n.id, P_HOVER_C)) && hov_v > 0.0 {
            overlay = over(premul(self.color(n.id, P_HOVER_C, n.vis.hover()), hov_v, srgb), overlay);
        }
        if (n.vis.press().a > 0.0 || self.scene.store().is_animating(n.id, P_PRESS_C)) && prs_v > 0.0 {
            overlay = over(premul(self.color(n.id, P_PRESS_C, n.vis.press()), prs_v, srgb), overlay);
        }
        let layered = n.vis.gradient.is_some() || n.vis.radial.is_some() || n.vis.surface.is_some();
        let base_color = |c: Color| blend::flat_base(c, srgb, !layered && n.vis.border_width() == 0.0 && c.a * o < 1.0);
        let base = if native_material.is_some() { [0.0; 4] } else { base_color(resolved_fill) };
        let fill = if layered { base } else { over(overlay, base) }.map(|c| c * o);
        let bw = pixel_snap::line_width(n.vis.border_width() * target_s) * stroke_user_sc;
        let focus_border = n.focus.border.filter(|_| self.focus_ring_visible(i));
        let resolve_border = |rest| paint_tracks::replace_color(rest, (group_border, grp_v), (if focus_flat { None } else { n.vis.hover_border }, hov_v), (n.vis.press_border, prs_v));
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
        let store = self.scene.store();
        let springing = store.has(n.id, P_BORDER_BOTTOM)
            && (store.is_animating(n.id, P_BORDER_BOTTOM) || store.is_animating(n.id, P_BORDER));
        let border_bottom = (bw > 0.0 && focus_border.is_none() && (n.vis.border_bottom.is_some() || springing))
            .then(|| {
                let rest_bot = self.color(n.id, P_BORDER_BOTTOM, n.vis.border_bottom.unwrap_or(n.vis.border()));
                premul(resolve_border(rest_bot).0, o, srgb)
            })
            .filter(|b| (n.vis.border_bottom.is_some() && border_replace_w < 1.0) || *b != border);
        let (border_kind, border_uv) = border_bottom.map_or((KIND_RECT, [0.0; 4]), |b| (KIND_GRADIENT, b));
        let border_a = border[3].max(border_uv[3]);
        let raw_border_a = if bw > 0.0 && o > 0.0 { border_a / o } else { 0.0 };
        let mut recorded_plain_rect = false;
        // A box with zero width or height has no area to fill or border; emitting it lets
        // `sd_rounded` shade a one-pixel line at up to half strength on fractional device pixels.
        let has_area = w > 0.0 && h > 0.0;
        // A dashed ring is its own instance over the fill, which then draws without a ring.
        let dashed = n.vis.border_dash.filter(|_| has_area && bw > 0.0 && border_a > 0.0005).map(|[dash, gap]| Instance {
            rect: [r[0], r[1], w, h],
            radii,
            fill: border,
            border: border_bottom.unwrap_or(border),
            params: [bw, KIND_DASHED, blur * s, 1.0],
            uv: [dash * stroke_sc * s, gap * stroke_sc * s, n.vis.border_dash_phase * stroke_sc * s, 0.0],
            clip,
            fade: crate::render::pack_fade(fade, clip, clip),
        });
        // Per-side widths (`El::border_sides`), each snapped as `bw` is; the widest is `bw`.
        let sides = n.vis.border_sides.filter(|_| bw > 0.0).map(|ws| ws.map(|v| pixel_snap::line_width(v * target_s) * stroke_user_sc));
        let padding = sides.unwrap_or([bw; 4]);
        let (bw, border, border_kind, border_uv, border_a) =
            if n.vis.border_dash.is_some() { (0.0, [0.0; 4], KIND_RECT, [0.0; 4], 0.0) } else { (bw, border, border_kind, border_uv, border_a) };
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
        let apart = has_area && bw > 0.0 && border_a > 0.0005 && n.vis.shadows.iter().chain(stuck_shadows.1).any(|sh| sh.inset);
        // Dimmed, an opaque fill and its gradient draw as one opaque gradient, so they fade
        // together as a layer at that opacity would (CSS `opacity`), not one through the other.
        let flat = layered && o < 1.0 && base[3] >= 1.0 && n.vis.gradient.is_some();
        if layered {
            // Fill, gradient and overlays first, then the border on top, as in CSS.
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
            let stop = |c| if flat { over(premul(c, grad_keep, srgb), base).map(|v| v * o) } else { premul(c, o * grad_keep, srgb) };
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
                            let (dx, dy) = (sin, -cos);
                            let span = (dx.abs() * w + dy.abs() * h).max(1e-3);
                            ([r[0], r[1], w, h], radii, [dx / span, dy / span, 0.0, slant])
                        }
                        crate::el::GradientGeometry::Conic { center, from_angle } => {
                            let cx = center[0] * w;
                            let cy = center[1] * h;
                            let from = from_angle.rem_euclid(std::f32::consts::TAU);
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
            if let Some((surface, fit)) = &n.vis.surface {
                if let Some(pulled) = surface.pull_video(video_clock, self.frame.live.waker()) {
                    // A clip whose next picture isn't due for a while wakes the window
                    // then, instead of drawing every refresh in between.
                    let wait = pulled.due.map(|due| due.saturating_duration_since(crate::time::now()).as_secs_f64());
                    match wait {
                        Some(wait) if pulled.active && wait > crate::video::WAKE_MIN => {
                            let wake = self.clock + wait;
                            self.paint.keep.cycles.other_deadline();
                            self.motion.arm_loop_wake(wake, now + wait * self.time_scale as f64);
                        }
                        _ => self.paint.videos_active |= pulled.active,
                    }
                    *video_signature = crate::video::fold(*video_signature, pulled.generation, surface.key());
                }
                self.surfaces.push(crate::native_surface::SurfaceDraw {
                    surface: surface.clone(), fit: *fit, place: n.vis.surface_place, filter: n.vis.image_filter, before_instance: self.instances.len() as u32,
                    rect: [r[0], r[1], w, h], radii, clip, fade: crate::render::pack_fade(fade, fade_origin, clip), opacity: o,
                });
            }
            let ov = overlay.map(|c| c * o);
            if apart && ov[3] > 0.0005 {
                let mut under = border_paint::fill_under(Instance { fill: ov, ..ring }, false);
                if upright_border { under.uv = slant_uv; }
                if under.rect[2] > 0.0 && under.rect[3] > 0.0 { self.instances.push(under); }
            } else if has_area && !apart && (ov[3] > 0.0005 || border_a > 0.0005) {
                if upright_border && ov[3] > 0.0005 {
                    self.instances.push(Instance { fill: ov, border: [0.0; 4], params: [0.0, KIND_RECT, blur * s, 1.0], uv: slant_uv, ..ring });
                    self.instances.push(ring);
                } else {
                    self.instances.push(Instance { fill: ov, ..ring });
                }
            }
        } else if apart {
            if fill[3] > 0.0005 {
                let mut under = border_paint::fill_under(Instance { fill, ..ring }, true);
                if upright_border { under.uv = slant_uv; }
                if under.rect[2] > 0.0 && under.rect[3] > 0.0 { self.instances.push(under); }
            }
        } else if has_area && (fill[3] > 0.0005 || border_a > 0.0005) {
            if let Some(turn) = direct_shape_turn { crate::runtime::paint::shape::push_rotated_box(&mut self.instances, [r[0], r[1], w, h], radii, fill, border, bw, o, turn, clip, fade); }
            else if fill == [0.0; 4] && border_kind == KIND_RECT && bw > 0.0 && sides.is_none() { bands::push_ring(&mut self.instances, ring); }
            else if upright_border && fill[3] > 0.0005 {
                self.instances.push(Instance { fill, border: [0.0; 4], params: [0.0, KIND_RECT, blur * s, 1.0], uv: slant_uv, ..ring });
                self.instances.push(ring);
            } else {
                if let Some(rune_motion::LoopKind::OpacityCycle(curve)) = n.looping.as_ref().map(|l| l.kind)
                    && !self.reduced_motion && n.a11y.hidden && !next.is_some_and(|j| self.tree.nodes[j].parent() == Some(i))
                    && !isolate && !in_cache && !skip_paint && loop_vis && base_opacity > 0.0
                    && self.paint.keep.cycles.open.is_none() && !self.paint.keep.cycles.has_open_cycle()
                    && pinh.paint_opacity > 0.0 && loop_value.is_some_and(|v| v > 0.0) && n.vis.layer_opacity == 1.0
                    && n.vis.paint_alpha == 1.0 && bw == 0.0 && raw_border_a == 0.0 && overlay == [0.0; 4]
                    && !n.vis.tracks_hover_paint() && !n.vis.tracks_press() && group_fill.is_none() && group_border.is_none()
                    && self.instances.len() == primitive_start && n.text().is_none() && n.vis.icon.is_none()
                    && n.vis.grid.is_none() && n.vis.outline.is_none() && n.input.is_none()
                    && !n.vis.has_shape() && n.vis.pixels.is_none() && n.vis.web_image.is_none() && n.vis.effect.is_none()
                    && n.vis.backdrop_blur == 0.0 && n.material.is_none() && n.native_view.is_none()
                    && n.vis.cold.get().is_none_or(|c| c.shader.is_none() && c.mask.is_none() && c.motion_blur.is_none()) && !n.vis_flags.cache()
                    && n.vis.shadows.is_empty() && n.handlers.get().is_none() && n.focus.get().is_none()
                    && !n.vis_flags.hit() && !turned && cover.is_none() && n.help.is_none()
                    && n.sticky.is_none() && n.scroll.is_none()
                    && let Some((min_stop, _)) = paint_keep::cycle::valid_stops(curve)
                    && base_opacity * min_stop > 0.001
                    && base_own * pinh.paint_opacity * min_stop > 0.001
                    && base[3] * (base_own * pinh.paint_opacity * hairline_alpha) * min_stop > 0.0005
                {
                    let paint_scale = base_own * pinh.paint_opacity;
                    self.paint.keep.cycles.record(i, self.instances.len(), curve, (base, paint_scale * hairline_alpha, base_opacity, paint_scale), ring.rect);
                    recorded_plain_rect = true;
                }
                self.instances.push(Instance { fill, ..ring });
            }
        }
        // Inset shadows draw inside the border (CSS's padding box), under it.
        let (inner, inner_radii) = border_paint::inset_box([r[0], r[1], w, h], radii, padding);
        if inner[2] > 0.0 && inner[3] > 0.0 {
            for (k, sh) in n.vis.shadows.iter().chain(stuck_shadows.1).enumerate() {
                if !sh.inset || (focus_flat && k < n.vis.shadows.len()) {
                    continue;
                }
                let mut c = if k >= n.vis.shadows.len() { sh.color.alpha(sh.color.a * stuck_shadows.0) }
                    else if k < P_SHADOWS.len() { self.color(n.id, P_SHADOWS[k], sh.color) } else { sh.color };
                if k < n.vis.shadows.len() {
                    let la = self.shadow_loop_alpha(n.id, k);
                    if la != 1.0 { c = c.alpha(c.a * la); }
                }
                if c.a <= 0.0 {
                    continue;
                }
                let sh = &if k < n.vis.shadows.len() { self.shadow_at(n.id, k, sh) } else { *sh };
                self.instances.push(border_paint::inset_shadow(sh, premul(c, o, srgb), (inner, inner_radii), k_px, clip, fade));
            }
        }
        if apart {
            if sides.is_none() && border_kind == KIND_RECT { bands::push_ring(&mut self.instances, ring); } else { self.instances.push(ring); }
        }
        self.instances.extend(dashed);
        if !effect_emitted && let Some(effect) = n.vis.effect {
            let fade = crate::render::pack_fade(fade, clip, clip);
            let before_effect = self.instances.len();
            faded_slot = paint_slots::push_effect(&mut self.instances, (effect, mark), ([r[0], r[1], w, h], radii, clip, fade), (s, sc), o, slant);
            if self.instances.len() > before_effect {
                self.paint.has_compositor_markers = true;
            }
        }
        let focus_ring = self.node_focus_ring(i, default_ring);
        if let Some(ol) = focus_ring.or(n.vis.outline) {
            let c = if focus_ring.is_some() { ol.color } else { self.color(n.id, P_OUTLINE, ol.color) };
            let ow = pixel_snap::line_width(ol.width * target_s) * stroke_user_sc;
            let g = pixel_snap::line_width(ol.offset * target_s) * stroke_user_sc + ow;
            let ring_radii = match (focus_ring.is_some(), n.focus.ring_radius) {
                (true, Some(rr)) => {
                    let rr = rr * s * sc;
                    [if n.vis_flags.continuous_corners() && rr > 0.0 { -rr } else { rr }; 4]
                }
                _ => radii.map(|v| if v != 0.0 { v + g.copysign(v) } else { 0.0 }),
            };
            if c.a > 0.0 && ol.width > 0.0 {
                let (gx, ol_uv) = if slant != 0.0 && h > 0.0 {
                    let t = slant.clamp(-(w / h), w / h);
                    (g * ((1.0 + t * t).sqrt() + t.abs()), [t, 0.0, 0.0, -1.0])
                } else { (g, [0.0; 4]) };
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
        let content_clip = if n.collapsing() && !n.clips_both_axes() {
            intersect(clip, r)
        } else {
            clip
        };
        let has_web_image = n.vis.cold.get().is_some_and(|c| c.web_image.is_some());
        let has_native_view = n.cold.get().is_some_and(|c| c.native_view.is_some());
        let web_border_inset = if border_a > 0.0005 || dashed.is_some() { padding } else { [0.0; 4] };
        let rot_has_children = next.is_some_and(|j| self.tree.nodes[j].parent() == Some(i));
        let rot_in_layer = !rot_has_children && (isolate || in_cache || skip_paint || turned);
        let rot_eligible = !rot_has_children
            && !rot_in_layer
            && loop_vis && base_opacity >= 1.0 / 255.0
            && cover.is_none()
            && n.handlers.get().is_none() && n.focus.get().is_none()
            && !n.vis_flags.hit() && n.help.is_none();
        let rigid = [pixel_snap::quantize_px(pinh.rigid[0] * s), scroll_pose::quantize_rigid_y(pinh.rigid[1], pcold.scroll_rigid_err, pcold.snap_phase, pcold.snap_phase_err, s)];
        let snap_disabled = pinh.snap_off() || n.vis_flags.no_pixel_snap();
        let moving_to_one = scale_motion == ScaleMotion::Moving && scale_lands_at_one && (pcold.still.0 - 1.0).abs() <= 1e-5;
        let contain_px = pcold.snap_contain.map(|v| v * s);
        let contain_shift = [(contain_px[0] + 0.5).floor() - contain_px[0], (contain_px[1] + 0.5).floor() - contain_px[1]];
        let steady = pcold.snap_steady.map(|v| pixel_snap::quantize_px(v * s));
        let rigid_shift: [f32; 2] = core::array::from_fn(|a| {
            let (rg, st) = (rigid[a], steady[a]);
            ((rg + 0.5).floor() - rg) - ((st + 0.5).floor() - st) + contain_shift[a]
        });
        // A node's own `El::offset` stays unsnapped only while its ancestor scale differs from 1;
        // once `sc -> 1.0` lands, `build` snaps it by `offset_delta_px(target)` and clears
        // `un_snapped_offset`. Carry that delta through the transient `moving_to_one` window.
        let own_off_will_snap = if moving_to_one
            && un_snapped_offset
            && snaps
            && !snap_disabled
            && n.above.is_none()
            && n.looping.is_none()
            && let Some(off_now) = self.scene.get(n.id, prop::OFFSET)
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
                // Inside a transient scale animation settling to 1.0 whose `l.near` / `l.to`
                // snaps `r` toward the grid before `|sc - 1| <= 1e-5`, keep text on the same
                // 1/64-quantised exact origin that `at_rest` + `exact_off` produces once unscaled.
                None if snaps && moving_to_one => {
                    let off_d = own_off_will_snap.unwrap_or([0.0; 2]);
                    core::array::from_fn(|a| {
                        let q = pixel_snap::quantize_px(r_exact[a] + off_d[a] - rigid[a]) + rigid[a];
                        q - r[a] + rigid_shift[a]
                    })
                }
                None => contain_shift,
            }
        };
        let has_leaf = n.text().is_some() || n.vis.icon.is_some() || n.vis.cold.get().is_some_and(|c| c.shape.is_some() || c.shape_builder.is_some());
        let still_exact = (moving_to_one && cover.is_none() && has_leaf).then(|| {
            let (_, sa, sat) = pcold.still;
            if (sc - 1.0).abs() <= 1e-5 && pcold.anchor == sa && pcold.anchor_to == sat && own_off_will_snap.is_none() {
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
                let mut od = if n.above.is_none() { pcold.snap_offset } else { [0.0; 2] };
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
                pixel_snap::snap(still_exact, [0.0; 4], rigid, pcold.snap_parent.map(|p| p.rest()), |_, c| c).0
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
        let content_start = self.instances.len();
        let icon_start = self.paint.keep.cycles.icons.len();
        let leaf_cycle_eligible = !recorded_plain_rect && !rot_has_children && !isolate && !in_cache
            && !skip_paint && loop_vis && !turned && cover.is_none() && !layered && !apart
            && focus_ring.is_none() && overlay == [0.0; 4];
        let text_start = self.paint_content(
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
                rigid,
                snaps,
                radii,
                sc, stroke_sc,
                o,
                draw,
                clip: content_clip,
                fade,
                group: pinh.group,
                pressed,
                press_to,
                loop_value,
                cover,
                scale_motion,
                rest: pcold.still.0,
                still_exact,
                still_r,
                moving_to_one,
                gliding,
                pos_gliding,
                rot_in_layer,
                rot_eligible,
                caret,
                shown: if !turned && !in_cache { [content_clip[1].max(vp[1] - m), content_clip[3].min(vp[3] + m)] } else { [content_clip[1], content_clip[3]] },
                shown_x: if !turned && !in_cache { [content_clip[0].max(vp[0] - m), content_clip[2].min(vp[2] + m)] } else { [content_clip[0], content_clip[2]] },
            },
            sel_ranges,
            mark_ranges,
            glyph_count,
        );
        if !recorded_plain_rect && self.wants_leaf_opacity_slot(i) {
            self.maybe_record_leaf_cycle(paint_keep::cycle::LeafCycleInfo {
                node: i,
                primitive_start,
                content_start,
                icon_start,
                o,
                base_own,
                base_opacity,
                pinh_paint_opacity: pinh.paint_opacity,
                hairline_alpha,
                loop_value,
                has_area,
                fill_base: base,
                border_base_a: raw_border_a,
                eligible: leaf_cycle_eligible,
            });
        }
        if self.tree.nodes[i].vis.cold.get().is_some_and(|c| c.dot_cycle.is_some()) {
            self.paint_dot_cycle(paint_keep::cycle::dot_cycle::DotCyclePaint { i, r, w, h, sc, o, hairline_alpha, effective_opacity, base_opacity, pinh, pcold, content_clip, fade, vp, mark, isolate, in_cache, skip_paint, in_open_layer, loop_vis, turn_index, direct_shape_turn, cover });
        }
        if has_web_image {
            self.record_web_image(i, r, radii, web_border_inset, effective_opacity, pinh.clip, content_clip, turn_index);
        }
        if has_native_view {
            let turned_clip = turn_index.checked_sub(1).and_then(|k| self.paint.turn_scratch.get(k as usize)).map(|t| (t.bbox(r), t.outer_clip));
            self.record_native_view_draw(i, r, radii, effective_opacity, pinh.clip, content_clip, vp, turned_clip);
        }
        if self.paint.paint_rank.is_some() && !in_cache && !skip_paint && unscaled && !turned && cover.is_none() && self.tree.nodes[i].vis.cold.get().is_none_or(|c| c.growth_card.is_none()) { self.record_pixel_probe(i, raw_edges.map(|v| v * s), r, content_start); }
        (faded_slot, text_start)
    }
}

#[cfg(test)]
#[path = "primitives_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "group_paint_tests.rs"]
mod group_paint_tests;

#[cfg(test)]
#[path = "slant_tests.rs"]
mod slant_tests;

#[cfg(test)]
#[path = "shadow_outside_tests.rs"]
mod shadow_outside_tests;
