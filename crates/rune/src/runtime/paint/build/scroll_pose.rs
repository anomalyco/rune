//! High-precision vertical scroll-phase paint geometry (`f64` root-space origin and scroll phase
//! cancellation), applied independently of box-edge snapping (`El::pixel_snap(false)` and turned
//! subtrees keep unquantized fills, borders, and clips while still cancelling vertical reflow).
use super::*;

/// Adds `delta` to `dst` while accumulating the exact `f32` rounding residual in `err`.
#[inline]
pub(super) fn add_f32_err(dst: &mut f32, err: &mut f64, delta: f32) {
    let old = *dst;
    let next = old + delta;
    *dst = next;
    *err += (f64::from(old) + f64::from(delta)) - f64::from(next);
}

/// Adds wide `f64` `delta` into the compensated `(*dst, *err)` pair in `f64` first, so
/// opposite-sign large scroll origin and virtual `before_f64` values cancel before casting to `f32`.
#[inline]
pub(super) fn add_f64_err(dst: &mut f32, err: &mut f64, delta: f64) {
    let sum = (f64::from(*dst) + *err) + delta;
    let next = sum as f32;
    *dst = next;
    *err = sum - f64::from(next);
}

#[inline]
fn wrap_phase_quad(r_raw: f64, e_raw: f64, k_base: i64) -> (f32, f64, f64, i64) {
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

/// Composes an inner scroll viewport's `(rigid_px, exact_px, shift_int)` triple into `cold`
/// while preserving any inherited exact rigid phase residual `snap_phase_err`.
#[inline]
pub(super) fn combine_phase_quad(cold: &mut InhCold, b: (f32, f64, i64)) {
    let r_raw = f64::from(cold.snap_phase) + cold.snap_phase_err + f64::from(b.0);
    let e_raw = cold.snap_phase_exact + b.1;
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
            cold.snap_shift_int.saturating_add(b.2).saturating_add(r_int),
        );
}

