//! Outlined cold and slow-path paint helpers for `build`, `primitives`, `pose`, and `layers`.
//!
//! Keeping rare branches (unresolved anchor suppression, self-origin containment, native/Wayland/
//! Windows system-material resolution, active sticky headers, scroll-viewport rounded-clip walks,
//! raised-ancestor layer reopening, and non-empty layer-stack drains) out of line shrinks caller
//! stack frames and callee-saved register spills across 180 Hz `RuntimeCore::build` passes.
use super::*;

pub(super) struct MaterialCandidate {
    pub(super) native_hole: Option<f32>,
    pub(super) wayland: Option<(f32, f32, f32)>,
    #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
    pub(super) draw: Option<(crate::system_material::MaterialDraw, f32)>,
}

/// Whether a `system_material` element's own box (ignoring outer box-shadow bleed) reaches into
/// its effective clip and viewport. Inside `El::cache()`, only clips inside the cache cull here;
/// `close_cached_layer` applies the cache's outer clip and viewport on both paint and elision so
/// cached materials reappear if the cache later translates back into view.
#[inline]
pub(super) fn material_box_in_view(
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
pub(super) fn record_node_material_cold(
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
            let draw = crate::system_material::MaterialDraw {
                id: n.id,
                material,
                rect: [r[0], r[1], w, h],
                radius,
                continuous,
                opacity: material_opacity,
                params,
            };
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
                #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
                draw: Some((draw, hole_r)),
            };
        }
        paint.material_fallbacks.push(n.id);
    }
    MaterialCandidate {
        native_hole: None,
        wayland: None,
        #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
        draw: None,
    }
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_material_fill_cold(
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
    #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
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
#[allow(clippy::too_many_arguments)]
pub(super) fn apply_self_origin_contain_cold(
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

impl RuntimeCore {
    #[cold]
    #[inline(never)]
    pub(super) fn suppress_unresolved_anchor_cold(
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

    fn exempt_sticky_fade(
        &self,
        i: usize,
        viewport: Option<usize>,
        slot: usize,
        pinh: &Inh,
        pcold_buf: &mut Option<InhCold>,
    ) {
        let Some(viewport) = viewport.filter(|&v| self.tree.nodes[v].scroll_edges.fade > 0.0)
        else {
            return;
        };
        let Some(parent) = self.tree.nodes[i].parent() else {
            return;
        };
        let (w0, o0) = self.sticky_fade(parent, viewport, slot, false);
        let (w1, o1) = self.sticky_fade(parent, viewport, slot, true);
        let pcold = pcold_buf.get_or_insert_with(|| *self.paint.inh_cold_of(pinh));
        pcold.fade[slot] = w0;
        pcold.fade_origin[slot] = o0;
        pcold.paint_fade[slot] = w1;
        pcold.paint_fade_origin[slot] = o1;
    }

    /// Pre-scroll vertical rigid translation `(rigid_y, rigid_err, snap_contain_y, outer_scroll)`
    /// for a vertical sticky element pinned to scroll viewport `v`'s edge.
    pub(in crate::runtime) fn sticky_pinned_base_y(
        &self,
        v: usize,
    ) -> (f32, f64, f32, Option<InhCold>) {
        let Some(&v_inh) = self.paint.inh_scratch.get(v) else {
            return (0.0, 0.0, 0.0, None);
        };
        let vn = &self.tree.nodes[v];
        let v_cold = self.paint.inh_cold_of(&v_inh);
        let snap_contain_y = v_cold.snap_contain[1];
        let self_contained = vn.vis.cold.get().and_then(|c| c.paint_contain)
            == Some(crate::el::PaintContain::SelfOrigin);
        if self_contained || vn.above.is_some() {
            return (snap_contain_y, 0.0, snap_contain_y, None);
        }
        let base_inh = vn
            .parent()
            .and_then(|p| self.paint.inh_scratch.get(p).copied())
            .unwrap_or_else(|| self.root_inh());
        let base_cold = *self.paint.inh_cold_of(&base_inh);
        let rdy = self.paint.row_dy_at(v);
        let vorig = self.virtual_growth_origin(v);
        let vstuck = self.scroll.stuck.get(v).map_or(0.0, |s| s[1]);
        let contain_delta = snap_contain_y - base_cold.snap_contain[1];
        let (rigid_y, rigid_err) = if rdy == 0.0 && vorig == 0.0 && vstuck == 0.0 {
            if contain_delta == 0.0 {
                (base_inh.rigid[1], base_cold.scroll_rigid_err)
            } else {
                let mut ry = base_inh.rigid[1];
                let mut re = base_cold.scroll_rigid_err;
                if re != 0.0 {
                    scroll_pose::add_f32_err(&mut ry, &mut re, contain_delta);
                } else {
                    ry += contain_delta;
                }
                (ry, re)
            }
        } else {
            let drawn = self
                .scroll
                .scrolls
                .get(&vn.id)
                .map_or(0.0, |st| st.drawn.y());
            let sum = (f64::from(v_inh.rigid[1]) + v_cold.scroll_rigid_err) + drawn;
            let ry = sum as f32;
            let re = if base_cold.in_scroll {
                sum - f64::from(ry)
            } else {
                0.0
            };
            (ry, re)
        };
        let outer_scroll = base_cold.in_scroll.then_some(base_cold);
        (rigid_y, rigid_err, snap_contain_y, outer_scroll)
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_sticky_inh_at_scale(
        &mut self,
        i: usize,
        node_parent: Option<usize>,
        p: &rune_motion::Presented,
        pinh: &mut Inh,
        pinh_clips: &mut ([f32; 4], [f32; 4]),
        pcold_buf: &mut Option<InhCold>,
        layers: &[(usize, usize, usize)],
        s: f32,
        scale_ratio: Option<f32>,
    ) -> f32 {
        let sticky_y = self.sticky_y_of(i);
        let sticky_x = self.sticky_x_of(i);
        if sticky_y.is_none() && sticky_x.is_none() {
            return 1.0;
        }
        self.apply_sticky_inh_active_at_scale(
            i, node_parent, p, sticky_y, sticky_x, pinh, pinh_clips, pcold_buf, layers, s,
            scale_ratio,
        )
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_sticky_inh_active(
        &mut self,
        i: usize,
        node_parent: Option<usize>,
        p: &rune_motion::Presented,
        sticky_y: Option<(crate::el::StickyEdge, f32, bool)>,
        sticky_x: Option<(crate::el::StickyEdge, f32)>,
        pinh: &mut Inh,
        pinh_clips: &mut ([f32; 4], [f32; 4]),
        pcold_buf: &mut Option<InhCold>,
        layers: &[(usize, usize, usize)],
    ) -> f32 {
        self.apply_sticky_inh_active_at_scale(
            i, node_parent, p, sticky_y, sticky_x, pinh, pinh_clips, pcold_buf, layers,
            self.env.scale, None,
        )
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn apply_sticky_inh_active_at_scale(
        &mut self,
        i: usize,
        node_parent: Option<usize>,
        p: &rune_motion::Presented,
        sticky_y: Option<(crate::el::StickyEdge, f32, bool)>,
        sticky_x: Option<(crate::el::StickyEdge, f32)>,
        pinh: &mut Inh,
        pinh_clips: &mut ([f32; 4], [f32; 4]),
        pcold_buf: &mut Option<InhCold>,
        layers: &[(usize, usize, usize)],
        s: f32,
        scale_ratio: Option<f32>,
    ) -> f32 {
        // `El::stuck_fade`: how much of a stuck header's title shows.
        let mut kids_fade = 1.0f32;
        let own_off = self
            .scene
            .get(self.tree.nodes[i].id, prop::OFFSET)
            .unwrap_or(rune_motion::Vec2::ZERO);
        let (top, left) = (
            p.rect.y - own_off.y + pinh.dy,
            p.rect.x - own_off.x + pinh.dx,
        );
        let row_h = self.paint.row_h_at(i);
        let h = if row_h >= 0.0 { row_h } else { p.rect.h };
        let rect = [top, top + h, left, left + p.rect.w];
        let mut stuck_xy = [0.0f32; 2];

        if let Some(&(_, band_top)) = self
            .scroll
            .sticky_bands
            .iter()
            .find(|b| Some(b.0) == node_parent)
        {
            pinh_clips.1[1] = band_top;
        }
        if let Some((edge, inset, tail)) = sticky_y {
            if let Some(parent) = node_parent
                && let Some(anc_bottom_px) =
                    self.virtual_sticky_ancestor_clip_top_px(i, parent, edge, s, scale_ratio)
            {
                pinh_clips.0[1] = pinh_clips.0[1].max(anc_bottom_px);
                pinh_clips.1[1] = pinh_clips.1[1].max(anc_bottom_px);
            }
            let (frame, viewport) = self.sticky_frame_of(i, edge);
            let eff_inset = if tail { inset - h } else { inset };
            let dy = sticky::shift(edge, eff_inset, rect, frame);
            stuck_xy[1] = dy;
            if edge == crate::el::StickyEdge::Top {
                kids_fade = self.stuck_fade(i, top + dy, pinh.dy);
            }
            pinh.dy += dy;
            pinh.scroll_rigid(1, dy);
            // When pinned to the viewport's sticky edge (including already flush at `scroll == 0`),
            // rebase vertical rigid snap and scroll phase to the viewport's own pre-scroll state.
            // Keeping the document-to-edge offset `-(H - edge)` inside `pinh.rigid[1]` while
            // dropping `snap_phase` would evaluate `round(H) + round(edge - H)` instead of
            // `round(edge)`, causing a 1 px backward jump or gap on non-flush sticky headers.
            // Include a flush header whose enclosing section has collapsed to the header's own
            // height (`frame[3] == rect[1]` for Top, `frame[2] == rect[0]` for Bottom) so settling
            // a detached `keep_on_screen` fold at the viewport edge keeps the rebased viewport snap
            // frame instead of shifting stationary header glyphs by 1 device pixel.
            let pinned_to_edge = match edge {
                crate::el::StickyEdge::Top => {
                    frame[0].is_finite()
                        && ((top + dy) - (frame[0] + eff_inset)).abs() <= 1e-3
                        && (dy > 0.0 || frame[3] >= rect[1] - 1e-3)
                }
                crate::el::StickyEdge::Bottom => {
                    frame[1].is_finite()
                        && ((rect[1] + dy) - (frame[1] - eff_inset)).abs() <= 1e-3
                        && (dy < 0.0 || frame[2] <= rect[0] + 1e-3)
                }
                crate::el::StickyEdge::Left | crate::el::StickyEdge::Right => false,
            };
            if pinned_to_edge && let Some(v) = viewport {
                let (rigid_y, rigid_err, snap_contain_y, outer_scroll) =
                    self.sticky_pinned_base_y(v);
                pinh.rigid[1] = rigid_y;
                let c = pcold_buf
                    .as_ref()
                    .unwrap_or_else(|| self.paint.inh_cold_of(pinh));
                let need_cold = match outer_scroll {
                    Some(oc) => {
                        !c.in_scroll
                            || c.snap_phase != oc.snap_phase
                            || c.snap_phase_err != oc.snap_phase_err
                            || c.snap_phase_exact != oc.snap_phase_exact
                            || c.snap_shift_int != oc.snap_shift_int
                            || c.scroll_dy_err != oc.scroll_dy_err
                            || c.scroll_rigid_err != rigid_err
                            || c.exact_anchor_y != oc.exact_anchor_y
                            || c.exact_anchor_to_y != oc.exact_anchor_to_y
                            || c.has_exact_anchor != oc.has_exact_anchor
                            || c.snap_contain[1] != snap_contain_y
                            || c.rigid_gliding[1] != oc.rigid_gliding[1]
                            || c.rigid_corr[1] != oc.rigid_corr[1]
                    }
                    None => {
                        c.in_scroll
                            || c.snap_phase != 0.0
                            || c.snap_phase_err != 0.0
                            || c.snap_phase_exact != 0.0
                            || c.snap_shift_int != 0
                            || c.scroll_dy_err != 0.0
                            || c.scroll_rigid_err != 0.0
                            || c.has_exact_anchor
                            || c.snap_contain[1] != snap_contain_y
                            || c.rigid_gliding[1]
                            || c.rigid_corr[1] != 0.0
                    }
                };
                if need_cold {
                    let pc = pcold_buf.get_or_insert_with(|| *self.paint.inh_cold_of(pinh));
                    if let Some(oc) = outer_scroll {
                        pc.snap_phase = oc.snap_phase;
                        pc.snap_phase_err = oc.snap_phase_err;
                        pc.snap_phase_exact = oc.snap_phase_exact;
                        pc.snap_shift_int = oc.snap_shift_int;
                        pc.scroll_dy_err = oc.scroll_dy_err;
                        pc.scroll_rigid_err = rigid_err;
                        pc.exact_anchor_y = oc.exact_anchor_y;
                        pc.exact_anchor_to_y = oc.exact_anchor_to_y;
                        pc.has_exact_anchor = oc.has_exact_anchor;
                        pc.rigid_gliding[1] = oc.rigid_gliding[1];
                        pc.rigid_corr[1] = oc.rigid_corr[1];
                        pc.in_scroll = true;
                    } else {
                        pc.clear_scroll_snap();
                    }
                    pc.snap_contain[1] = snap_contain_y;
                }
            }
            let slot = if edge == crate::el::StickyEdge::Top {
                1
            } else {
                3
            };
            self.exempt_sticky_fade(i, viewport, slot, pinh, pcold_buf);
            if !layers.is_empty() {
                self.note_nested_sticky_sfb_exempt(i, viewport, slot, layers);
            }
        }
        if let Some((edge, inset)) = sticky_x {
            let (frame, viewport) = self.sticky_frame_of(i, edge);
            let dx = sticky::shift(edge, inset, rect, frame);
            stuck_xy[0] = dx;
            pinh.dx += dx;
            pinh.scroll_rigid(0, dx);
            if dx != 0.0
                && pcold_buf
                    .as_ref()
                    .unwrap_or_else(|| self.paint.inh_cold_of(pinh))
                    .rigid_gliding[0]
            {
                let pc = pcold_buf.get_or_insert_with(|| *self.paint.inh_cold_of(pinh));
                pc.rigid_gliding[0] = false;
                pc.rigid_corr[0] = 0.0;
            }
            let slot = if edge == crate::el::StickyEdge::Left {
                0
            } else {
                2
            };
            self.exempt_sticky_fade(i, viewport, slot, pinh, pcold_buf);
            if !layers.is_empty() {
                self.note_nested_sticky_sfb_exempt(i, viewport, slot, layers);
            }
        }
        self.scroll.stuck[i] = stuck_xy;
        kids_fade
    }

    #[cold]
    #[inline(never)]
    pub(super) fn clamp_to_scroll_viewport_cold(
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
    pub(super) fn reopen_raised_layers(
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
    pub(super) fn close_layers_slow(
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
