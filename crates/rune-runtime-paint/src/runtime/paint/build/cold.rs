//! Outlined cold and slow-path paint helpers for `build`, `primitives`, `pose`, and `layers`.
//!
//! Keeping rare branches (unresolved anchor suppression, self-origin containment, native/Wayland/
//! Windows system-material resolution, active sticky headers, scroll-viewport rounded-clip walks,
//! raised-ancestor layer reopening, and non-empty layer-stack drains) out of line shrinks caller
//! stack frames and callee-saved register spills across 180 Hz `RuntimeCore::build` passes.
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

#[doc(hidden)] pub mod sticky;

#[doc(hidden)] pub struct MaterialCandidate {
    #[doc(hidden)] pub native_hole: Option<f32>,
    #[doc(hidden)] pub wayland: Option<(f32, f32, f32)>,
    #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
    #[doc(hidden)] pub draw: Option<(crate::system_material::MaterialDraw, f32)>,
}

/// Whether a `system_material` element's own box (ignoring outer box-shadow bleed) reaches into
/// its effective clip and viewport. Inside `El::cache()`, only clips inside the cache cull here;
/// `close_cached_layer` applies the cache's outer clip and viewport on both paint and elision so
/// cached materials reappear if the cache later translates back into view.
#[inline]
#[doc(hidden)] pub fn material_box_in_view(
    paint: &paint_state::PaintState,
    r: [f32; 4],
    clip: [f32; 4],
    hit_clip: [f32; 4],
    vp: [f32; 4],
    turn_index: u32,
    in_cache: bool,
) -> bool {
    let turn = turn_index
        .checked_sub(1)
        .and_then(|k| paint.turn_scratch.get(k as usize))
        .copied();
    if in_cache {
        if let Some(turn) = turn {
            helpers::box_reaches_clip(turn.bbox(r), turn.outer_clip, NO_CLIP)
                && helpers::box_reaches_clip(r, clip, NO_CLIP)
        } else {
            helpers::box_reaches_clip(r, clip, NO_CLIP)
        }
    } else if let Some(turn) = turn {
        helpers::box_reaches_clip(turn.bbox(r), turn.outer_clip, vp)
            && helpers::box_reaches_clip(r, hit_clip, NO_CLIP)
    } else {
        helpers::box_reaches_clip(r, hit_clip, vp)
    }
}

