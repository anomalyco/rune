//! Paint-order surface occlusion queries (`Runtime::drawn_above`).
//!
//! Walks presented elements strictly after a target element's subtree in the frame's true paint
//! order (`PaintState::layer_paint_order`, accounting for `El::raise`, `El::paint_order`, sticky
//! headers/footers, anchored overlays, and matched flights), followed by any painted `El::help`
//! tooltips and the active in-app drag preview.

use super::*;

/// Minimum effective element opacity required for a node to emit into the frame (mirrors
/// `paint/build.rs`).
const ALPHA_EPS: f32 = 0.001;
/// Minimum surface alpha required for a fill or gradient stop to be considered visible (mirrors
/// `paint/build/primitives.rs`).
const SURFACE_ALPHA_EPS: f32 = 0.0005;
/// Opacity threshold at or above which a surface is considered fully opaque.
const OPAQUE_ALPHA: f32 = 0.999;
/// Tolerance in view points when deciding whether an ancestor clip trimmed an occluder's edge.
const CLIP_EDGE_EPS: f32 = 0.01;
/// Conservative circular-radius multiplier enclosing Apple's G2 continuous corner lead-in
/// (~1.528665 * r). Used only for internal opaque-descendant culling; `Occluder::radii` always
/// reports the actual corner radii.
const CONTINUOUS_CORNER_INFLATE: f32 = 1.53;
/// Cap on tracked opaque covers so culling stays bounded `O(n)` even on pathological trees.
const MAX_OPAQUE_COVERS: usize = 64;

/// One visible surface drawn on top of a target element on the last built frame, returned in
/// paint order (back-to-front) by [`Runtime::drawn_above`].
///
/// Designed for apps that place a host view over Rune's canvas — such as a DOM `<iframe>` on web
/// or a native web view — so they can cut out opaque overlays (menus, dialogs, popovers, toasts,
/// tooltips, drag previews) and tint under translucent ones (scrims, backdrop blurs, fading
/// overlays) without maintaining a parallel list of overlay bounds.
///
/// Coordinates and corner radii are in **view points** (matching [`Runtime::presented`] and
/// [`Runtime::elements`]). Convert `rect` to window / CSS points with [`Runtime::to_window`] and
/// scale `radii` by [`Runtime::zoom`] when page zoom is active.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct Occluder {
    /// Visible rect `[x, y, width, height]` of the occluding surface in view points, clipped to
    /// its own ancestors' clips and the viewport. Intentionally **not** intersected with the
    /// target element's rect so rounded corners stay accurate when an overlay straddles the
    /// target's edge.
    pub rect: [f32; 4],
    /// Corner radii `[top_left, top_right, bottom_right, bottom_left]` in view points, scaled and
    /// clamped to half of the shorter side. Corners adjoining an edge trimmed by an ancestor clip
    /// or the viewport edge are zeroed, as are corners of rotated bounding boxes.
    pub radii: [f32; 4],
    /// Effective opacity of the occluding surface in `0.0..=1.0`, including element opacity,
    /// ancestor opacities, [`El::layer_opacity`], and disabled paint dimming.
    pub alpha: f32,
    /// Resolved straight-alpha fill colour (in linear sRGB, with `color.a == alpha`) when the
    /// occluder is a uniform solid or translucent fill (scrim, menu surface, dialog, toast,
    /// tooltip, or fallback system material), or `None` for non-uniform surfaces (gradients,
    /// images, video/native surfaces, custom shaders, effect slots, terminal grids, native
    /// vibrancy materials, or unbacked `backdrop_blur`).
    pub color: Option<Color>,
}

impl Occluder {
    #[doc(hidden)]
    #[inline]
    pub const fn from_parts(rect: [f32; 4], radii: [f32; 4], alpha: f32, color: Option<Color>) -> Self {
        Self { rect, radii, alpha, color }
    }

    /// Returns `true` when this surface's effective opacity is fully opaque (`alpha >= 0.999`),
    /// suitable for cutting out of an overlaid host view rather than tinting it.
    #[inline]
    pub fn is_opaque(&self) -> bool {
        self.alpha >= OPAQUE_ALPHA
    }
}

