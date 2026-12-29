//! High-precision vertical scroll-phase paint geometry (`f64` root-space origin and scroll phase
//! cancellation), applied independently of box-edge snapping (`El::pixel_snap(false)` and turned
//! subtrees keep unquantized fills, borders, and clips while still cancelling vertical reflow).
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

use crate::runtime::paint::inh::quantize_px_f64;
#[doc(hidden)] pub mod rigid;
#[doc(hidden)] pub use crate::runtime::paint::inh::{add_f32_err, add_f64_err, quantize_rigid_y};

#[inline]
#[doc(hidden)] pub fn wrap_phase_quad(r_raw: f64, e_raw: f64, k_base: i64) -> (f32, f64, f64, i64) {
    let q = (r_raw * 64.0).round() as i64;
    let rq = q.rem_euclid(64);
    let centered_q = if rq >= 32 { rq - 64 } else { rq };
    let wrap_int = (q - centered_q) / 64;
    let new_r = centered_q as f32 / 64.0 + 0.0;
    let err = (r_raw - wrap_int as f64) - f64::from(new_r);
    let new_r_err = if err.abs() < 1e-11 { 0.0 } else { err };
    let exact = e_raw - wrap_int as f64;
    let new_e = if exact.abs() < 1e-11 { 0.0 } else { exact };
    (new_r, new_r_err, new_e, k_base.saturating_add(wrap_int))
}

#[inline]
fn shift_phase_quad(cold: &mut InhCold, delta_px: f64) {
    if delta_px == 0.0 || !delta_px.is_finite() {
        return;
    }
    let d_rem = delta_px.rem_euclid(1.0);
    let d_int = (delta_px - d_rem).round() as i64;
    let r_raw = f64::from(cold.snap_phase) + cold.snap_phase_err + d_rem;
    let e_raw = cold.snap_phase_exact + d_rem;
    (cold.snap_phase, cold.snap_phase_err, cold.snap_phase_exact, cold.snap_shift_int) =
        wrap_phase_quad(r_raw, e_raw, cold.snap_shift_int.saturating_add(d_int));
}

/// Composes an inner scroll viewport's `(rigid_px, rigid_err, exact_px, shift_int)` quad into
/// `cold` while preserving both inherited and incoming exact rigid phase residuals
/// (`snap_phase_err`).
#[inline]
#[doc(hidden)] pub fn combine_phase_quad(cold: &mut InhCold, b: (f32, f64, f64, i64)) {
    let r_raw = f64::from(cold.snap_phase) + cold.snap_phase_err + f64::from(b.0) + b.1;
    let e_raw = cold.snap_phase_exact + b.2;
    if !r_raw.is_finite() || !e_raw.is_finite() {
        (cold.snap_phase, cold.snap_phase_err, cold.snap_phase_exact, cold.snap_shift_int) =
            (0.0, 0.0, 0.0, 0);
        return;
    }
    let r_rem = r_raw.rem_euclid(1.0);
    let r_int = (r_raw - r_rem).round() as i64;
    (cold.snap_phase, cold.snap_phase_err, cold.snap_phase_exact, cold.snap_shift_int) =
        wrap_phase_quad(
            r_rem,
            e_raw - r_int as f64,
            cold.snap_shift_int.saturating_add(b.3).saturating_add(r_int),
        );
}

/// Applies growth `row_dy` onto `pinh.dy` and `pinh.rigid[1]`, tracking `f64` residuals inside
/// scroll viewports for continuous spring offsets and compensating per-list growth virtual
/// origins (`virtual_origin = v.before`) so changing a mount window never moves visible content
/// while keeping `pinh.rigid[1]` window-relative for `PaintKeep` scroll-shift copies.
#[inline]
#[allow(clippy::too_many_arguments)]
fn apply_row_dy_exact(
    pinh: &mut Inh,
    pcold_buf: &mut Option<InhCold>,
    paint: &paint_state::PaintState,
    rdy: f32,
    rdy_exact: f64,
    has_row_phase: bool,
    virtual_origin: f64,
    virtual_sub_err: f64,
    s: f32,
) {
    if rdy == 0.0 && rdy_exact == 0.0 && virtual_origin == 0.0 && virtual_sub_err == 0.0 {
        return;
    }
    let cur_cold = paint.inh_cold_of(pinh);
    let need_err = cur_cold.in_scroll
        && (has_row_phase
            || virtual_origin != 0.0
            || virtual_sub_err != 0.0
            || cur_cold.scroll_dy_err != 0.0
            || cur_cold.scroll_rigid_err != 0.0
            || rdy_exact != f64::from(rdy)
            || (rdy != 0.0
                && (grid(rdy, s) != rdy
                    || f64::from(pinh.dy) + f64::from(rdy) != f64::from(pinh.dy + rdy)
                    || f64::from(pinh.rigid[1]) + f64::from(rdy) != f64::from(pinh.rigid[1] + rdy))));
    if !need_err {
        let total = (rdy_exact + virtual_origin) as f32;
        pinh.dy += total;
        pinh.grow_rigid(total);
        return;
    }
    let pc = pcold_buf.get_or_insert_with(|| *cur_cold);
    let total64 = rdy_exact + virtual_origin;
    let total32 = total64 as f32;
    let wide = total64 != f64::from(total32)
        || virtual_origin.abs() >= crate::el::virtual_list::VIRTUAL_REBASE_THRESHOLD;
    if virtual_origin != 0.0 && (paint.inh_mod_of(pinh).scale - 1.0).abs() > 1e-5 {
        // Inside an already-scaled ancestor layer, keep `virtual_origin` non-rigid so its
        // integer device-pixel part does not scale by `pinh.scale` into a fractional rigid shift.
        if wide {
            add_f64_err(&mut pinh.dy, &mut pc.scroll_dy_err, total64);
        } else {
            add_f32_err(&mut pinh.dy, &mut pc.scroll_dy_err, total32);
        }
        if rdy_exact != 0.0 {
            if rdy_exact != f64::from(rdy) {
                add_f64_err(&mut pinh.rigid[1], &mut pc.scroll_rigid_err, rdy_exact);
            } else {
                add_f32_err(&mut pinh.rigid[1], &mut pc.scroll_rigid_err, rdy);
            }
        }
    } else {
        if rdy_exact != 0.0 || virtual_origin != 0.0 {
            if wide {
                add_f64_err(&mut pinh.dy, &mut pc.scroll_dy_err, total64);
                add_f64_err(&mut pinh.rigid[1], &mut pc.scroll_rigid_err, total64);
            } else {
                add_f32_err(&mut pinh.dy, &mut pc.scroll_dy_err, total32);
                add_f32_err(&mut pinh.rigid[1], &mut pc.scroll_rigid_err, total32);
            }
        }
        if virtual_origin != 0.0 && s > 0.0 && s.is_finite() {
            shift_phase_quad(pc, -virtual_origin * f64::from(s));
        }
    }
    if virtual_sub_err != 0.0 {
        pc.scroll_dy_err += virtual_sub_err;
    }
}