/// Applies growth `row_dy` onto `pinh.dy` and `pinh.rigid[1]`, tracking `f64` residuals inside
/// scroll viewports for continuous spring offsets and compensating per-list growth virtual
/// origins (`virtual_origin = v.before`) so changing a mount window never moves visible content
/// while keeping `pinh.rigid[1]` window-relative for `PaintKeep` scroll-shift copies.
#[inline]
pub(super) fn apply_row_dy(
    pinh: &mut Inh,
    pcold_buf: &mut Option<InhCold>,
    paint: &paint_state::PaintState,
    rdy: f32,
    virtual_origin: f64,
    virtual_sub_err: f64,
    s: f32,
) {
    if rdy == 0.0 && virtual_origin == 0.0 && virtual_sub_err == 0.0 {
        return;
    }
    let origin_lo = virtual_origin - f64::from(virtual_origin as f32);
    let cur_cold = paint.inh_cold_of(pinh);
    let need_err = cur_cold.in_scroll
        && (virtual_origin != 0.0
            || virtual_sub_err != 0.0
            || cur_cold.scroll_dy_err != 0.0
            || cur_cold.scroll_rigid_err != 0.0
            || (rdy != 0.0 && grid(rdy, s) != rdy));
    if !need_err {
        pinh.dy += rdy;
        pinh.grow_rigid(rdy);
        return;
    }
    let pc = pcold_buf.get_or_insert_with(|| *cur_cold);
    let wide = origin_lo != 0.0
        || virtual_origin.abs() >= crate::el::virtual_list::VIRTUAL_REBASE_THRESHOLD;
    if virtual_origin != 0.0 && (pinh.scale - 1.0).abs() > 1e-5 {
        // Inside an already-scaled ancestor layer, keep `virtual_origin` non-rigid so its
        // integer device-pixel part does not scale by `pinh.scale` into a fractional rigid shift.
        if wide {
            let rdy64 = f64::from(rdy) + origin_lo;
            let rigid_dy = rdy64 - virtual_origin;
            add_f64_err(&mut pinh.dy, &mut pc.scroll_dy_err, rdy64);
            if rigid_dy != 0.0 {
                add_f64_err(&mut pinh.rigid[1], &mut pc.scroll_rigid_err, rigid_dy);
            }
        } else {
            let rigid_dy = rdy - virtual_origin as f32;
            add_f32_err(&mut pinh.dy, &mut pc.scroll_dy_err, rdy);
            if rigid_dy != 0.0 {
                add_f32_err(&mut pinh.rigid[1], &mut pc.scroll_rigid_err, rigid_dy);
            }
        }
    } else {
        if rdy != 0.0 || origin_lo != 0.0 {
            if wide {
                let rdy64 = f64::from(rdy) + origin_lo;
                add_f64_err(&mut pinh.dy, &mut pc.scroll_dy_err, rdy64);
                add_f64_err(&mut pinh.rigid[1], &mut pc.scroll_rigid_err, rdy64);
            } else {
                add_f32_err(&mut pinh.dy, &mut pc.scroll_dy_err, rdy);
                let old_r = pinh.rigid[1];
                pinh.grow_rigid(rdy);
                pc.scroll_rigid_err += (f64::from(old_r) + f64::from(rdy)) - f64::from(pinh.rigid[1]);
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

#[inline]
fn quantize_px_f64(v: f64) -> f32 {
    if v.abs() < 131_072.0 { ((v * 64.0).round() / 64.0) as f32 + 0.0 } else { v as f32 }
}

/// Quantizes `(rigid_y + err) * scale + snap_phase + snap_phase_err` onto the 1/64 px grid,
/// keeping the exact legacy `f32` expression when both residuals are zero so `PaintKeep`
/// scroll-shift agrees bit-for-bit.
#[inline]
pub(super) fn quantize_rigid_y(
    rigid_y: f32,
    err: f64,
    snap_phase: f32,
    snap_phase_err: f64,
    scale: f32,
) -> f32 {
    if err == 0.0 && snap_phase_err == 0.0 {
        pixel_snap::quantize_px(rigid_y * scale + snap_phase)
    } else {
        quantize_px_f64(
            (f64::from(rigid_y) + err) * f64::from(scale)
                + f64::from(snap_phase)
                + snap_phase_err,
        )
    }
}

#[inline]
fn snap_if_grid_f64(v: f64) -> f64 {
    let q = f64::from(quantize_px_f64(v));
    if (v - q).abs() < 1e-3 { q } else { v }
}

#[inline]
fn apply_size_frac_y64(y0: f64, y1: f64, origin: Option<[f32; 2]>, frac: Option<f32>) -> (f64, f64) {
    let Some(f) = frac else { return (y0, y1) };
    let o = f64::from(origin.map_or(0.5, |p| p[1]));
    let span = y1 - y0;
    let a = y0 + o * span;
    let scaled = span * f64::from(f);
    (a - o * scaled, a + (1.0 - o) * scaled)
}

/// Phase-compensated high-precision vertical paint geometry for a node inside scroll.
pub(super) struct ScrollPoseY {
    pub(super) r_paint_exact: [f32; 4],
    pub(super) unscaled_px: [f32; 4],
    pub(super) pivot_y_px: Option<f32>,
    pub(super) exact_anchor_y: f64,
    pub(super) exact_anchor_to_y: f64,
    pub(super) has_exact_anchor: bool,
}

/// Computes phase-compensated `r_paint_exact`, unscaled `px` bounds, scale anchors, and turn
/// pivot Y in `f64` independent of box-edge snapping (`El::pixel_snap(false)` and rotated
/// subtrees keep unquantized edges while still cancelling vertical scroll-reflow phase).
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_scroll_pose_y(
    scene: &rune_motion::Scene,
    id: rune_motion::NodeId,
    r_exact: [f32; 4],
    raw_edges_px: [f32; 4],
    dxy: [f32; 2],
    row_h: f32,
    origin: Option<[f32; 2]>,
    size_frac: [Option<f32>; 2],
    local_size: [f32; 2],
    off_d_rest: [f32; 2],
    pinh: &Inh,
    pcold: &InhCold,
    rigid_px_y: f32,
    layer_rigid_y: Option<f32>,
    own_sc: f32,
    sc: f32,
    unscaled: bool,
    snap_disabled: bool,
    is_flight: bool,
    scale: f32,
) -> ScrollPoseY {
    let fallback = || ScrollPoseY {
        r_paint_exact: if !snap_disabled && off_d_rest != [0.0; 2] {
            [
                r_exact[0] + off_d_rest[0],
                r_exact[1] + off_d_rest[1],
                r_exact[2] + off_d_rest[0],
                r_exact[3] + off_d_rest[1],
            ]
        } else {
            r_exact
        },
        unscaled_px: raw_edges_px,
        pivot_y_px: None,
        exact_anchor_y: pcold.exact_anchor_y,
        exact_anchor_to_y: pcold.exact_anchor_to_y,
        has_exact_anchor: pcold.has_exact_anchor,
    };
    if is_flight || scale <= 0.0 || !scale.is_finite() {
        return fallback();
    }
    let want_scroll = pcold.in_scroll;
    let want_off = !snap_disabled && off_d_rest != [0.0; 2];
    if !want_scroll && !want_off {
        return fallback();
    }
    let Some(exact) = scene.exact_rect(id) else { return fallback() };
    let y0_raw = scene.exact_y_f64(id).unwrap_or_else(|| f64::from(exact.y));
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
    let mut r_pe = if unscaled && !snap_disabled {
        paint_exact_rect(
            exact, y0_raw, Some([r_exact[0], r_exact[2]]), dxy, row_h, origin, size_frac,
            local_size, off_d_rest, pinh.rigid[1], pcold.scroll_dy_err, pcold.scroll_rigid_err,
            rigid_px_y, true, pcold.snap_phase_exact, scale,
        )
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
    let unscaled_px = [raw_edges_px[0], unscaled_y[0], raw_edges_px[2], unscaled_y[1]];
    let oy = f64::from(origin.map_or_else(|| scene.anchor_frac(id).map_or(0.5, |a| a.y), |o| o[1]));
    let pivot_raw = y0_raw + oy * f64::from(exact.h);
    let centre_y_px = (pivot_raw + non_scroll_dy) * s64 - pcold.snap_phase_exact + scroll_px;
    let prev_a = if pcold.has_exact_anchor { pcold.exact_anchor_y } else { f64::from(pcold.anchor[1]) * s64 };
    let prev_at = if pcold.has_exact_anchor { pcold.exact_anchor_to_y } else { f64::from(pcold.anchor_to[1]) * s64 };
    let centre_to_y_px = prev_at + (centre_y_px - prev_a) * f64::from(pinh.scale);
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
pub(super) fn paint_exact_rect(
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
    let mut edges = exact.edges();
    if row_h >= 0.0 {
        edges[3] = edges[1] + row_h;
    }
    edges = pose::apply_size_frac(edges, origin, size_frac);
    let h64 = if row_h >= 0.0 { f64::from(row_h) } else { f64::from(exact.h) };
    let (y0, y1) = apply_size_frac_y64(exact_y64, exact_y64 + h64, origin, size_frac[1]);
    let apply_scroll =
        in_scroll && scale > 0.0 && scale.is_finite() && y0.is_finite() && y1.is_finite();
    let mut px = if off_d_rest == [0.0; 2] && apply_scroll && let Some(fx) = fallback_x {
        [fx[0], 0.0, fx[1], 0.0]
    } else {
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
