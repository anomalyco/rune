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
    (rect, clip): ([f32; 4], [f32; 4]),
) -> ((Color, f32), Option<f32>, Option<f32>) {
    if cand.native_hole.is_some() {
        return ((Color::TRANSPARENT, 0.0), None, None);
    }
    let sample_fill = |rest: Color| {
        let c = if scene.store().is_animating(node_id, P_FILL) {
            scene.get(node_id, P_FILL).unwrap_or(rest)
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
                paint
                    .wayland_material_blurs
                    .push(crate::system_material::WaylandMaterialBlur {
                        rect,
                        radius,
                        clip,
                        opacity: material_opacity,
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
    scene: &Scene,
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
    let own_rest = rest.or_else(|| (animating && !steps).then(|| scene.rest(node_id)).flatten());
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
        if let Some(a) = self.tree.nodes[i].above.as_ref() {
            let path = &self.tree.nodes[i].path;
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
        let n = &self.tree.nodes[node_idx];
        let Some(v) = std::iter::successors(n.parent().filter(|_| n.above.is_none()), |&p| {
            self.tree.nodes[p]
                .parent()
                .filter(|_| self.tree.nodes[p].above.is_none())
        })
        .find(|&p| self.tree.nodes[p].scroll.is_some()) else {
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
        let vr = if snap_disabled || self.tree.nodes[v].vis_flags.no_pixel_snap() {
            [dx * s, dy * s, (dx + dw) * s, (dy + dh) * s]
        } else {
            let snap_px = |pt: f32| grid(pt, s) * s;
            [snap_px(dx), snap_px(dy), snap_px(dx + dw), snap_px(dy + dh)]
        };
        let axes = self.tree.nodes[v].scroll_axes;
        if axes.x() {
            mask[0] = mask[0].max(vr[0]);
            mask[2] = mask[2].min(vr[2]);
        }
        if axes.y() {
            mask[1] = mask[1].max(vr[1]);
            mask[3] = mask[3].min(vr[3]);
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
            parent = self.tree.nodes[p].parent();
        }
        for &p_u32 in chain.iter().rev() {
            let p = p_u32 as usize;
            let ancestor = &self.tree.nodes[p];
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
                            self.scene
                                .presented(ancestor.id)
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
        if self.retained_stationary_span_active()
            && let Some(sticky_node) = self.retained_stationary_span_exiting(to_parent)
        {
            let mut inner_sink = layers::LayerSink {
                nodes: &self.tree.nodes,
                instances: &mut self.instances,
                surfaces: &mut self.surfaces,
                marks: &mut self.marks,
                track_marks: self.track_marks,
                text: &mut self.text,
                commit_gen: self.commit.commit_gen(),
                layers,
                active_cache,
                glyph_count,
            };
            while let Some(&(owner, start, surface_start)) = inner_sink.layers.last() {
                if !std::iter::successors(Some(owner), |&p| inner_sink.nodes[p].parent())
                    .any(|p| p == sticky_node)
                {
                    break;
                }
                inner_sink.layers.pop();
                self.paint
                    .close_one_layer(&mut inner_sink, start, surface_start);
            }
            self.close_retained_stationary_span_if_node(sticky_node);
        }
        if self.retained_capture_exits(to_parent) {
            let depth = self.retained_capture_layer_depth();
            let mut inner_sink = layers::LayerSink {
                nodes: &self.tree.nodes,
                instances: &mut self.instances,
                surfaces: &mut self.surfaces,
                marks: &mut self.marks,
                track_marks: self.track_marks,
                text: &mut self.text,
                commit_gen: self.commit.commit_gen(),
                layers,
                active_cache,
                glyph_count,
            };
            while inner_sink.layers.len() > depth {
                let Some((_, start, surface_start)) = inner_sink.layers.pop() else {
                    break;
                };
                self.paint
                    .close_one_layer(&mut inner_sink, start, surface_start);
            }
            self.close_open_retained_capture();
        }
        let mut sink = layers::LayerSink {
            nodes: &self.tree.nodes,
            instances: &mut self.instances,
            surfaces: &mut self.surfaces,
            marks: &mut self.marks,
            track_marks: self.track_marks,
            text: &mut self.text,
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