impl PaintBuildScrollPoseCoreExt for RuntimeCore {
    #[inline]
    fn snaps_scroll_y(&self, s: f32) -> bool {
        self.host.renderer_kind.is_cpu() || rigid::should_snap_scroll_to_pixels(s, self.text.draws_outline_glides())
    }

    #[inline]
    fn enclosing_scroll_row_ctx(&self, i: usize, own_rdy_exact: f64) -> Option<(usize, bool, bool, f64)> {
        let mut anc_had_phase = false;
        let mut anc_had_dy = false;
        let mut cum_row_dy = own_rdy_exact;
        let mut cur = if self.tree.node(i).above.is_some() {
            return None;
        } else {
            self.tree.node(i).parent()
        };
        while let Some(anc) = cur {
            let n = self.tree.node(anc);
            if n.scroll.is_some() && n.scroll_axes.y() {
                return Some((anc, anc_had_phase, anc_had_dy, cum_row_dy));
            }
            if self.paint.row_phase_pt_at(anc) != 0.0 {
                anc_had_phase = true;
            }
            let anc_dy = if !self.paint.row_dy_exact.is_empty() {
                self.paint.row_dy_exact_at(anc)
            } else {
                f64::from(self.paint.row_dy_at(anc))
            };
            if anc_dy != 0.0 {
                anc_had_dy = true;
                cum_row_dy += anc_dy;
            }
            if n.above.is_some() {
                return None;
            }
            cur = n.parent();
        }
        None
    }