/// Converts a tooltip background quad painted by `draw_tooltip` (device pixels) into an
/// unclipped view-point [`Occluder`].
#[inline]
#[doc(hidden)] pub fn tooltip_occluder(
    rect_px: [f32; 4],
    radius_pt: f32,
    fill: Color,
    alpha: f32,
    scale: f32,
) -> Option<Occluder> {
    if !scale.is_finite() || scale <= 0.0 || !fill.a.is_finite() || !alpha.is_finite() {
        return None;
    }
    let eff_a = (fill.a * alpha).clamp(0.0, 1.0);
    if eff_a <= SURFACE_ALPHA_EPS {
        return None;
    }
    let rect = [rect_px[0] / scale, rect_px[1] / scale, rect_px[2] / scale, rect_px[3] / scale];
    if !rect.iter().all(|v| v.is_finite()) || rect[2] <= 0.0 || rect[3] <= 0.0 {
        return None;
    }
    let rad = sanitize_radius(radius_pt).min(rect[2].min(rect[3]) * 0.5);
    Some(Occluder {
        rect,
        radii: [rad; 4],
        alpha: eff_a,
        color: Some(Color { a: eff_a, ..fill }),
    })
}

#[inline]
fn sanitize_radius(r: f32) -> f32 {
    if r.is_finite() { r.abs() } else { 0.0 }
}

#[inline]
fn edges_of(rect: [f32; 4]) -> [f32; 4] {
    [rect[0], rect[1], rect[0] + rect[2], rect[1] + rect[3]]
}

#[inline]
fn edges_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] < b[2] && a[2] > b[0] && a[1] < b[3] && a[3] > b[1]
}

/// Adjusts `raw_radii` after clipping `unclipped` edges down to `vis` edges: any corner adjoining
/// a trimmed edge becomes square (`0.0`), and surviving corners clamp to half the visible span.
#[inline]
fn clip_radii(unclipped: [f32; 4], vis: [f32; 4], raw_radii: [f32; 4]) -> [f32; 4] {
    let clip_l = vis[0] > unclipped[0] + CLIP_EDGE_EPS;
    let clip_t = vis[1] > unclipped[1] + CLIP_EDGE_EPS;
    let clip_r = vis[2] < unclipped[2] - CLIP_EDGE_EPS;
    let clip_b = vis[3] < unclipped[3] - CLIP_EDGE_EPS;
    let half = ((vis[2] - vis[0]).min(vis[3] - vis[1]) * 0.5).max(0.0);
    [
        if clip_l || clip_t { 0.0 } else { raw_radii[0].min(half) },
        if clip_r || clip_t { 0.0 } else { raw_radii[1].min(half) },
        if clip_r || clip_b { 0.0 } else { raw_radii[2].min(half) },
        if clip_l || clip_b { 0.0 } else { raw_radii[3].min(half) },
    ]
}

/// Whether `inner`'s circular corner arc lies completely inside `outer`'s circular corner arc,
/// given non-negative edge insets `(inset_x, inset_y)` from `outer` to `inner`.
#[inline]
fn corner_contained(ra: f32, rb: f32, inset_x: f32, inset_y: f32) -> bool {
    if ra <= 0.0 || inset_x >= ra || inset_y >= ra {
        return true;
    }
    // A larger inner corner radius only removes corner area (R(box, r2) ⊆ R(box, r1) for r2 >= r1).
    let rb_eff = rb.max(0.0).min(ra);
    let limit = ra - rb_eff;
    let dx = (limit - inset_x).max(0.0);
    let dy = (limit - inset_y).max(0.0);
    dx * dx + dy * dy <= limit * limit + 1e-4
}