#[cold]
#[inline(never)]
#[doc(hidden)] pub fn record_node_material_cold(
    paint: &mut paint_state::PaintState,
    n: &Node,
    effective_opacity: f32,
    (r, w, h, radii): ([f32; 4], f32, f32, [f32; 4]),
    (clip, hit_clip, vp): ([f32; 4], [f32; 4], [f32; 4]),
    turn_index: u32,
    in_cache: bool,
) -> MaterialCandidate {
    // A dimmed-out element, or one whose own box lies wholly outside its clip/viewport (painted
    // only because its box-shadow reaches into view), takes no native view and does not count as
    // a cap fallback.
    if let Some((material, params)) = n.material
        && effective_opacity * n.vis.paint_alpha > 0.001
        && material_box_in_view(paint, r, clip, hit_clip, vp, turn_index, in_cache)
    {
        if in_cache || paint.materials.len() < paint.max_native_materials {
            let radius = crate::system_material::clamp_radius(radii, w, h);
            let continuous = n.vis_flags.continuous_corners();
            let material_opacity = effective_opacity * n.vis.paint_alpha;
            let draw = crate::system_material::MaterialDraw::new(
                n.id,
                material,
                [r[0], r[1], w, h],
                radius,
                continuous,
                material_opacity,
                params,
            );
            paint.materials.push(draw);
            let hole_r = if continuous { -radius } else { radius };
            let native_hole = paint.native_materials.then_some(hole_r);
            let wayland = (!paint.native_materials && paint.wayland_blur_materials).then_some((
                radius,
                hole_r,
                material_opacity,
            ));
            return MaterialCandidate {
                native_hole,
                wayland,
                #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
                draw: Some((draw, hole_r)),
            };
        }
        paint.material_fallbacks.push(n.id);
    }
    MaterialCandidate {
        native_hole: None,
        wayland: None,
        #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
        draw: None,
    }
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn resolve_material_fill_cold(
    paint: &mut paint_state::PaintState,
    scene: &Scene,
    system_dark: bool,
    cand: MaterialCandidate,
    (node_id, vis_fill): (NodeId, Color),
    (grp, hov, prs): (
        (Option<Color>, f32),
        (Option<Color>, f32),
        (Option<Color>, f32),
    ),
    o: f32,
    (rect, clip, hit_clip): ([f32; 4], [f32; 4], [f32; 4]),
    (cutouts, k_px, in_cache): (&[[f32; 4]], f32, bool),
) -> ((Color, f32), Option<f32>, Option<f32>) {
    if cand.native_hole.is_some() {
        return ((Color::TRANSPARENT, 0.0), None, None);
    }
    let sample_fill = |rest: Color| {
        let c = if scene.store().is_animating(node_id, P_FILL) {
            scene_access::get_custom(scene, node_id, P_FILL).unwrap_or(rest)
        } else {
            rest
        };
        paint_tracks::replace_color(c, grp, hov, prs)
    };
    if let Some((radius, hole_r, material_opacity)) = cand.wayland {
        let raw = sample_fill(vis_fill);
        let mut wayland_blur_hole = None;
        if raw.0.a * o < 1.0 {
            // Translucent tint or missing fill: punch the outer-shadow interior hole and add to
            // Wayland's blur region while opacity stays at or above the threshold.
            wayland_blur_hole = Some(hole_r);
            if material_opacity >= crate::system_material::WAYLAND_BLUR_MIN_OPACITY {
                let mut blur_cutouts = Vec::new();
                if !cutouts.is_empty() && k_px.is_finite() && k_px > 0.0 {
                    for (idx, &c) in cutouts.iter().enumerate() {
                        let c = crate::runtime::motion::props::resolve_cutout(scene, node_id, idx, c);
                        let outer = c[3].max(c[2]) * k_px;
                        let cx = rect[0] + c[0] * k_px;
                        let cy = rect[1] + c[1] * k_px;
                        if cx.is_finite() && cy.is_finite() && outer.is_finite() && outer > 0.0 {
                            blur_cutouts.push([cx, cy, outer]);
                        }
                    }
                }
                // `open_cutout_layers_cold` moves the ancestor clip onto the cutout layer marker
                // and resets `clip` to `NO_CLIP`, so intersect `hit_clip` outside `El::cache()`.
                let blur_clip = if !cutouts.is_empty() && !in_cache {
                    [
                        clip[0].max(hit_clip[0]),
                        clip[1].max(hit_clip[1]),
                        clip[2].min(hit_clip[2]),
                        clip[3].min(hit_clip[3]),
                    ]
                } else {
                    clip
                };
                paint
                    .wayland_material_blurs
                    .push(crate::system_material::WaylandMaterialBlur {
                        rect,
                        radius,
                        clip: blur_clip,
                        opacity: material_opacity,
                        cutouts: blur_cutouts,
                    });
            }
        }
        return (raw, wayland_blur_hole, None);
    }
    #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
    {
        let windows_candidate = (!paint.native_materials
            && !paint.wayland_blur_materials
            && paint.windows_acrylic_materials)
            .then_some(cand.draw)
            .flatten();
        if let Some((draw, hole_r)) = windows_candidate {
            let raw = sample_fill(vis_fill);
            let mut windows_blur_hole = None;
            if raw.0.a * o < 1.0 {
                // Wayland-aligned fill rules for Windows 11 Acrylic: opaque fills stay opaque and
                // unblurred; translucent fills tint above Acrylic; empty fills paint transparent
                // so the Acrylic brush supplies the theme-aware tint.
                windows_blur_hole = Some(hole_r);
                paint.windows_material_draws.push(draw);
            }
            return (raw, None, windows_blur_hole);
        }
        if let Some((draw, _)) = cand.draw {
            // Even before Windows Acrylic activates (Frame 1 or while effects are off), record
            // non-opaque material elements so opaque-only windows stay Idle with zero DWM/WinRT
            // calls while non-opaque materials can activate on Frame 1 or when effects return.
            if sample_fill(vis_fill).0.a * o < 1.0 {
                paint.windows_material_draws.push(draw);
            }
        }
    }
    (
        sample_fill(crate::system_material::fallback_fill(vis_fill, system_dark)),
        None,
        None,
    )
}

#[cold]
#[inline(never)]
#[doc(hidden)] pub fn update_sticky_frame(
    sticky_frame: &mut inh::StickyFrameTable,
    i: usize,
    n: &Node,
    inset: [f32; 4],
    raw_edges: [f32; 4],
) {
    let sc_y = n.scroll.is_some() && n.scroll_axes.y();
    let sc_x = n.scroll.is_some() && n.scroll_axes.x();
    let is_anc = sticky_frame.is_ancestor(i);
    if !sc_y && !sc_x && !is_anc {
        sticky_frame.set_from_parent_band(i, n.parent());
        return;
    }
    let up = n.parent().map_or(crate::runtime::scroll::sticky::UNBOUNDED, |pr| sticky_frame[pr]);
    // Content scrolls without end on a viewport's scrolling axes; non-scrolling axes
    // bound sticky children to this node's content box (needed only on sticky ancestors).
    let v = if sc_y {
        [raw_edges[1], raw_edges[3], f32::NEG_INFINITY, f32::INFINITY]
    } else if is_anc {
        [up[0], up[1], raw_edges[1] + inset[1], raw_edges[3] - inset[3]]
    } else {
        [up[0], up[1], f32::NEG_INFINITY, f32::INFINITY]
    };
    let x = if sc_x {
        [raw_edges[0], raw_edges[2], f32::NEG_INFINITY, f32::INFINITY]
    } else if is_anc {
        [up[4], up[5], raw_edges[0] + inset[0], raw_edges[2] - inset[2]]
    } else {
        [up[4], up[5], f32::NEG_INFINITY, f32::INFINITY]
    };
    sticky_frame.set(i, [v[0], v[1], v[2], v[3], x[0], x[1], x[2], x[3]]);
}