    /// Applies growth `row_dy` (exact `f64`), virtual-list `scene_origin`, causal pinned-growth
    /// below-fold phase (`row_phase_pt`), and stationary/moving below-fold cohort `RigidGlide`.
    #[inline]
    fn apply_row_pose(
        &mut self,
        i: usize,
        pinh: &mut Inh,
        pcold_buf: &mut Option<InhCold>,
        s: f32,
    ) {
        let rdy = self.paint.row_dy_at(i);
        let rdy_exact = if !self.paint.row_dy_exact.is_empty() {
            self.paint.row_dy_exact_at(i)
        } else {
            f64::from(rdy)
        };
        let row_phase_pt = self.paint.row_phase_pt_at(i);
        let virtual_origin = self.virtual_growth_origin(i);
        let virtual_sub_err = self.virtual_child_sub_err(i);
        if rdy == 0.0 && rdy_exact == 0.0 && row_phase_pt == 0.0 && virtual_origin == 0.0 && virtual_sub_err == 0.0 {
            return;
        }
        self.apply_row_pose_active_cold(i, pinh, pcold_buf, (rdy, rdy_exact, row_phase_pt, virtual_origin, virtual_sub_err), s);
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn apply_row_pose_active_cold(&mut self, i: usize, pinh: &mut Inh, pcold_buf: &mut Option<InhCold>, (rdy, rdy_exact, row_phase_pt, virtual_origin, virtual_sub_err): (f32, f64, f64, f64, f64), s: f32) {
        apply_row_dy_exact(
            pinh, pcold_buf, &self.paint, rdy, rdy_exact, row_phase_pt != 0.0, virtual_origin, virtual_sub_err, s,
        );
        if (row_phase_pt == 0.0 && rdy_exact == 0.0) || !s.is_finite() || s <= 0.0 {
            return;
        }
        let cur_cold = pcold_buf.unwrap_or_else(|| *self.paint.inh_cold_of(pinh));
        if !cur_cold.in_scroll || (self.paint.inh_mod_of(pinh).scale - 1.0).abs() > 1e-5 {
            return;
        }
        let Some((scroll_idx, anc_had_phase, anc_had_dy, cum_row_dy)) = self.enclosing_scroll_row_ctx(i, rdy_exact) else {
            return;
        };
        let scroll_id = self.tree.node(scroll_idx).id;
        let Some(st) = self.scroll.scrolls.get(&scroll_id) else {
            return;
        };
        let Some(paint_scroll_idx) = st.paint_scroll_idx.filter(|&si| si == scroll_idx) else {
            return;
        };
        let (drawn_now, exact_now, s64) = (st.paint_drawn_y, st.paint_exact_y, f64::from(s));
        let direct_y = st.user_hand_moving();
        let touch_y = self.pointer.touch_scroll().is_some_and(|ts| ts.id() == scroll_id && !ts.horizontal());
        let scroll_driven = matches!(
            st.mode,
            scroll_mode::ScrollMode::Wheel { .. }
                | scroll_mode::ScrollMode::Glide { .. }
                | scroll_mode::ScrollMode::Momentum { .. }
        ) || st.slack.height() != 0.0
            || touch_y;
        let pinned_tracking = st.pinned() && !direct_y && !scroll_driven;
        let aim_y = if pinned_tracking { self.viewport_pinned_aim_y(paint_scroll_idx, st) } else { None };
        let n = self.tree.node(i);
        let own_rigid = n.scroll.is_some() || n.scroll_axes.x() || n.growth.is_some();
        let node_id = n.id;
        // When `row_phase_pt == 0.0` (e.g. a reversed fold whose prefix cancelled back to zero while
        // `row_dy` still settles) under an unpinned viewport, keep inheriting the viewport's glide
        // unless this row already owns an active track that needs to settle cleanly.
        if row_phase_pt == 0.0 && aim_y.is_none() && !self.paint.pixel_snap.or_init().has_active_rigid(node_id) {
            return;
        }
        let anc_cancelled = anc_had_phase || (aim_y.is_some() && anc_had_dy);
        let quant_cancel = if anc_cancelled {
            0.0
        } else {
            let u_exact = exact_now - cum_row_dy - row_phase_pt;
            let u_drawn = crate::runtime::scroll::drawn::grid_f64(u_exact, s);
            (drawn_now - exact_now) - (u_drawn - u_exact)
        };
        let exact_shift_px = row_phase_pt * s64;
        let rigid_shift_px = (row_phase_pt + quant_cancel) * s64;
        let pc = pcold_buf.get_or_insert(cur_cold);
        if (row_phase_pt != 0.0 || quant_cancel != 0.0) && rigid_shift_px.is_finite() && exact_shift_px.is_finite() {
            combine_phase_quad(pc, wrap_phase_quad(rigid_shift_px, exact_shift_px, 0));
        }
        let row_raw = [
            pixel_snap::quantize_px(pinh.rigid[0] * s),
            quantize_rigid_y(pinh.rigid[1], pc.scroll_rigid_err, pc.snap_phase, pc.snap_phase_err, s),
        ];
        let snap_to_px = self.snaps_scroll_y(s);
        let masked = self.paint.is_masked_snapshot_pass();
        if let Some(aim) = aim_y {
            let rem_screen_pt = (exact_now - aim) - cum_row_dy;
            if rem_screen_pt.abs() * s64 <= f64::from(pixel_snap::RIGID_EPS) {
                if !masked && !own_rigid {
                    if !snap_to_px && self.paint.pixel_snap.or_init().has_active_rigid(node_id) {
                        let (corr, gliding) = self.paint.pixel_snap.or_insert().rigid_glide_targeted(
                            node_id, row_raw, [false, false], [false, false], [false, false], [None, None], true,
                        );
                        (pc.rigid_corr[1], pc.rigid_gliding[1]) = (corr[1], gliding[1]);
                        return;
                    }
                    self.paint.pixel_snap.or_insert().rest_rigid(node_id, row_raw);
                }
                (pc.rigid_corr[1], pc.rigid_gliding[1]) = (0.0, false);
            } else if snap_to_px {
                if !masked && !own_rigid {
                    self.paint.pixel_snap.or_insert().rest_rigid(node_id, row_raw);
                }
                (pc.rigid_corr[1], pc.rigid_gliding[1]) = (0.0, false);
            } else if !masked && !own_rigid {
                let target_px = (f64::from(pinh.rigid[1]) + pc.scroll_rigid_err + rem_screen_pt) * s64
                    + f64::from(pc.snap_phase)
                    + pc.snap_phase_err;
                let target_raw_y = target_px.is_finite().then(|| quantize_px_f64(target_px));
                let (corr, gliding) = self.paint.pixel_snap.or_insert().rigid_glide_targeted(
                    node_id, row_raw, [false, true], [false, false], [false, true], [None, target_raw_y], true,
                );
                (pc.rigid_corr[1], pc.rigid_gliding[1]) = (corr[1], gliding[1]);
            }
        } else if snap_to_px {
            if !masked && !own_rigid {
                self.paint.pixel_snap.or_insert().rest_rigid(node_id, row_raw);
            }
            (pc.rigid_corr[1], pc.rigid_gliding[1]) = (0.0, false);
        } else if !masked && !own_rigid {
            let moving_y = scroll_driven || cum_row_dy.abs() > 1e-4;
            if moving_y || direct_y || self.paint.pixel_snap.or_init().has_active_rigid(node_id) {
                let (corr, gliding) = self.paint.pixel_snap.or_insert().rigid_glide_scroll(
                    node_id, row_raw, [false, moving_y], [false, direct_y], [false, false], [false, false], [None, None], true,
                );
                (pc.rigid_corr[1], pc.rigid_gliding[1]) = (corr[1], gliding[1]);
            } else {
                self.paint.pixel_snap.or_insert().rest_rigid(node_id, row_raw);
                (pc.rigid_corr[1], pc.rigid_gliding[1]) = (0.0, false);
            }
        }
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn growth_row_snapped_bottom_for(
        &self,
        i: usize,
        exact_override: Option<rune_motion::Rect>,
        rest: Option<rune_motion::Rect>,
        presented_y: f32,
        r_paint_exact_bottom: f32,
        row_h: f32,
        off_d_rest_y: f32,
        pinh: &Inh,
        pcold: &InhCold,
        rigid_px_y: f32,
        scale: f32,
    ) -> Option<f32> {
        let n = self.tree.node(i);
        let rest_h = if self.is_exiting(n.id) { 0.0 } else { self.node_h(n) };
        let own_phase = self.paint.row_phase_pt_at(i);
        let after_delta = self.paint.row_after_phase_pt_at(i) - own_phase;
        let after_phase = if (after_delta != 0.0 || (row_h >= 0.0 && (row_h - rest_h).abs() > 1e-4))
            && pcold.in_scroll
            && scale > 0.0
            && scale.is_finite()
        {
            let own_rdy = if !self.paint.row_dy_exact.is_empty() {
                self.paint.row_dy_exact_at(i)
            } else {
                f64::from(self.paint.row_dy_at(i))
            };
            self.enclosing_scroll_row_ctx(i, own_rdy).and_then(|(scroll_idx, anc_had_phase, anc_had_dy, cum_row_dy)| {
                let scroll_id = self.tree.node(scroll_idx).id;
                let st = self.scroll.scrolls.get(&scroll_id)?;
                let paint_idx = st.paint_scroll_idx.filter(|&si| si == scroll_idx)?;
                let touch_y = self
                    .pointer
                    .touch_scroll()
                    .is_some_and(|ts| ts.id() == scroll_id && !ts.horizontal());
                let scroll_driven = matches!(
                    st.mode,
                    scroll_mode::ScrollMode::Wheel { .. }
                        | scroll_mode::ScrollMode::Glide { .. }
                        | scroll_mode::ScrollMode::Momentum { .. }
                ) || st.slack.height() != 0.0
                    || touch_y;
                let pinned_tracking = st.pinned() && !st.user_hand_moving() && !scroll_driven;
                let self_cancelled = own_phase != 0.0 || anc_had_phase || (pinned_tracking && (own_rdy != 0.0 || anc_had_dy));
                let dh_row = f64::from(row_h) - f64::from(rest_h);
                let quant_cancel = if self_cancelled {
                    0.0
                } else {
                    let u_exact = st.paint_exact_y - (cum_row_dy + dh_row) - after_delta;
                    let u_drawn = crate::runtime::scroll::drawn::grid_f64(u_exact, scale);
                    (st.paint_drawn_y - st.paint_exact_y) - (u_drawn - u_exact)
                };
                let aim_y = if pinned_tracking { self.viewport_pinned_aim_y(paint_idx, st) } else { None };
                let rem_after_pt = aim_y.map(|aim| (st.paint_exact_y - aim) - (cum_row_dy + dh_row));
                let stationary = rem_after_pt.is_some_and(|rem| {
                    rem.abs() * f64::from(scale) <= f64::from(pixel_snap::RIGID_EPS)
                });
                let after_corr = if !stationary && pcold.rigid_gliding[1] {
                    rem_after_pt.and_then(|rem| {
                        let s64 = f64::from(scale);
                        let mut b_cold = *pcold;
                        let rigid_shift_px = (after_delta + quant_cancel) * s64;
                        let exact_shift_px = after_delta * s64;
                        if rigid_shift_px.is_finite() && exact_shift_px.is_finite() {
                            combine_phase_quad(&mut b_cold, wrap_phase_quad(rigid_shift_px, exact_shift_px, 0));
                        }
                        let mut b_rigid_pt = pinh.rigid[1];
                        let mut b_rigid_err = b_cold.scroll_rigid_err;
                        add_f32_err(&mut b_rigid_pt, &mut b_rigid_err, row_h - rest_h);
                        let target_px = (f64::from(b_rigid_pt) + b_rigid_err + rem) * s64
                            + f64::from(b_cold.snap_phase)
                            + b_cold.snap_phase_err;
                        target_px.is_finite().then(|| {
                            let b_target_raw = quantize_px_f64(target_px);
                            let tc = (b_target_raw + 0.5).floor() - b_target_raw;
                            if tc.abs() < pixel_snap::RIGID_EPS { 0.0 } else { tc }
                        })
                    })
                } else {
                    None
                };
                Some((after_delta, quant_cancel, stationary, after_corr))
            })
        } else {
            None
        };
        growth_row_snapped_bottom_with(
            self.scene_ctx(), n.id, exact_override, rest, presented_y, r_paint_exact_bottom,
            row_h, rest_h, off_d_rest_y, pinh, pcold, rigid_px_y, after_phase, scale,
        )
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildScrollPoseCoreExt {
    fn snaps_scroll_y(&self, s: f32) -> bool;
    fn enclosing_scroll_row_ctx(&self, i: usize, own_rdy_exact: f64) -> Option<(usize, bool, bool, f64)>;
    fn apply_row_pose(&mut self, i: usize, pinh: &mut Inh, pcold_buf: &mut Option<InhCold>, s: f32);
    fn apply_row_pose_active_cold(&mut self, i: usize, pinh: &mut Inh, pcold_buf: &mut Option<InhCold>, arg0: (f32, f64, f64, f64, f64), s: f32);
    fn growth_row_snapped_bottom_for(&self, i: usize, exact_override: Option<rune_motion::Rect>, rest: Option<rune_motion::Rect>, presented_y: f32, r_paint_exact_bottom: f32, row_h: f32, off_d_rest_y: f32, pinh: &Inh, pcold: &InhCold, rigid_px_y: f32, scale: f32) -> Option<f32>;
}

#[inline]
fn snap_if_grid_f64(v: f64) -> f64 {
    let q = f64::from(quantize_px_f64(v));
    if (v - q).abs() < 1e-3 { q } else { v }
}

#[inline]
#[doc(hidden)] pub fn apply_size_frac_y64(y0: f64, y1: f64, origin: Option<[f32; 2]>, frac: Option<f32>) -> (f64, f64) {
    let Some(f) = frac else { return (y0, y1) };
    let o = f64::from(origin.map_or(0.5, |p| p[1]));
    let span = y1 - y0;
    let a = y0 + o * span;
    let scaled = span * f64::from(f);
    (a - o * scaled, a + (1.0 - o) * scaled)
}

/// Phase-compensated high-precision vertical paint geometry for a node inside scroll.
#[doc(hidden)] pub struct ScrollPoseY {
    #[doc(hidden)] pub r_paint_exact: [f32; 4],
    #[doc(hidden)] pub unscaled_px: [f32; 4],
    #[doc(hidden)] pub pivot_y_px: Option<f32>,
    #[doc(hidden)] pub exact_anchor_y: f64,
    #[doc(hidden)] pub exact_anchor_to_y: f64,
    #[doc(hidden)] pub has_exact_anchor: bool,
}

/// Computes phase-compensated `r_paint_exact`, unscaled `px` bounds, scale anchors, and turn
/// pivot Y in `f64` independent of box-edge snapping (`El::pixel_snap(false)` and rotated
/// subtrees keep unquantized edges while still cancelling vertical scroll-reflow phase).
#[inline]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn resolve_scroll_pose_y(
    sctx: scene_access::SceneReadCtx<'_>, id: rune_motion::NodeId, exact_override: Option<rune_motion::Rect>,
    r_exact: [f32; 4], raw_edges_px: [f32; 4], dxy: [f32; 2], row_h: f32, origin: Option<[f32; 2]>,
    size_frac: [Option<f32>; 2], local_size: [f32; 2], off_d_rest: [f32; 2], pinh: &Inh, pinh_scale: f32,
    pcold: &InhCold, rigid_px_y: f32, layer_rigid_y: Option<f32>, own_sc: f32, sc: f32,
    unscaled: bool, snap_disabled: bool, is_flight: bool, scale: f32,
) -> ScrollPoseY {
    let exact_hint = exact_override.map(|r| (r, f64::from(r.y), None));
    resolve_scroll_pose_y_hint(
        sctx, id, exact_hint, r_exact, raw_edges_px, dxy, row_h, origin, size_frac,
        local_size, off_d_rest, pinh, pinh_scale, pcold, rigid_px_y, layer_rigid_y,
        own_sc, sc, unscaled, snap_disabled, is_flight, scale,
    )
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_scroll_pose_y_hint(
    sctx: scene_access::SceneReadCtx<'_>, id: rune_motion::NodeId, exact_hint: Option<(rune_motion::Rect, f64, Option<f32>)>,
    r_exact: [f32; 4], raw_edges_px: [f32; 4], dxy: [f32; 2], row_h: f32, origin: Option<[f32; 2]>,
    size_frac: [Option<f32>; 2], local_size: [f32; 2], off_d_rest: [f32; 2], pinh: &Inh, pinh_scale: f32,
    pcold: &InhCold, rigid_px_y: f32, layer_rigid_y: Option<f32>, own_sc: f32, sc: f32,
    unscaled: bool, snap_disabled: bool, is_flight: bool, scale: f32,
) -> ScrollPoseY {
    let want_scroll = pcold.in_scroll;
    let want_off = !snap_disabled && off_d_rest != [0.0; 2];
    if is_flight || scale <= 0.0 || !scale.is_finite() || (!want_scroll && !want_off) {
        return scroll_pose_y_fallback(r_exact, raw_edges_px, off_d_rest, pcold, snap_disabled);
    }
    resolve_scroll_pose_y_active(
        sctx, id, exact_hint, r_exact, raw_edges_px, dxy, row_h, origin, size_frac,
        local_size, off_d_rest, pinh, pinh_scale, pcold, rigid_px_y, layer_rigid_y,
        own_sc, sc, unscaled, snap_disabled, want_scroll, scale,
    )
}

#[inline]
fn scroll_pose_y_fallback(r_exact: [f32; 4], raw_edges_px: [f32; 4], off_d_rest: [f32; 2], pcold: &InhCold, snap_disabled: bool) -> ScrollPoseY {
    let r_paint_exact = if !snap_disabled && off_d_rest != [0.0; 2] {
        [r_exact[0] + off_d_rest[0], r_exact[1] + off_d_rest[1], r_exact[2] + off_d_rest[0], r_exact[3] + off_d_rest[1]]
    } else {
        r_exact
    };
    ScrollPoseY { r_paint_exact, unscaled_px: raw_edges_px, pivot_y_px: None, exact_anchor_y: pcold.exact_anchor_y, exact_anchor_to_y: pcold.exact_anchor_to_y, has_exact_anchor: pcold.has_exact_anchor }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn resolve_scroll_pose_y_active(
    sctx: scene_access::SceneReadCtx<'_>, id: rune_motion::NodeId, exact_hint: Option<(rune_motion::Rect, f64, Option<f32>)>,
    r_exact: [f32; 4], raw_edges_px: [f32; 4], dxy: [f32; 2], row_h: f32, origin: Option<[f32; 2]>,
    size_frac: [Option<f32>; 2], local_size: [f32; 2], off_d_rest: [f32; 2], pinh: &Inh, pinh_scale: f32,
    pcold: &InhCold, rigid_px_y: f32, layer_rigid_y: Option<f32>, own_sc: f32, sc: f32,
    unscaled: bool, snap_disabled: bool, want_scroll: bool, scale: f32,
) -> ScrollPoseY {
    let fallback = || scroll_pose_y_fallback(r_exact, raw_edges_px, off_d_rest, pcold, snap_disabled);
    let (exact, y0_raw, scene_anchor_y) = match exact_hint {
        Some(h) => h,
        None => {
            let Some((exact, y0_raw, anchor_y)) = scene_access::exact_scroll_pose(sctx, id) else {
                return fallback();
            };
            (exact, y0_raw, Some(anchor_y))
        }
    };
    let h_raw = if row_h >= 0.0 { f64::from(row_h) } else { f64::from(exact.h) };
    if !want_scroll {
        if !unscaled {
            return fallback();
        }
        let r_pe = paint_exact_rect(
            exact, y0_raw, Some([r_exact[0], r_exact[2]]), dxy, row_h, origin, size_frac,
            local_size, off_d_rest, pinh.rigid[1], 0.0, 0.0, rigid_px_y, false, 0.0, scale,
        );
        return ScrollPoseY { r_paint_exact: r_pe, ..fallback() };
    }
    if !y0_raw.is_finite() || !h_raw.is_finite() {
        return fallback();
    }
    let s64 = f64::from(scale);
    let dy64 = f64::from(dxy[1]) + pcold.scroll_dy_err;
    let rigid64 = f64::from(pinh.rigid[1]) + pcold.scroll_rigid_err;
    let free_dy = dy64 - rigid64;
    let scroll_pt = rigid64 - f64::from(pcold.snap_contain[1]);
    let scroll_px = snap_if_grid_f64(scroll_pt * s64 + f64::from(pcold.snap_phase) + pcold.snap_phase_err);
    let non_scroll_dy = dy64 - scroll_pt;
    let (y0, y1) = apply_size_frac_y64(y0_raw, y0_raw + h_raw, origin, size_frac[1]);
    let off_y = if snap_disabled { 0.0 } else { f64::from(off_d_rest[1]) };
    let unscaled_y = if snap_disabled {
        [
            ((y0 + non_scroll_dy) * s64 - pcold.snap_phase_exact + scroll_px) as f32,
            ((y1 + non_scroll_dy) * s64 - pcold.snap_phase_exact + scroll_px) as f32,
        ]
    } else {
        let u0 = quantize_px_f64((y0 + free_dy) * s64 + off_y - pcold.snap_phase_exact);
        let u1 = quantize_px_f64((y1 + free_dy) * s64 + off_y - pcold.snap_phase_exact);
        let target_px = quantize_px_f64(f64::from(local_size[1]) * s64);
        let u1 = if ((u1 - u0) - target_px).abs() < 1.0 / 32.0 { u0 + target_px } else { u1 };
        [u0 + rigid_px_y, u1 + rigid_px_y]
    };
    let mut r_pe = if unscaled && !snap_disabled {
        if off_d_rest == [0.0; 2] && y0.is_finite() && y1.is_finite() {
            [r_exact[0], unscaled_y[0], r_exact[2], unscaled_y[1]]
        } else {
            paint_exact_rect(
                exact, y0_raw, Some([r_exact[0], r_exact[2]]), dxy, row_h, origin, size_frac,
                local_size, off_d_rest, pinh.rigid[1], pcold.scroll_dy_err, pcold.scroll_rigid_err,
                rigid_px_y, true, pcold.snap_phase_exact, scale,
            )
        }
    } else if !snap_disabled && off_d_rest[0] != 0.0 {
        let mut e = exact.edges();
        if row_h >= 0.0 { e[3] = e[1] + row_h; }
        e = pose::apply_size_frac(e, origin, size_frac);
        let shifted = [e[0] + dxy[0], e[1] + dxy[1], e[2] + dxy[0], e[3] + dxy[1]];
        let opx = pixel_snap::offset_snap_rect(shifted, off_d_rest, local_size, scale);
        [opx[0], r_exact[1], opx[2], r_exact[3]]
    } else {
        r_exact
    };
    let unscaled_px = [raw_edges_px[0], unscaled_y[0], raw_edges_px[2], unscaled_y[1]];
    let oy = f64::from(origin.map_or_else(
        || scene_anchor_y.unwrap_or_else(|| sctx.scene.anchor_frac(id).map_or(0.5, |a| a.y)),
        |o| o[1],
    ));
    let pivot_raw = y0_raw + oy * f64::from(exact.h);
    let centre_y_px = (pivot_raw + non_scroll_dy) * s64 - pcold.snap_phase_exact + scroll_px;
    let prev_a = if pcold.has_exact_anchor { pcold.exact_anchor_y } else { f64::from(pcold.anchor[1]) * s64 };
    let prev_at = if pcold.has_exact_anchor { pcold.exact_anchor_to_y } else { f64::from(pcold.anchor_to[1]) * s64 };
    let centre_to_y_px = prev_at + (centre_y_px - prev_a) * f64::from(pinh_scale);
    let own_scaled = (own_sc - 1.0).abs() > 1e-5;
    let (a_px, at_px, has_a) = if own_scaled {
        (centre_y_px, centre_to_y_px, true)
    } else if pcold.has_exact_anchor {
        (prev_a, prev_at, true)
    } else {
        (0.0, 0.0, false)
    };
    if unscaled {
        if snap_disabled {
            (r_pe[1], r_pe[3]) = (unscaled_y[0], unscaled_y[1]);
        }
    } else {
        let raw0 = (y0 + non_scroll_dy) * s64 - pcold.snap_phase_exact + scroll_px;
        let raw1 = (y1 + non_scroll_dy) * s64 - pcold.snap_phase_exact + scroll_px;
        let (eff_a, eff_at) = if has_a { (a_px, at_px) } else { (prev_a, prev_at) };
        let sy0 = eff_at + (raw0 - eff_a) * f64::from(sc) + off_y;
        let sy1 = eff_at + (raw1 - eff_a) * f64::from(sc) + off_y;
        if snap_disabled {
            (r_pe[1], r_pe[3]) = (sy0 as f32, sy1 as f32);
        } else {
            let rq = layer_rigid_y.map_or(rigid_px_y, |lr| lr + (rigid_px_y - lr) * sc);
            let rq64 = f64::from(rq);
            (r_pe[1], r_pe[3]) = (quantize_px_f64(sy0 - rq64) + rq, quantize_px_f64(sy1 - rq64) + rq);
        }
    }
    ScrollPoseY {
        r_paint_exact: r_pe,
        unscaled_px,
        pivot_y_px: Some(centre_to_y_px as f32),
        exact_anchor_y: a_px,
        exact_anchor_to_y: at_px,
        has_exact_anchor: has_a,
    }
}

/// Builds `r_paint_exact` (device px) from an unquantized `Scene` rect so paint-only offset snap
/// (`off_d_rest`) and inherited vertical scroll reflow phase (`snap_phase_exact`) are applied
/// BEFORE 1/64-px quantization, avoiding ±1/64-px rounding jumps between a reflowed subtree and an
/// unreflowed control at fractional scales.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn paint_exact_rect(
    exact: rune_motion::Rect,
    exact_y64: f64,
    fallback_x: Option<[f32; 2]>,
    dxy: [f32; 2],
    row_h: f32,
    origin: Option<[f32; 2]>,
    size_frac: [Option<f32>; 2],
    local_size: [f32; 2],
    off_d_rest: [f32; 2],
    rigid_pt_y: f32,
    dy_err: f64,
    rigid_err: f64,
    rigid_px_y: f32,
    in_scroll: bool,
    snap_phase_exact: f64,
    scale: f32,
) -> [f32; 4] {
    let h64 = if row_h >= 0.0 { f64::from(row_h) } else { f64::from(exact.h) };
    let (y0, y1) = apply_size_frac_y64(exact_y64, exact_y64 + h64, origin, size_frac[1]);
    let apply_scroll =
        in_scroll && scale > 0.0 && scale.is_finite() && y0.is_finite() && y1.is_finite();
    let mut px = if off_d_rest == [0.0; 2] && apply_scroll && let Some(fx) = fallback_x {
        [fx[0], 0.0, fx[1], 0.0]
    } else {
        let mut edges = exact.edges();
        if row_h >= 0.0 {
            edges[3] = edges[1] + row_h;
        }
        edges = pose::apply_size_frac(edges, origin, size_frac);
        let shifted = [edges[0] + dxy[0], edges[1] + dxy[1], edges[2] + dxy[0], edges[3] + dxy[1]];
        pixel_snap::offset_snap_rect(shifted, off_d_rest, local_size, scale)
    };
    if off_d_rest[0] == 0.0 && let Some(fx) = fallback_x {
        (px[0], px[2]) = (fx[0], fx[1]);
    }
    if apply_scroll {
        let s64 = f64::from(scale);
        let free_dy = (f64::from(dxy[1]) + dy_err) - (f64::from(rigid_pt_y) + rigid_err);
        let off_y = f64::from(off_d_rest[1]);
        let u0 = quantize_px_f64((y0 + free_dy) * s64 + off_y - snap_phase_exact);
        let u1 = quantize_px_f64((y1 + free_dy) * s64 + off_y - snap_phase_exact);
        let target_px = quantize_px_f64(f64::from(local_size[1]) * s64);
        let u1 = if ((u1 - u0) - target_px).abs() < 1.0 / 32.0 { u0 + target_px } else { u1 };
        (px[1], px[3]) = (u0 + rigid_px_y, u1 + rigid_px_y);
    }
    px
}

/// Snaps an actively animating growth row's bottom edge (`row_h != rest_h`) onto the same
/// resting bottom pixel grid and `dh_row = row_h - rest_h` rigid shift that the following sibling
/// row uses for its top edge, so shared fold boundaries meet with zero seam or bleed into the next
/// row's first scanline.
#[cfg(any(test, feature = "test-helpers"))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn growth_row_snapped_bottom(
    sctx: scene_access::SceneReadCtx<'_>,
    id: rune_motion::NodeId,
    exact_override: Option<rune_motion::Rect>,
    rest: Option<rune_motion::Rect>,
    presented_y: f32,
    r_paint_exact_bottom: f32,
    row_h: f32,
    rest_h: f32,
    off_d_rest_y: f32,
    pinh: &Inh,
    pcold: &InhCold,
    rigid_px_y: f32,
    scale: f32,
) -> Option<f32> {
    growth_row_snapped_bottom_with(
        sctx, id, exact_override, rest, presented_y, r_paint_exact_bottom,
        row_h, rest_h, off_d_rest_y, pinh, pcold, rigid_px_y, None, scale,
    )
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn growth_row_snapped_bottom_with(
    sctx: scene_access::SceneReadCtx<'_>,
    id: rune_motion::NodeId,
    exact_override: Option<rune_motion::Rect>,
    rest: Option<rune_motion::Rect>,
    presented_y: f32,
    r_paint_exact_bottom: f32,
    row_h: f32,
    rest_h: f32,
    off_d_rest_y: f32,
    pinh: &Inh,
    pcold: &InhCold,
    rigid_px_y: f32,
    after_phase: Option<(f64, f64, bool, Option<f32>)>,
    scale: f32,
) -> Option<f32> {
    if row_h < 0.0 || scale <= 0.0 || !scale.is_finite() {
        return None;
    }
    let dh_row = row_h - rest_h;
    if dh_row.abs() <= 1e-4 || !dh_row.is_finite() {
        return None;
    }
    let mut b_cold = *pcold;
    let mut after_stationary = false;
    let mut after_corr = None;
    if let Some((after_delta, quant_cancel, stationary, corr)) = after_phase {
        let s64 = f64::from(scale);
        let rigid_shift_px = (after_delta + quant_cancel) * s64;
        let exact_shift_px = after_delta * s64;
        if rigid_shift_px.is_finite() && exact_shift_px.is_finite() {
            combine_phase_quad(&mut b_cold, wrap_phase_quad(rigid_shift_px, exact_shift_px, 0));
        }
        after_stationary = stationary;
        after_corr = corr;
    }
    let mut b_rigid_pt = pinh.rigid[1];
    let mut b_rigid_err = b_cold.scroll_rigid_err;
    if b_cold.in_scroll {
        add_f32_err(&mut b_rigid_pt, &mut b_rigid_err, dh_row);
    } else {
        b_rigid_pt += dh_row;
    }
    let b_rigid_px = quantize_rigid_y(
        b_rigid_pt,
        b_rigid_err,
        b_cold.snap_phase,
        b_cold.snap_phase_err,
        scale,
    );
    let b_eff_shift = if b_cold.rigid_gliding[1] && !after_stationary {
        b_rigid_px + after_corr.unwrap_or(b_cold.rigid_corr[1])
    } else {
        (b_rigid_px + 0.5).floor()
    };
    let mut by_y = rest.map_or(0.0, |rr| (presented_y - rr.y) * scale);
    let u1_rest = if b_cold.in_scroll {
        let y0_rest = match rest {
            Some(rr) => scene_access::exact_rest_with_y_f64(sctx, id)
                .map_or_else(|| f64::from(rr.y), |(_, y64)| y64),
            None => match exact_override {
                Some(r) => f64::from(r.y),
                None => scene_access::exact_y_f64(sctx, id)?,
            },
        };
        let s64 = f64::from(scale);
        if rest.is_some()
            && exact_override.is_none()
            && let Some(y0_now) = scene_access::exact_y_f64(sctx, id)
        {
            let dy_px = (y0_now - y0_rest) * s64;
            if dy_px.is_finite() { by_y = quantize_px_f64(dy_px); }
        }
        let free_dy = (f64::from(pinh.dy) + b_cold.scroll_dy_err)
            - (f64::from(pinh.rigid[1]) + b_cold.scroll_rigid_err);
        quantize_px_f64(
            (y0_rest + f64::from(rest_h) + free_dy) * s64
                + f64::from(off_d_rest_y)
                - b_cold.snap_phase_exact,
        )
    } else {
        pixel_snap::quantize_px((r_paint_exact_bottom - by_y - dh_row * scale) - rigid_px_y)
    };
    let hi = (u1_rest + 0.5).floor();
    Some(hi + b_eff_shift + by_y)
}

pub(super) use rigid::{apply_spatial_ancestor_rigid, spatial_ancestor_scroll_rigid};
#[cfg(any(test, feature = "test-helpers"))]
#[allow(unused_imports)]
use rigid::{SCROLL_PIXEL_SNAP_ENV, TEST_SCROLL_PIXEL_SNAP, parse_scroll_pixel_snap_override, scroll_pixel_snap_for};