/// Returns `true` when rounded rectangle `(inner_edges, inner_radii)` lies completely inside
/// rounded rectangle `(outer_edges, outer_radii)`.
#[inline]
#[doc(hidden)] pub fn rounded_rect_contains(
    outer_edges: [f32; 4],
    outer_radii: [f32; 4],
    inner_edges: [f32; 4],
    inner_radii: [f32; 4],
) -> bool {
    let eps = 1e-4;
    if inner_edges[0] < outer_edges[0] - eps
        || inner_edges[1] < outer_edges[1] - eps
        || inner_edges[2] > outer_edges[2] + eps
        || inner_edges[3] > outer_edges[3] + eps
    {
        return false;
    }
    let il = (inner_edges[0] - outer_edges[0]).max(0.0);
    let it = (inner_edges[1] - outer_edges[1]).max(0.0);
    let ir = (outer_edges[2] - inner_edges[2]).max(0.0);
    let ib = (outer_edges[3] - inner_edges[3]).max(0.0);
    corner_contained(outer_radii[0], inner_radii[0], il, it)
        && corner_contained(outer_radii[1], inner_radii[1], ir, it)
        && corner_contained(outer_radii[2], inner_radii[2], ir, ib)
        && corner_contained(outer_radii[3], inner_radii[3], il, ib)
}

#[inline]
fn covered_by(covers: &[([f32; 4], [f32; 4])], edges: [f32; 4], radii: [f32; 4]) -> bool {
    covers.iter().any(|&(ce, cr)| rounded_rect_contains(ce, cr, edges, radii))
}

#[inline]
fn push_cover(covers: &mut Vec<([f32; 4], [f32; 4])>, edges: [f32; 4], radii: [f32; 4]) {
    if covers.len() < MAX_OPAQUE_COVERS {
        covers.push((edges, radii));
    }
}

/// Straight-alpha Porter-Duff `source-over` in linear sRGB.
#[inline]
fn color_over(src: Color, dst: Color) -> Color {
    let sa = if src.a.is_finite() { src.a.clamp(0.0, 1.0) } else { 0.0 };
    if sa <= 0.0 {
        return dst;
    }
    let da = if dst.a.is_finite() { dst.a.clamp(0.0, 1.0) } else { 0.0 };
    if sa >= 1.0 || da <= 0.0 {
        return Color { r: src.r, g: src.g, b: src.b, a: sa };
    }
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 1e-6 {
        return Color::TRANSPARENT;
    }
    let inv = 1.0 / out_a;
    Color {
        r: (src.r * sa + dst.r * da * (1.0 - sa)) * inv,
        g: (src.g * sa + dst.g * da * (1.0 - sa)) * inv,
        b: (src.b * sa + dst.b * da * (1.0 - sa)) * inv,
        a: out_a.clamp(0.0, 1.0),
    }
}

#[inline]
fn alpha_over(top: f32, bottom: f32) -> f32 {
    let t = top.clamp(0.0, 1.0);
    let b = bottom.clamp(0.0, 1.0);
    (t + b * (1.0 - t)).clamp(0.0, 1.0)
}

#[inline]
fn clip_occluder_to_viewport(occ: Occluder, vp: [f32; 4]) -> Option<Occluder> {
    let raw = edges_of(occ.rect);
    let vis = intersect(raw, vp);
    if !vis.iter().all(|v| v.is_finite()) || vis[2] <= vis[0] || vis[3] <= vis[1] {
        return None;
    }
    Some(Occluder {
        rect: [vis[0], vis[1], vis[2] - vis[0], vis[3] - vis[1]],
        radii: clip_radii(raw, vis, occ.radii),
        alpha: occ.alpha,
        color: occ.color,
    })
}

struct NodeVisibleBox {
    unclipped: [f32; 4],
    vis: [f32; 4],
    sc: f32,
    turned: bool,
}

impl RuntimeCore {
    /// Visible surface occluders drawn on top of `key` on the last built frame, in paint order
    /// (back-to-front) and view points.
    ///
    /// Resolves `key` with the same selector rules as [`RuntimeCore::presented`]. Returns an
    /// empty `Vec` when `key` is missing, empty, unmounted, not yet painted, has zero or
    /// non-finite size, or is completely clipped outside its ancestors' clips and the viewport.
    ///
    /// Includes element-level filled surfaces strictly after `key` in paint order and outside
    /// `key`'s subtree (fills, gradients, images, video/native surfaces, `backdrop_blur`,
    /// `system_material`, `effect`, custom shaders, and terminal grids), skipping transparent
    /// containers, text glyphs, icons, borders, outlines, and box shadows. Also appends any
    /// painted built-in [`El::help`] tooltip (including a fading-out tooltip) and any active
    /// in-app drag preview that overlaps `key`.
    ///
    /// Surfaces wholly contained within an already-emitted solid opaque occluder's rounded bounds
    /// are omitted to keep the returned list compact.
    pub fn drawn_above(&self, key: &str) -> Vec<Occluder> {
        if key.is_empty() {
            return Vec::new();
        }
        let vp = [0.0, 0.0, self.viewport.0.max(0.0), self.viewport.1.max(0.0)];
        if !vp[2].is_finite() || !vp[3].is_finite() || vp[2] <= 0.0 || vp[3] <= 0.0 {
            return Vec::new();
        }
        let Some(target_idx) = self.presented_index(key) else {
            return Vec::new();
        };
        let Some(target_p) = self.scene_presented_at(target_idx, self.tree.node(target_idx).id) else {
            return Vec::new();
        };
        let Some(target_box) = self.node_visible_box(target_idx, &target_p, vp, true) else {
            return Vec::new();
        };
        self.drawn_above_node(target_idx, target_box.vis)
    }

