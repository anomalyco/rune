//! Outlined sticky inheritance helpers extracted from `paint/build/cold.rs`.
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::super::*;

impl PaintBuildColdStickyCoreExt for RuntimeCore {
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
    fn sticky_pinned_base_y(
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
    fn apply_sticky_inh_at_scale(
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
    fn apply_sticky_inh_active(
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

        let parent_band = node_parent
            .and_then(|p| crate::runtime::scroll::edge::sticky_band_for(&self.scroll.sticky_bands, p));
        if let Some(band) = parent_band {
            if let Some(band_top) = band.top
                && sticky_y.is_some_and(|(edge, ..)| edge == crate::el::StickyEdge::Top)
            {
                pinh_clips.1[1] = band_top;
            }
            if sticky_x.is_some() {
                if let Some(band_left) = band.left {
                    pinh_clips.1[0] = band_left;
                }
                if let Some(band_right) = band.right {
                    pinh_clips.1[2] = band_right;
                }
            }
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
            // When the opposite side of the same row also carries an active horizontal sticky
            // band (leading + trailing frozen groups), exempt the opposite slot too so frozen
            // cells never fade into the opposite frozen group's band.
            let opp_active = parent_band.is_some_and(|b| {
                if slot == 0 {
                    b.right.is_some()
                } else {
                    b.left.is_some()
                }
            });
            if opp_active {
                let opp_slot = 2 - slot;
                self.exempt_sticky_fade(i, viewport, opp_slot, pinh, pcold_buf);
                if !layers.is_empty() {
                    self.note_nested_sticky_sfb_exempt(i, viewport, opp_slot, layers);
                }
            }
        }
        self.scroll.stuck[i] = stuck_xy;
        if stuck_xy[1] > 0.0 {
            self.scroll.sticky_nodes.record_painted(i);
        }
        kids_fade
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildColdStickyCoreExt {
    fn exempt_sticky_fade(&self, i: usize, viewport: Option<usize>, slot: usize, pinh: &Inh, pcold_buf: &mut Option<InhCold>);
    fn sticky_pinned_base_y(&self, v: usize) -> (f32, f64, f32, Option<InhCold>);
    fn apply_sticky_inh_at_scale(&mut self, i: usize, node_parent: Option<usize>, p: &rune_motion::Presented, pinh: &mut Inh, pinh_clips: &mut ([f32; 4], [f32; 4]), pcold_buf: &mut Option<InhCold>, layers: &[(usize, usize, usize)], s: f32, scale_ratio: Option<f32>) -> f32;
    fn apply_sticky_inh_active(&mut self, i: usize, node_parent: Option<usize>, p: &rune_motion::Presented, sticky_y: Option<(crate::el::StickyEdge, f32, bool)>, sticky_x: Option<(crate::el::StickyEdge, f32)>, pinh: &mut Inh, pinh_clips: &mut ([f32; 4], [f32; 4]), pcold_buf: &mut Option<InhCold>, layers: &[(usize, usize, usize)]) -> f32;
    fn apply_sticky_inh_active_at_scale(&mut self, i: usize, node_parent: Option<usize>, p: &rune_motion::Presented, sticky_y: Option<(crate::el::StickyEdge, f32, bool)>, sticky_x: Option<(crate::el::StickyEdge, f32)>, pinh: &mut Inh, pinh_clips: &mut ([f32; 4], [f32; 4]), pcold_buf: &mut Option<InhCold>, layers: &[(usize, usize, usize)], s: f32, scale_ratio: Option<f32>) -> f32;
}