/// Rebases a `ScreenFit::Box` node's cancelled ancestor scale into a pure translation so it and
/// its subtree snap and paint in screen units without inheriting an ancestor's settling snap layer.
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn rebase_screen_box(
    inh_mods: &mut Vec<inh::InhMod>,
    pinh: &mut Inh,
    pcold: &mut InhCold,
    centre: [f32; 2],
    centre_to: [f32; 2],
    sc: f32,
    target_ratio: f32,
) -> ([f32; 2], [f32; 2]) {
    let shift = [centre_to[0] - centre[0], centre_to[1] - centre[1]];
    if shift != [0.0; 2] {
        pinh.dx += shift[0];
        pinh.dy += shift[1];
        pcold.snap_parent = None;
    }
    let mut m = *inh::resolve_inh_mod(pinh, inh_mods);
    m.scale = target_ratio;
    pinh.mod_id = inh::store_inh_mod_in(inh_mods, pinh.mod_id, m);
    pinh.set_held_moving(false);
    pcold.snap_layer = 0;
    pcold.has_exact_anchor = false;
    let anchor = if (sc - 1.0).abs() > 1e-5 { centre_to } else { [0.0; 2] };
    (pcold.anchor, pcold.anchor_to) = (anchor, anchor);
    pcold.still = (target_ratio, anchor, anchor);
    pcold.held = (target_ratio, anchor, anchor);
    (anchor, anchor)
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn apply_self_origin_contain_cold(
    sctx: scene_access::SceneReadCtx<'_>,
    node_id: NodeId,
    s: f32,
    animating: bool,
    steps: bool,
    rest: Option<MRect>,
    raw_edges: [f32; 4],
    press_off_by: [f32; 2],
    pinh: &mut Inh,
    pcold: &mut InhCold,
    self_origin_state: &mut ([f32; 2], [f32; 2]),
) -> bool {
    let own_rest = rest.or_else(|| (animating && !steps).then(|| scene_access::rest(sctx, node_id)).flatten());
    let press_by = if steps { [0.0; 2] } else { press_off_by };
    let (ox, oy) = match own_rest {
        Some(rt) => (rt.x + pinh.dx - press_by[0], rt.y + pinh.dy - press_by[1]),
        None => (raw_edges[0] - press_by[0], raw_edges[1] - press_by[1]),
    };
    if !ox.is_finite() || !oy.is_finite() {
        return false;
    }
    let rest_o = [grid(ox, s), grid(oy, s)];
    let live_o = [grid(raw_edges[0], s), grid(raw_edges[1], s)];
    pcold.contain_self(&mut pinh.rigid, rest_o);
    *self_origin_state = (rest_o, [live_o[0] - rest_o[0], live_o[1] - rest_o[1]]);
    true
}

impl PaintBuildColdCoreExt for RuntimeCore {
    #[cold]
    #[inline(never)]
    fn suppress_unresolved_anchor_cold(
        &mut self,
        i: usize,
        parent_cold: u32,
        mut pinh: Inh,
        pcold_buf: Option<InhCold>,
    ) {
        if let Some(a) = self.tree.node(i).above.as_ref() {
            let path = &self.tree.node(i).path;
            let label = if a.rect.is_some() { "<invalid-rect>" } else { a.key.as_str() };
            if self.paint.note_unresolved_anchor(path, label) {
                eprintln!(
                    "rune: anchored overlay {path:?} could not resolve anchor {label:?}; suppressed (never drawn at origin)",
                );
            }
        }
        pinh.set_anchor_hidden(true);
        pinh.opacity = 0.0;
        self.paint.update_inh_mod(&mut pinh, |m| { m.paint_opacity = 0.0; m.hit_opacity = 0.0; });
        if let Some(pc) = pcold_buf {
            pinh.cold = self.paint.store_inh_cold(parent_cold, pc);
        }
        self.paint.inh_scratch[i] = pinh;
        self.paint.drawn[i] = [0.0; 4];
        self.paint.seen.set(i, false);
        self.keep_painted(i, false, None);
    }


    #[cold]
    #[inline(never)]
    fn clamp_to_scroll_viewport_cold(
        &self,
        node_idx: usize,
        mut mask: [f32; 4],
        snap_disabled: bool,
        s: f32,
    ) -> [f32; 4] {
        let Some(v) = clip_in_scroll_viewport(&self.tree, node_idx) else {
            return mask;
        };
        let [dx, dy, dw, dh] = self
            .paint
            .unturned_drawn
            .get(v)
            .filter(|_| self.paint.inh_mod_of(&self.paint.inh_scratch[v]).turn != 0)
            .map_or_else(
                || self.paint.drawn[v],
                |&(b, _)| [b[0], b[1], b[2] - b[0], b[3] - b[1]],
            );
        let mut vr = if snap_disabled || self.tree.node(v).vis_flags.no_pixel_snap() {
            [dx * s, dy * s, (dx + dw) * s, (dy + dh) * s]
        } else {
            let snap_px = |pt: f32| grid(pt, s) * s;
            [snap_px(dx), snap_px(dy), snap_px(dx + dw), snap_px(dy + dh)]
        };
        let (vr_win, mut off_pt) = (vr, [0.0f64; 2]);
        if self.paint.spatial.has_open() {
            let (cur_sid, vp_sid) = (self.paint.spatial.cur_sid_of(node_idx), self.paint.spatial.cur_sid_of(v));
            if cur_sid != vp_sid
                && let Some(e) = self.paint.spatial.entries.get(usize::from(cur_sid))
                && e.is_scroll() && e.node_idx == v && e.parent == vp_sid
                && let (Some(cn), Some(pn)) = (self.paint.spatial.nodes.get(usize::from(cur_sid)), self.paint.spatial.nodes.get(usize::from(vp_sid)))
            {
                let (rx, ry) = (cn.offset[0] - pn.offset[0], cn.offset[1] - pn.offset[1]);
                if rx.is_finite() && ry.is_finite() { vr = [vr[0] - rx, vr[1] - ry, vr[2] - rx, vr[3] - ry]; off_pt = e.offset_pt; }
            }
        }
        // `pixel_snap::round` breaks .5 ties toward +inf, so snapping a half-pixel rest edge and
        // half-pixel scroll shift separately can push a flush leading edge 1 px inside `vr`.
        let exact = (!snap_disabled && !self.paint.is_snapshot())
            .then(|| self.paint.drawn.get(node_idx).copied()).flatten().filter(|d| d[2] > 0.0 || d[3] > 0.0);
        let axes = self.tree.node(v).scroll_axes;
        for (k, on) in [(0, axes.x()), (1, axes.y())] {
            if !on { continue; }
            if let Some(d) = exact && mask[k] > vr[k] && mask[k] - vr[k] <= 1.0 && grid((f64::from(d[k]) + off_pt[k]) as f32, s) * s <= vr_win[k] + 1e-3 {
                mask[k] = vr[k];
            }
            mask[k] = mask[k].max(vr[k]);
            mask[k + 2] = mask[k + 2].min(vr[k + 2]);
        }
        mask
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn reopen_raised_layers(
        &mut self,
        node_parent: Option<usize>,
        stop_at: Option<usize>,
        pinh: &mut Inh,
        pinh_clips: &mut ([f32; 4], [f32; 4]),
        pcold: &mut InhCold,
        layers: &mut Vec<(usize, usize, usize)>,
        s: f32,
    ) {
        if self.paint.is_snapshot() {
            self.snapshot_reopen_raised_layers(node_parent, stop_at, pinh, pinh_clips, pcold);
            return;
        }
        // Out of its ancestors' layers: their opacity applies directly instead.
        let pinh_op = pinh.opacity;
        self.paint.update_inh_mod(pinh, |m| m.paint_opacity = pinh_op);
        pinh_clips.1 = pinh_clips.0;
        pcold.paint_fade = pcold.fade;
        pcold.paint_fade_origin = pcold.fade_origin;
        pinh.set_in_cache(false);
        pinh.set_skip_paint(false);
        // Rounded clips and turns consumed by an ancestor's layer must be reapplied outside that
        // layer too. Reopen only the masks and turns, not opacity or blur.
        pcold.rounded = None;
        let surfaces_len = self.surfaces.len();
        // Reuse `order_above` scratch (only live inside `update_layer_paint_order`, cleared at
        // entry there, and shrunk in `PaintState::rest`).
        let mut chain = std::mem::take(&mut self.paint.order_above);
        chain.clear();
        let mut parent = node_parent;
        while let Some(p) = parent {
            chain.push(p as u32);
            if stop_at == Some(p) {
                break;
            }
            parent = self.tree.node(p).parent();
        }
        for &p_u32 in chain.iter().rev() {
            let p = p_u32 as usize;
            let ancestor = self.tree.node(p);
            let k = self.paint.inh_mod_of(&self.paint.inh_scratch[p]).turn;
            if k != 0
                && ancestor
                    .parent()
                    .map_or(0, |pp| self.paint.inh_mod_of(&self.paint.inh_scratch[pp]).turn)
                    != k
            {
                let t = self.paint.turn_scratch[k as usize - 1];
                let start = self.instances.len();
                let marker = Instance::begin_layer(t.rect, t.outer_clip, Default::default())
                    .with_layer_transform(t.own);
                self.instances.push(marker);
                layers.push((p, start, surfaces_len));
            }
            if let Some(radius) = ancestor.vis.clip_radius {
                let [x, y, w, h] = self
                    .paint
                    .unturned_drawn
                    .get(p)
                    .filter(|_| k != 0)
                    .map_or_else(
                        || self.paint.drawn[p].map(|v| v * s),
                        |&(b, _)| [b[0] * s, b[1] * s, (b[2] - b[0]) * s, (b[3] - b[1]) * s],
                    );
                let r = [x, y, x + w, y + h];
                let mask = self.clamp_to_scroll_viewport(
                    p,
                    r,
                    pinh.snap_off() || ancestor.vis_flags.no_pixel_snap(),
                    s,
                );
                let (mw, mh) = ((mask[2] - mask[0]).max(0.0), (mask[3] - mask[1]).max(0.0));
                let radii = ancestor
                    .vis
                    .clip_corners
                    .unwrap_or_else(|| {
                        if ancestor.vis.radii() != [0.0; 4] {
                            self.scene_presented_at(p, ancestor.id)
                                .map_or(ancestor.vis.radii(), |p| p.radius.0)
                        } else {
                            [radius; 4]
                        }
                    })
                    .map(|radius| {
                        let radius = (radius.max(0.0) * self.paint.inh_mod_of(&self.paint.inh_scratch[p]).scale * s)
                            .min(mw.min(mh) * 0.5);
                        if ancestor.vis_flags.continuous_corners() && radius > 0.0 {
                            -radius
                        } else {
                            radius
                        }
                    });
                let border_inset = self.node_active_border_inset_px(p, s);
                let (mask, radii) = if border_inset != [0.0; 4] {
                    let (inner_edges, inner_round) =
                        border_paint::inset_round_mask_for_border(r, (mask, radii), border_inset);
                    (inner_edges, inner_round.map_or([0.0; 4], |(_, ir)| ir))
                } else {
                    (mask, radii)
                };
                let (mw, mh) = ((mask[2] - mask[0]).max(0.0), (mask[3] - mask[1]).max(0.0));
                let start = self.instances.len();
                let mut marker =
                    Instance::begin_layer([mask[0], mask[1], mw, mh], mask, Default::default());
                if radii != [0.0; 4] {
                    marker.round_clip_corners(radii);
                }
                self.instances.push(marker);
                layers.push((p, start, surfaces_len));
            }
        }
        chain.clear();
        self.paint.order_above = chain;
    }

    #[inline(never)]
    fn close_layers_slow(
        &mut self,
        to_parent: Option<Option<usize>>,
        layers: &mut Vec<(usize, usize, usize)>,
        active_cache: &mut Option<ActiveCache>,
        glyph_count: &mut usize,
    ) {
        if self.paint.is_snapshot() {
            self.snapshot_close_layers(to_parent);
            return;
        }
        if !self.paint.open_sfb_exempt.is_empty() {
            self.close_sfb_exempt_to_parent(to_parent);
        }
        let mut sink = layers::LayerSink {
            tree: &self.tree,
            instances: &mut self.instances,
            surfaces: &mut self.surfaces,
            marks: &mut self.marks,
            track_marks: self.track_marks,
            text: &mut self.text,
            images: &mut self.images,
            commit_gen: self.commit.commit_gen(),
            layers,
            active_cache,
            glyph_count,
        };
        match to_parent {
            None => self.paint.close_all_layers(&mut sink),
            Some(node_parent) => self.paint.close_layers_to_parent(&mut sink, node_parent),
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildColdCoreExt {
    fn suppress_unresolved_anchor_cold(&mut self, i: usize, parent_cold: u32, pinh: Inh, pcold_buf: Option<InhCold>);
    fn clamp_to_scroll_viewport_cold(&self, node_idx: usize, mask: [f32; 4], snap_disabled: bool, s: f32) -> [f32; 4];
    fn reopen_raised_layers(&mut self, node_parent: Option<usize>, stop_at: Option<usize>, pinh: &mut Inh, pinh_clips: &mut ([f32; 4], [f32; 4]), pcold: &mut InhCold, layers: &mut Vec<(usize, usize, usize)>, s: f32);
    fn close_layers_slow(&mut self, to_parent: Option<Option<usize>>, layers: &mut Vec<(usize, usize, usize)>, active_cache: &mut Option<ActiveCache>, glyph_count: &mut usize);
}

pub(super) struct TurnNodeArgs<'a> { pub(super) i: usize, pub(super) next: Option<usize>, pub(super) p: &'a rune_motion::Presented, pub(super) pinh: &'a Inh, pub(super) rect_s: ([f32; 4], f32, f32, f32), pub(super) own_turn: Option<crate::render::LayerTransform>, pub(super) gpu_presence_k: Option<f32>, pub(super) row_mask: f32, pub(super) hairline_alpha: f32, pub(super) default_ring: Option<usize>, pub(super) effective_opacity: f32, pub(super) paint_own: f32, pub(super) is_flight: bool }
pub(super) struct LoopWakeArgs { pub(super) i: usize, pub(super) node_id: NodeId, pub(super) flags: [bool; 4], pub(super) counter_slide_parent: Option<usize>, pub(super) r: [f32; 4], pub(super) clip: [f32; 4], pub(super) pinh_clip: [f32; 4], pub(super) node_vp: [f32; 4], pub(super) filter_margin: f32, pub(super) s: f32, pub(super) base_opacity: f32, pub(super) lnow: f64, pub(super) now: f64, pub(super) node_turn: Option<Turn> }

#[inline(never)]
pub(super) fn try_spatial_pure_scroll_frame(rt: &mut RuntimeCore, s: f32) -> Option<bool> {
    let prev_hit = rt.tree.hit_geom_gen;
    let track_link = !rt.paint.is_snapshot() && rt.pointer.pos.is_some();
    let prev_link = track_link.then(|| rt.hovered_link()).flatten();
    let prev_span_hover = track_link.then(|| rt.hovered_span_hover()).flatten();
    rt.try_spatial_pure_scroll(s).then(|| {
        let mut changed = rt.finish_spatial_pure_scroll_interaction(rt.tree.hit_geom_gen != prev_hit);
        if track_link && (rt.hovered_link() != prev_link || rt.hovered_span_hover() != prev_span_hover) {
            rt.paint.spatial.pure_scroll_stamp = None;
            rt.paint.repaint_pending = true;
            rt.paint.fast.or_insert().last_build_interaction = true;
            changed = true;
        }
        changed
    })
}

#[cold] #[inline(never)]
pub(super) fn close_all_for_lifted_cold(rt: &mut RuntimeCore, layers: &mut Vec<(usize, usize, usize)>, active_cache: &mut Option<ActiveCache>, glyph_count: &mut usize) {
    rt.keep_close(None, layers, active_cache, glyph_count);
    rt.close_layers(None, layers, active_cache, glyph_count);
}

#[cold] #[inline(never)]
pub(super) fn close_spatial_scopes_lifted_cold(rt: &mut RuntimeCore, node_parent: Option<usize>) {
    rt.close_spatial_scopes_for_node(node_parent, true);
}

#[cold] #[inline(never)]
pub(super) fn apply_masked_or_exact_pose_cold(rt: &RuntimeCore, i: usize, node_id: NodeId, (has_snapshot, snap_disabled): (bool, bool), p: &mut rune_motion::Presented) -> Option<MRect> {
    if let Some(mp) = has_snapshot.then(|| rt.paint.fast.get().and_then(|fast| fast.snapshot.as_deref()).and_then(|rec| rec.masked_pose(i))).flatten() {
        p.rect = if snap_disabled { mp.exact } else { mp.snapped };
        p.anchor = mp.anchor;
        p.flags &= !(rune_motion::flags::ANIMATED | rune_motion::flags::ANCESTOR_ANIMATED);
        return Some(mp.exact);
    }
    if snap_disabled && let Some(exact) = rt.scene_exact_rect(node_id) { p.rect = exact; }
    None
}

#[cold] #[inline(never)]
pub(super) fn try_open_spatial_promoted_cold(rt: &mut RuntimeCore, (i, is_flight, raised, s): (usize, bool, bool, f32), p: &mut rune_motion::Presented, pinh: &mut Inh, pinh_clips: &mut ([f32; 4], [f32; 4]), pcold_buf: &mut Option<InhCold>, layers: &[(usize, usize, usize)]) {
    rt.try_open_spatial_promoted_scope(i, p, pinh, pinh_clips, pcold_buf, layers, is_flight, raised, s);
}

#[cold] #[inline(never)]
pub(super) fn entering_hit_opacity_cold(scene: &Scene, n: &Node, own: f32) -> f32 {
    if scene.store().is_moving(n.id, prop::PRESENCE) || scene.store().is_moving(n.id, prop::PRESENCE_OPACITY) {
        scene.get(n.id, prop::OPACITY).unwrap_or(n.vis.opacity).clamp(0.0, 1.0)
    } else { own }
}

#[cold] #[inline(never)]
pub(super) fn faded_leaf_isolates_cold(rt: &RuntimeCore, n: &Node, shape_size: [f32; 2], s: f32) -> bool {
    n.vis.resolve_shape(shape_size, s, rt.paint.passive_shape_mode).is_some_and(|sh| sh.overlaps())
        || (n.vis.layer_opacity < 1.0 && own_paints(n) + usize::from(n.vis.shadows.is_empty() && rt.motion.has_retreating_shadows(n.id)) >= 2)
}

#[cold] #[inline(never)]
pub(super) fn resolve_press_offset_cold(scene: &Scene, id: NodeId) -> ([f32; 2], [f32; 2], [f32; 2]) {
    let store = scene.store();
    let off = [scene_access::get_custom(scene, id, P_PRESS_OX).unwrap_or(0.0), scene_access::get_custom(scene, id, P_PRESS_OY).unwrap_or(0.0)];
    let target = [store.target(id, P_PRESS_OX).unwrap_or(0.0), store.target(id, P_PRESS_OY).unwrap_or(0.0)];
    let by = if store.is_animating(id, P_PRESS_OX) || store.is_animating(id, P_PRESS_OY) { [off[0] - target[0], off[1] - target[1]] } else { [0.0; 2] };
    (off, target, by)
}

#[cold] #[inline(never)]
pub(super) fn update_scale_settling_cold(paint: &mut paint_state::PaintState, scene: &Scene, id: NodeId, (p_scale_anim, has_live_scale, tracked_scale, xy_uniform, t, settled): (bool, bool, f32, f32, f64, bool), has_static_scales: &mut bool) -> (Option<f32>, bool) {
    let p_scale_target = (!has_live_scale && p_scale_anim).then(|| scene.store().target(id, P_SCALE).map_or(tracked_scale, |v| v * xy_uniform));
    let res = motion_cold::update_static_scale_cold(paint, id, p_scale_target, tracked_scale, t, settled, has_live_scale);
    *has_static_scales = paint.static_scales.get().is_some_and(|scales| !scales.is_empty());
    (p_scale_target, res)
}

#[cold] #[inline(never)]
pub(super) fn rebase_screen_box_cold(paint: &mut paint_state::PaintState, pinh: &mut Inh, pcold_buf: &mut Option<InhCold>, centre: [f32; 2], centre_to: [f32; 2], sc: f32) -> ([f32; 2], [f32; 2]) {
    let pc = pcold_buf.get_or_insert_with(|| *paint.inh_cold_of(pinh));
    pose::rebase_screen_box(&mut paint.inh_mods, pinh, pc, centre, centre_to, sc, 1.0)
}

#[cold] #[inline(never)]
pub(super) fn record_presence_blur_cold(paint: &mut paint_state::PaintState, tree: &crate::runtime::types::TreeState, scene: &Scene, i: usize, (pinh, pcold_buf): (&Inh, Option<&InhCold>), (raw_edges, clip, vp, s, blur): ([f32; 4], [f32; 4], [f32; 4], f32, f32)) {
    let scale = paint.inh_mod_of(pinh).scale;
    let pc = pcold_buf.unwrap_or_else(|| paint.inh_cold_of(pinh));
    let (anchor, anchor_to) = (pc.anchor, pc.anchor_to);
    layers::record_presence_blur_cohort_tree(&mut paint.presence_blur_cohort, tree, scene, true, i, raw_edges, scale, anchor, anchor_to, clip, vp, s, blur);
}

#[cold] #[inline(never)]
pub(super) fn resolve_slide_snap_cold(tree: &crate::runtime::types::TreeState, motion: &crate::runtime::motion::tracks::MotionState, reduced_motion: bool, i: usize, base_can_snap: bool) -> (Option<usize>, bool) {
    let counter = paint_state::PaintState::slide_counter_parent_in(tree, motion, i);
    let can_snap = base_can_snap && !(counter.is_some() && paint_state::PaintState::slide_glides(tree, motion, reduced_motion, i) && !paint_state::PaintState::slide_pair(tree, motion, i));
    (counter, can_snap)
}

#[cold] #[inline(never)]
pub(super) fn resolve_animating_rest_cold(rt: &RuntimeCore, id: NodeId, s: f32, pinh: &Inh, pcold_buf: Option<&InhCold>) -> Option<MRect> {
    rt.scene_rest(id).or_else(|| pcold_buf.unwrap_or_else(|| rt.paint.inh_cold_of(pinh)).in_scroll.then(|| motion_cold::in_scroll_rest_fallback(rt.scene_ctx(), id, s)).flatten())
}

#[cold] #[inline(never)]
pub(super) fn try_self_origin_contain_cold(rt: &RuntimeCore, i: usize, (s, animating, steps, pc_snap_layer, pc_anchor_eq): (f32, bool, bool, u32, bool), (rest, raw_edges, press_off_by): (Option<MRect>, [f32; 4], [f32; 2]), pinh: &mut Inh, pcold_buf: &mut Option<InhCold>, self_origin_state: &mut ([f32; 2], [f32; 2])) -> bool {
    let n = rt.tree.node(i);
    if n.above.is_none() && pc_snap_layer == 0 && (rt.paint.inh_mod_of(pinh).scale - 1.0).abs() <= 1e-5 && pc_anchor_eq {
        let pc = pcold_buf.get_or_insert_with(|| *rt.paint.inh_cold_of(pinh));
        let sctx = scene_access::SceneReadCtx::new(&rt.tree, &rt.commit.layout, &rt.scene); return apply_self_origin_contain_cold(sctx, n.id, s, animating, steps, rest, raw_edges, press_off_by, pinh, pc, self_origin_state);
    }
    false
}

#[cold] #[inline(never)]
pub(super) fn open_snap_layer_cold(pixel_snap: &mut paint_state::PixelSnapSlot, id: NodeId, pose_args: ([f32; 4], [f32; 4], f32), rigid: [f32; 2], eff_shift: [f32; 2], shift_int_y: i64, instant: bool) -> u32 {
    pixel_snap.or_insert().layer_with_shift(id, pose_args, rigid, eff_shift, shift_int_y, instant)
}

#[cold] #[inline(never)]
pub(super) fn resolve_own_turn_cold(n: &Node, p: &rune_motion::Presented, (flight_dest, gpu_presence_k, rx, ry, press_xy): (Option<crate::runtime::motion::tracks::FlightDest>, Option<f32>, f32, f32, Option<[f32; 2]>), (rect_pt, centre_to, pivot_y_px, sc, s): ([f32; 4], [f32; 2], Option<f32>, f32, f32)) -> Option<crate::render::LayerTransform> {
    let mut turn_pivot = pose::turn_pivot(flight_dest, n.vis.origin, rect_pt, centre_to, s);
    if flight_dest.is_none() && let Some(py) = pivot_y_px { turn_pivot[1] = py; }
    let size_px = [((rect_pt[2] - rect_pt[0]) * s).max(0.0), ((rect_pt[3] - rect_pt[1]) * s).max(0.0)];
    match gpu_presence_k {
        Some(k) => resolve_presence_scale_turn(k, turn_pivot),
        None => resolve_own_turn(p.transform.rotate, rx, ry, &n.vis, press_xy, turn_pivot, size_px, sc * s),
    }
}

#[cold] #[inline(never)]
pub(super) fn apply_node_turn_wrapper_cold(rt: &mut RuntimeCore, a: TurnNodeArgs<'_>, pinh_clips: &mut ([f32; 4], [f32; 4]), pcold_buf: &mut Option<InhCold>, state: (&mut [f32; 4], &mut [f32; 4], &mut [f32; 4], &mut Option<([f32; 4], [f32; 4])>, &mut bool), layers: &mut Vec<(usize, usize, usize)>) -> slow_paths::TurnBuildResult {
    let pc = pcold_buf.get_or_insert_with(|| *rt.paint.inh_cold_of(a.pinh));
    rt.apply_node_turn_cold(a.i, a.next, a.p, a.pinh, pinh_clips, pc, a.rect_s, a.own_turn, a.gpu_presence_k, a.row_mask, a.hairline_alpha, a.default_ring, a.effective_opacity, a.paint_own, a.is_flight, state, layers)
}

#[cold] #[inline(never)]
pub(super) fn eval_loop_visibility_and_wake_cold(rt: &mut RuntimeCore, a: &LoopWakeArgs, slide_outer: &mut Option<(usize, [f32; 4], [f32; 4])>, ambient: &mut Option<f64>) -> bool {
    if a.flags[0] && paint_state::PaintState::slide_pair(&rt.tree, &rt.motion, a.i) { *slide_outer = Some((a.i, a.clip, a.pinh_clip)); }
    let (lc, lp) = match (a.counter_slide_parent, *slide_outer) {
        (Some(pr), Some((sp, oc, op))) if sp == pr => (oc, op),
        _ => (a.clip, a.pinh_clip),
    };
    let loop_vis = pose::loop_visible_in(&rt.tree, &rt.scene, a.i, a.counter_slide_parent, a.r, lc, lp, a.node_vp, a.filter_margin, a.s, a.node_turn, a.flags[3]);
    if a.flags[1] && rt.frame.live.visible() && a.base_opacity >= 1.0 / 255.0 && !a.flags[2] && loop_vis {
        rt.motion.schedule_loop_wake(&mut rt.paint, &rt.scene, rt.clock, rt.time_scale, a.node_id, a.lnow, a.now, ambient);
    }
    loop_vis
}

#[cfg(feature = "media")]
#[cold] #[inline(never)]
pub(super) fn fold_unpulled_video_cold(signature: u64, surface: &rune_core::hosted_surface::HostedSurface) -> u64 {
    crate::runtime::paint::hooks::fold_unpulled_video(signature, surface)
}

/// Returns the nearest enclosing scroll viewport ancestor of `node_idx` (stopping at `El::above`).
#[inline]
pub(super) fn clip_in_scroll_viewport(tree: &crate::runtime::types::TreeState, node_idx: usize) -> Option<usize> {
    let n = tree.node(node_idx);
    std::iter::successors(n.parent().filter(|_| n.above.is_none()), |&p| {
        tree.node(p).parent().filter(|_| tree.node(p).above.is_none())
    })
    .find(|&p| tree.node(p).scroll.is_some())
}

/// Keeps `El::clip_in_scroll` inside active scroll scope `cur_sid` when its viewport is `cur_sid`'s
/// own owner or a non-spatial scrollport inside `cur_sid`; marks `cur_sid` when `i` rounds so pure
/// scroll rebuilds whenever `cur_sid` translates relative to its parent on its scroll axes.
#[cold] #[inline(never)]
pub(super) fn allow_clip_in_scroll_cold(rt: &mut RuntimeCore, i: usize, cur_sid: u16) -> bool {
    let Some(cur) = rt.paint.spatial.entries.get(usize::from(cur_sid)).copied() else { return false; };
    if !cur.is_scroll() { return false; }
    let Some(v) = clip_in_scroll_viewport(&rt.tree, i) else { return true; };
    let vp_sid = rt.paint.spatial.cur_sid_of(v);
    if vp_sid == cur_sid { return true; }
    if cur.node_idx != v || cur.parent != vp_sid { return false; }
    let (Some(cn), Some(pn)) = (rt.paint.spatial.nodes.get(usize::from(cur_sid)), rt.paint.spatial.nodes.get(usize::from(vp_sid))) else { return false; };
    if !(cn.offset[0] - pn.offset[0]).is_finite() || !(cn.offset[1] - pn.offset[1]).is_finite() { return false; }
    let n = rt.tree.node(i);
    if n.vis.clip_radius.is_some() || n.vis.clip_corners.is_some() { rt.paint.spatial.mark_clip_in_scroll(cur_sid); }
    true
}

/// Validates a nested `Scroll` scope opened under a faded ancestor: rejects duplicate-AA
/// fractional clip overlap, marks `sid` in `chained_fade_mask`, and tracks `i` if it needs
/// group isolation upon scrolling into an active soft-fade band.
#[cold] #[inline(never)]
pub(super) fn register_chained_fade_scope_cold(rt: &mut RuntimeCore, i: usize, parent_sid: u16, sid: u16, r: [f32; 4], group: f32) -> bool {
    if rt.paint.spatial.has_dup_aa_frac_clip(sid) { return false; }
    rt.paint.spatial.mark_chained_fade(sid);
    note_chained_fade_node(rt, i, parent_sid, r, group);
    true
}

/// Records descendant `i` inside a chained faded scope `cur_sid` when it would require
/// `check_soft_fade_isolate_cold` upon entering a soft-fade band during pure scroll.
#[cold] #[inline(never)]
pub(super) fn note_chained_fade_desc_cold(rt: &mut RuntimeCore, i: usize, cur_sid: u16) {
    let group = rt.tree.node(i).parent().map_or(0.0, |p| rt.paint.inh_mod_of(&rt.paint.inh_scratch[p]).group);
    let [dx, dy, dw, dh] = rt.paint.drawn[i];
    let s = rt.env.scale;
    note_chained_fade_node(rt, i, cur_sid, [dx * s - 1.0, dy * s - 1.0, (dx + dw) * s + 1.0, (dy + dh) * s + 1.0], group);
}

fn note_chained_fade_node(rt: &mut RuntimeCore, i: usize, target_sid: u16, r: [f32; 4], group: f32) {
    let n = rt.tree.node(i);
    let trunc = n.text().is_some_and(|t| t.truncate_fade);
    let paints = if trunc { 0 } else { rt.live_own_paints(i, group) + usize::from(n.vis.shadows.is_empty() && rt.motion.has_retreating_shadows(n.id)) };
    if trunc || paints >= 2 || (paints == 1 && crate::runtime::paint::helpers::tree_has_any_child(&rt.tree, &rt.scene, i, None)) {
        rt.paint.spatial.record_fade_iso_rect(target_sid, i as u32, r);
    }
}

#[cold] #[inline(never)]
pub(super) fn should_retry_paint_frame_cold(rt: &mut RuntimeCore, layers: &mut Vec<(usize, usize, usize)>, active_cache: &mut Option<ActiveCache>) -> bool {
    rt.paint.spatial.needs_retry && rt.abort_spatial_pass_for_retry(layers, active_cache)
}