    /// Paint-order surface occluders drawn strictly above node `target_idx` that intersect its
    /// visible view-point bounds `target_vis` (`[x0, y0, x1, y1]`), including `El::help` tooltips
    /// and any active in-app drag preview.
    #[doc(hidden)] pub fn drawn_above_node(
        &self,
        target_idx: usize,
        target_vis: [f32; 4],
    ) -> Vec<Occluder> {
        self.drawn_above_node_with_descendants(target_idx, target_vis, false)
    }

    /// Like [`Self::drawn_above_node`], optionally including descendants of `target_idx` that
    /// paint on top of it (needed for [`crate::NativeViewPlacement::Under`] hosts so child Rune
    /// controls painted over the native view generate hit-test cutouts).
    #[doc(hidden)] pub fn drawn_above_node_with_descendants(
        &self,
        target_idx: usize,
        target_vis: [f32; 4],
        include_descendants: bool,
    ) -> Vec<Occluder> {
        let vp = [0.0, 0.0, self.viewport.0.max(0.0), self.viewport.1.max(0.0)];
        if !vp[2].is_finite() || !vp[3].is_finite() || vp[2] <= 0.0 || vp[3] <= 0.0 {
            return Vec::new();
        }
        if !target_vis.iter().all(|v| v.is_finite())
            || target_vis[2] <= target_vis[0]
            || target_vis[3] <= target_vis[1]
        {
            return Vec::new();
        }
        let order = self.paint.layer_paint_order();
        let fallback: Vec<usize> = if order.is_empty() {
            self.tree.walk_present().chain(self.tree.exiting_slots()).collect()
        } else {
            Vec::new()
        };
        let count = if order.is_empty() { fallback.len() } else { order.len() };
        let at = |k: usize| if order.is_empty() { fallback[k] } else { order[k] as usize };
        let Some(target_pos) = (0..count).find(|&k| at(k) == target_idx) else {
            return Vec::new();
        };

        let mut out = Vec::new();
        let mut opaque_covers: Vec<([f32; 4], [f32; 4])> = Vec::new();

        for k in (target_pos + 1)..count {
            let i = at(k);
            if !self.tree.is_alive(i)
                || (!include_descendants && self.tree.contains_descendant(target_idx, i))
                || self.subtree_unmounted(i)
            {
                continue;
            }
            let Some((occ, cull_radii)) = self.node_occluder(i, vp, true) else {
                continue;
            };
            let edges = edges_of(occ.rect);
            if !edges_overlap(edges, target_vis) {
                continue;
            }
            if covered_by(&opaque_covers, edges, occ.radii) {
                continue;
            }
            if let Some(cr) = cull_radii {
                push_cover(&mut opaque_covers, edges, cr);
            }
            out.push(occ);
        }

        // Built-in `El::help` tooltips (leaving fade-out first, then active tooltip) paint after
        // all tree nodes in `finish_paint_frame`.
        for raw in self.pointer.help_occluders().iter().flatten().copied() {
            let Some(occ) = clip_occluder_to_viewport(raw, vp) else {
                continue;
            };
            let edges = edges_of(occ.rect);
            if !edges_overlap(edges, target_vis) || covered_by(&opaque_covers, edges, occ.radii) {
                continue;
            }
            if occ.is_opaque() {
                push_cover(&mut opaque_covers, edges, occ.radii);
            }
            out.push(occ);
        }

        // Active in-app drag preview paints last (above tooltips).
        for &occ in self.pointer.app_drag.preview.drawn_occluders() {
            let edges = edges_of(occ.rect);
            if !edges_overlap(edges, target_vis) || covered_by(&opaque_covers, edges, occ.radii) {
                continue;
            }
            if occ.is_opaque() {
                push_cover(&mut opaque_covers, edges, occ.radii);
            }
            out.push(occ);
        }

        out
    }

    /// Collects visible surface occluders for the currently swapped-in in-app drag preview tree
    /// right after `paint_preview_nodes` finishes, scaling each entry's opacity by the preview's
    /// outer layer `preview_opacity`.
    #[doc(hidden)] pub fn collect_preview_occluders(&self, preview_opacity: f32) -> Vec<Occluder> {
        if !preview_opacity.is_finite() || preview_opacity <= ALPHA_EPS {
            return Vec::new();
        }
        let vp = [0.0, 0.0, self.viewport.0.max(0.0), self.viewport.1.max(0.0)];
        if !vp[2].is_finite() || !vp[3].is_finite() || vp[2] <= 0.0 || vp[3] <= 0.0 {
            return Vec::new();
        }
        let layer_o = preview_opacity.clamp(0.0, 1.0);
        let mut out = Vec::new();
        // Cull inside the preview's isolated outer opacity layer using pre-layer opacity so a
        // solid dragged card at opacity 0.85 collapses its inner children into one occluder.
        let mut local_covers: Vec<([f32; 4], [f32; 4])> = Vec::new();
        for i in self.tree.walk_present().chain(self.tree.exiting_slots()) {
            let Some((mut occ, cull_radii)) = self.node_occluder(i, vp, false) else {
                continue;
            };
            let edges = edges_of(occ.rect);
            if covered_by(&local_covers, edges, occ.radii) {
                continue;
            }
            if let Some(cr) = cull_radii {
                push_cover(&mut local_covers, edges, cr);
            }
            let scaled_a = (occ.alpha * layer_o).clamp(0.0, 1.0);
            if scaled_a <= SURFACE_ALPHA_EPS {
                continue;
            }
            occ.alpha = scaled_a;
            if let Some(c) = occ.color.as_mut() {
                c.a = scaled_a;
            }
            out.push(occ);
        }
        out
    }

    fn node_visible_box(
        &self,
        i: usize,
        p: &rune_motion::Presented,
        vp: [f32; 4],
        apply_spatial: bool,
    ) -> Option<NodeVisibleBox> {
        let s = self.env.scale;
        if !s.is_finite() || s <= 0.0 {
            return None;
        }
        let n = self.tree.get_node(i)?;
        let h = *self.paint.inh_scratch.get(i)?;
        if h.anchor_hidden() {
            return None;
        }
        let d = *self.paint.drawn.get(i)?;
        if !d.iter().all(|v| v.is_finite()) || d[2] <= 0.0 || d[3] <= 0.0 {
            return None;
        }
        let d = if apply_spatial { self.spatial_offset_xywh(i, d) } else { d };
        let sc = self.paint.drawn_scale_at(i).max(0.0);
        let h_turn = self.paint.inh_mod_of(&h).turn;
        let turned = h_turn != 0;
        let unclipped = [d[0], d[1], d[0] + d[2], d[1] + d[3]];
        let is_lifted_flight = self.motion.flying.iter().any(|f| f.0 == n.id)
            && !(n.vis.flight_in_place && !self.motion.launches().launched(n.id));
        let mut clip = if is_lifted_flight {
            if self.motion.launches().flying(n.id) {
                self.presented_node_clip_px(i, d[1])
            } else {
                self.motion.flight_clips().drawn_px(n.id, s).unwrap_or(NO_CLIP)
            }
        } else {
            let c = self.screen_clip_of_parent(n.parent());
            if apply_spatial { super::spatial_clip_px_from(&self.paint, i, c) } else { c }
        }
        .map(|v| v / s);

        if !turned && !p.mask.is_none() {
            let ins = p.mask.inset.0.map(|v| v * sc);
            clip = intersect(clip, [
                unclipped[0] + ins[0],
                unclipped[1] + ins[1],
                unclipped[2] - ins[2],
                unclipped[3] - ins[3],
            ]);
        }

        let mut raw_edges = unclipped;
        if turned
            && let Some(&t) = h_turn.checked_sub(1).and_then(|k| self.paint.turn_scratch.get(k as usize))
        {
            if let Some(&(b, _)) = self.paint.unturned_drawn.get(i) {
                let lc = n
                    .parent()
                    .filter(|&pi| self.paint.inh_scratch.get(pi).is_some_and(|ph| self.paint.inh_mod_of(ph).turn == h_turn))
                    .and_then(|pi| self.paint.unturned_drawn.get(pi))
                    .map_or(NO_CLIP, |u| u.1)
                    .map(|v| v / s);
                let shown_local = intersect(b, lc);
                if shown_local[2] <= shown_local[0] || shown_local[3] <= shown_local[1] {
                    return None;
                }
                raw_edges = t.bbox(shown_local.map(|v| v * s)).map(|v| v / s);
            }
            clip = intersect(clip, t.outer_clip.map(|v| v / s));
        }

        let vis = intersect(intersect(raw_edges, clip), vp);
        if !vis.iter().all(|v| v.is_finite()) || vis[2] <= vis[0] || vis[3] <= vis[1] {
            return None;
        }
        Some(NodeVisibleBox { unclipped, vis, sc, turned })
    }

    /// Computes the surface occluder for node `i`, if it paints a visible filled surface, along
    /// with conservative opaque culling radii when it safely hides anything drawn behind/inside
    /// its rounded rectangle.
    fn node_occluder(&self, i: usize, vp: [f32; 4], apply_spatial: bool) -> Option<(Occluder, Option<[f32; 4]>)> {
        let n = self.tree.get_node(i)?;
        if !n.vis.occludes() {
            return None;
        }
        let p = self.scene_presented_at(i, n.id)?;
        let h = *self.paint.inh_scratch.get(i)?;
        let o = (h.opacity * self.tree.effective_layer_opacity(i) * n.vis.paint_alpha).clamp(0.0, 1.0);
        if !o.is_finite() || o <= ALPHA_EPS {
            return None;
        }
        let vbox = self.node_visible_box(i, &p, vp, apply_spatial)?;
        let (alpha, color, surface_opaque, resolved_radii) = self.resolve_node_surface(i, n, o, p.radius.0)?;

        let uw = (vbox.unclipped[2] - vbox.unclipped[0]).max(0.0);
        let uh = (vbox.unclipped[3] - vbox.unclipped[1]).max(0.0);
        let raw_half = uw.min(uh) * 0.5;
        let radii = if vbox.turned {
            [0.0; 4]
        } else {
            let raw = resolved_radii.map(|v| (sanitize_radius(v) * vbox.sc).min(raw_half));
            clip_radii(vbox.unclipped, vbox.vis, raw)
        };
        let rect = [
            vbox.vis[0],
            vbox.vis[1],
            vbox.vis[2] - vbox.vis[0],
            vbox.vis[3] - vbox.vis[1],
        ];
        let parent_fade = n
            .parent()
            .and_then(|pi| self.paint.inh_scratch.get(pi))
            .map_or([0.0; 4], |ph| self.paint.inh_cold_of(ph).fade);
        let mask_feathered = !p.mask.is_none() && p.mask.feather.0 != [0.0; 4];
        let blur = self.paint.inh_cold_of(&h).blur;
        let has_row_mask = self.paint.row_mask.get(i).copied().unwrap_or(-1.0) >= 0.0;
        let solid_geom = surface_opaque
            && !vbox.turned
            && n.vis.slant == 0.0
            && n.vis.cutouts.is_empty()
            && n.vis.cold.get().is_none_or(|c| c.mask.is_none() && c.motion_blur.is_none() && c.render_effect.is_none() && c.blend_mode.is_normal())
            && blur <= 0.0
            && parent_fade == [0.0; 4]
            && !mask_feathered
            && !has_row_mask;
        let cull_radii = solid_geom.then(|| {
            if n.vis_flags.continuous_corners() {
                let vis_half = rect[2].min(rect[3]) * 0.5;
                radii.map(|r| (r * CONTINUOUS_CORNER_INFLATE).min(vis_half))
            } else {
                radii
            }
        });
        Some((Occluder { rect, radii, alpha, color }, cull_radii))
    }

    /// Resolves `(alpha, color, solid_opaque_across_box)` for node `i`'s painted surface,
    /// mirroring `paint/build/primitives.rs`. Returns `None` for transparent containers, text-only
    /// leaves, icons, borders, outlines, and shadows.
    fn resolve_node_surface(&self, i: usize, n: &Node, o: f32, rest_radii: [f32; 4]) -> Option<(f32, Option<Color>, bool, [f32; 4])> {
        let store = self.scene.store();
        #[cfg(any(any(test, feature = "test-helpers"), target_os = "macos"))]
        let native_materials_on = self.paint.native_materials();
        #[cfg(not(any(any(test, feature = "test-helpers"), target_os = "macos")))]
        let native_materials_on = false;
        let is_native_material =
            n.material.is_some() && native_materials_on && !self.paint.material_fallback(n.id);
        let focus_flat = n.focus.flat_within && self.focus_within(i);
        let hov_v = if !focus_flat && (n.vis.tracks_hover_paint() || store.is_animating(n.id, P_HOVER_C)) {
            self.scene_get_at(i, n.id, P_HOVER).unwrap_or(0.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let prs_v = if n.vis.tracks_press() || store.is_animating(n.id, P_PRESS_C) {
            self.scene_get_at(i, n.id, P_PRESS).unwrap_or(0.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let cold = n.vis.cold.get();
        let group_fill = cold.and_then(|c| c.group_fill);
        let group_radius = cold.and_then(|c| c.group_radius);
        let hover_radius = cold.and_then(|c| c.hover_radius);
        let parent_group = n
            .parent()
            .and_then(|pi| self.paint.inh_scratch.get(pi))
            .map_or(0.0, |ph| self.paint.inh_mod_of(ph).group);
        let grp_v = if group_fill.is_some() || group_radius.is_some() {
            group_paint_lit(&self.scene, self.kbd.focus.keyboard(), self.kbd.focus.path(), n, parent_group)
        } else {
            0.0
        };
        let resolved_radii = paint_tracks::resolve_radius(
            rest_radii,
            (group_radius, grp_v),
            (if focus_flat { None } else { hover_radius }, hov_v),
            1.0,
        );
        let (base_fill, fill_replace_w) = if is_native_material {
            (Color::TRANSPARENT, 0.0)
        } else {
            let rest_fill = match n.material {
                Some(_) => self.color(
                    n.id,
                    P_FILL,
                    crate::system_material::fallback_fill(n.vis.fill, self.env.system_dark),
                ),
                None => self.color(n.id, P_FILL, n.vis.fill),
            };
            paint_tracks::replace_color(
                rest_fill,
                (group_fill, grp_v),
                (if focus_flat { None } else { n.vis.hover_fill }, hov_v),
                (n.vis.press_fill, prs_v),
            )
        };

        let mut overlay = Color::TRANSPARENT;
        if let Some(c) = n.focus.highlight && self.highlight_visible(i) {
            overlay = color_over(c, overlay);
        }
        if let Some(c) = n.focus.fill && self.focus_ring_visible(i) {
            overlay = color_over(c, overlay);
        }
        if !focus_flat
            && (n.vis.hover().a > 0.0 || store.is_animating(n.id, P_HOVER_C))
            && hov_v > 0.0
        {
            let c = self.color(n.id, P_HOVER_C, n.vis.hover());
            overlay = color_over(c.alpha(c.a * hov_v), overlay);
        }
        if (n.vis.press().a > 0.0 || store.is_animating(n.id, P_PRESS_C)) && prs_v > 0.0 {
            let c = self.color(n.id, P_PRESS_C, n.vis.press());
            overlay = color_over(c.alpha(c.a * prs_v), overlay);
        }

        let uniform_fill = color_over(overlay, base_fill);
        let uniform_a = (uniform_fill.a * o).clamp(0.0, 1.0);
        let base_opaque = uniform_a >= OPAQUE_ALPHA;

        let grad_keep = (1.0 - fill_replace_w).clamp(0.0, 1.0);
        let mut min_a = base_fill.a.clamp(0.0, 1.0);
        let mut max_a = min_a;
        let mut has_non_uniform = false;

        if let Some(g) = n.vis.gradient.as_deref() {
            let top_a = (self.color(n.id, P_GRADIENT[0], g[0]).a * grad_keep).clamp(0.0, 1.0);
            let bot_a = (self.color(n.id, P_GRADIENT[1], g[1]).a * grad_keep).clamp(0.0, 1.0);
            if top_a.max(bot_a) * o > SURFACE_ALPHA_EPS {
                has_non_uniform = true;
                min_a = alpha_over(top_a.min(bot_a), min_a);
                max_a = alpha_over(top_a.max(bot_a), max_a);
            }
        }
        if grad_keep > SURFACE_ALPHA_EPS
            && let Some(rg) = n.vis.radial.as_deref()
            && rg.stops.len() >= 2
        {
            let mut r_min = 1.0f32;
            let mut r_max = 0.0f32;
            for (seg, &(_, raw_c)) in rg.stops.iter().enumerate() {
                let c = if seg < P_RADIAL.len() {
                    self.color(n.id, P_RADIAL[seg], raw_c)
                } else {
                    raw_c
                };
                let sa = (c.a * grad_keep).clamp(0.0, 1.0);
                r_min = r_min.min(sa);
                r_max = r_max.max(sa);
            }
            if r_max * o > SURFACE_ALPHA_EPS {
                has_non_uniform = true;
                min_a = alpha_over(r_min, min_a);
                max_a = alpha_over(r_max, max_a);
            }
        }

        let mut guaranteed_opaque = base_opaque || (has_non_uniform && min_a * o >= OPAQUE_ALPHA);

        // Apply state overlays (`focus`/`hover`/`press`) on top of gradient alpha bounds too.
        if has_non_uniform && overlay.a > 0.0 {
            min_a = alpha_over(overlay.a, min_a);
            max_a = alpha_over(overlay.a, max_a);
            if min_a * o >= OPAQUE_ALPHA {
                guaranteed_opaque = true;
            }
        }

        if let Some(pixels) = n.vis.pixels.as_ref() {
            let tint_a = n.vis.pixels_tint.map_or(1.0, |t| t.a.clamp(0.0, 1.0));
            if tint_a * o > SURFACE_ALPHA_EPS {
                has_non_uniform = true;
                let px_opaque = pixels.is_opaque();
                let px_min = if px_opaque { tint_a } else { 0.0 };
                min_a = alpha_over(px_min, min_a);
                max_a = alpha_over(tint_a, max_a);
                let covers_box = px_opaque
                    && matches!(
                        n.vis.pixels_fit,
                        None | Some(rune_image::SurfaceFit::Fill | rune_image::SurfaceFit::Stretch)
                    )
                    && !n.vis.surface_place.unscaled
                    && n.vis.pixels_wrap.is_none();
                if covers_box && min_a * o >= OPAQUE_ALPHA {
                    guaranteed_opaque = true;
                }
            }
        }
        if n.vis.has_surface()
            || cold.is_some_and(|c| c.web_image.is_some() || c.shader.is_some() || c.mask.is_some() || c.motion_blur.is_some() || c.render_effect.is_some() || c.grid.is_some() || c.glyph_run.is_some() || !c.blend_mode.is_normal())
            || n.vis.effect.is_some()
        {
            has_non_uniform = true;
            min_a = 1.0;
            max_a = 1.0;
        }

        if has_non_uniform {
            let eff_a = if min_a >= OPAQUE_ALPHA {
                o
            } else {
                (0.5 * (min_a + max_a) * o).clamp(0.0, 1.0)
            };
            return (eff_a > SURFACE_ALPHA_EPS).then_some((eff_a, None, guaranteed_opaque, resolved_radii));
        }

        if uniform_a > SURFACE_ALPHA_EPS {
            return Some((
                uniform_a,
                Some(Color { a: uniform_a, ..uniform_fill }),
                base_opaque,
                resolved_radii,
            ));
        }

        let has_backdrop_blur = n.vis.backdrop_blur > 0.0 && self.host.backdrop_blur_allowed();
        if is_native_material || has_backdrop_blur {
            return Some((o, None, false, resolved_radii));
        }

        None
    }
}
