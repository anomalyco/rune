//! High-precision vertical scroll-phase paint geometry (`f64` root-space origin and scroll phase
//! cancellation), applied independently of box-edge snapping (`El::pixel_snap(false)` and turned
//! subtrees keep unquantized fills, borders, and clips while still cancelling vertical reflow).
use super::*;

use crate::runtime::paint::inh::quantize_px_f64;
pub(super) use crate::runtime::paint::inh::{add_f32_err, add_f64_err, quantize_rigid_y};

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

/// Composes an inner scroll viewport's `(rigid_px, rigid_err, exact_px, shift_int)` quad into
/// `cold` while preserving both inherited and incoming exact rigid phase residuals
/// (`snap_phase_err`).
#[inline]
pub(super) fn combine_phase_quad(cold: &mut InhCold, b: (f32, f64, f64, i64)) {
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
    let cur_cold = paint.inh_cold_of(pinh);
    let need_err = cur_cold.in_scroll
        && (virtual_origin != 0.0
            || virtual_sub_err != 0.0
            || cur_cold.scroll_dy_err != 0.0
            || cur_cold.scroll_rigid_err != 0.0
            || (rdy != 0.0
                && (grid(rdy, s) != rdy
                    || f64::from(pinh.dy) + f64::from(rdy) != f64::from(pinh.dy + rdy)
                    || f64::from(pinh.rigid[1]) + f64::from(rdy) != f64::from(pinh.rigid[1] + rdy))));
    if !need_err {
        let total = (f64::from(rdy) + virtual_origin) as f32;
        pinh.dy += total;
        pinh.grow_rigid(total);
        return;
    }
    let pc = pcold_buf.get_or_insert_with(|| *cur_cold);
    let total64 = f64::from(rdy) + virtual_origin;
    let total32 = total64 as f32;
    let wide = total64 != f64::from(total32)
        || virtual_origin.abs() >= crate::el::virtual_list::VIRTUAL_REBASE_THRESHOLD;
    if virtual_origin != 0.0 && (pinh.scale - 1.0).abs() > 1e-5 {
        // Inside an already-scaled ancestor layer, keep `virtual_origin` non-rigid so its
        // integer device-pixel part does not scale by `pinh.scale` into a fractional rigid shift.
        if wide {
            add_f64_err(&mut pinh.dy, &mut pc.scroll_dy_err, total64);
        } else {
            add_f32_err(&mut pinh.dy, &mut pc.scroll_dy_err, total32);
        }
        if rdy != 0.0 {
            add_f32_err(&mut pinh.rigid[1], &mut pc.scroll_rigid_err, rdy);
        }
    } else {
        if rdy != 0.0 || virtual_origin != 0.0 {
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
    exact_override: Option<rune_motion::Rect>,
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
    let (exact, y0_raw, scene_anchor_y) = match exact_override {
        Some(r) => (r, f64::from(r.y), None),
        None => {
            let Some((exact, y0_raw, anchor_y)) = scene.exact_scroll_pose(id) else {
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
    let oy = f64::from(origin.map_or_else(
        || scene_anchor_y.unwrap_or_else(|| scene.anchor_frac(id).map_or(0.5, |a| a.y)),
        |o| o[1],
    ));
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

/// Snaps an actively animating growth row's bottom edge (`row_h != rest_h`) onto the same
/// resting bottom pixel grid and `dh_row = row_h - rest_h` rigid shift that the following sibling
/// row uses for its top edge, so shared fold boundaries meet with zero seam or bleed into the next
/// row's first scanline.
#[allow(clippy::too_many_arguments)]
pub(super) fn growth_row_snapped_bottom(
    scene: &rune_motion::Scene,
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
    if row_h < 0.0 || scale <= 0.0 || !scale.is_finite() {
        return None;
    }
    let dh_row = row_h - rest_h;
    if dh_row.abs() <= 1e-4 || !dh_row.is_finite() {
        return None;
    }
    let mut b_rigid_pt = pinh.rigid[1];
    let mut b_rigid_err = pcold.scroll_rigid_err;
    if pcold.in_scroll {
        add_f32_err(&mut b_rigid_pt, &mut b_rigid_err, dh_row);
    } else {
        b_rigid_pt += dh_row;
    }
    let b_rigid_px = quantize_rigid_y(
        b_rigid_pt,
        b_rigid_err,
        pcold.snap_phase,
        pcold.snap_phase_err,
        scale,
    );
    let b_eff_shift = if pcold.rigid_gliding[1] {
        b_rigid_px + pcold.rigid_corr[1]
    } else {
        (b_rigid_px + 0.5).floor()
    };
    let by_y = rest.map_or(0.0, |rr| (presented_y - rr.y) * scale);
    let u1_rest = if pcold.in_scroll {
        let y0_rest = match rest {
            Some(rr) => scene
                .exact_rest_with_y_f64(id)
                .map_or_else(|| f64::from(rr.y), |(_, y64)| y64),
            None => match exact_override {
                Some(r) => f64::from(r.y),
                None => scene.exact_scroll_pose(id)?.1,
            },
        };
        let s64 = f64::from(scale);
        let free_dy = (f64::from(pinh.dy) + pcold.scroll_dy_err)
            - (f64::from(pinh.rigid[1]) + pcold.scroll_rigid_err);
        quantize_px_f64(
            (y0_rest + f64::from(rest_h) + free_dy) * s64
                + f64::from(off_d_rest_y)
                - pcold.snap_phase_exact,
        )
    } else {
        pixel_snap::quantize_px((r_paint_exact_bottom - by_y - dh_row * scale) - rigid_px_y)
    };
    let hi = (u1_rest + 0.5).floor();
    Some(hi + b_eff_shift + by_y)
}

/// Environment variable overriding high-DPI integer scroll pixel snapping (`"1"` / `"true"` /
/// `"on"` / `"yes"` forces whole-pixel snapping; `"0"` / `"false"` / `"off"` / `"no"` forces
/// continuous sub-pixel scroll glides for A/B testing).
const SCROLL_PIXEL_SNAP_ENV: &str = "RUNE_SCROLL_PIXEL_SNAP";

/// Parses an explicit [`SCROLL_PIXEL_SNAP_ENV`] (`RUNE_SCROLL_PIXEL_SNAP`) override value.
fn parse_scroll_pixel_snap_override(raw: Option<&str>) -> Option<bool> {
    let trimmed = raw?.trim();
    if trimmed.eq_ignore_ascii_case("1")
        || trimmed.eq_ignore_ascii_case("true")
        || trimmed.eq_ignore_ascii_case("on")
        || trimmed.eq_ignore_ascii_case("yes")
    {
        Some(true)
    } else if trimmed.eq_ignore_ascii_case("0")
        || trimmed.eq_ignore_ascii_case("false")
        || trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("no")
    {
        Some(false)
    } else {
        None
    }
}

/// Whether rigid scroll translations at display scale `s` should snap to whole physical pixels
/// (`round(raw)`) given an optional `RUNE_SCROLL_PIXEL_SNAP` override and `is_android` target flag.
#[inline]
fn scroll_pixel_snap_for(
    s: f32,
    is_android: bool,
    env_override: Option<bool>,
) -> bool {
    if let Some(explicit) = env_override {
        return explicit;
    }
    is_android && s.is_finite() && s >= 2.0
}

#[cfg(test)]
thread_local! {
    static TEST_SCROLL_PIXEL_SNAP: std::cell::Cell<Option<Option<bool>>> = const { std::cell::Cell::new(None) };
}

fn scroll_pixel_snap_env() -> Option<bool> {
    #[cfg(test)]
    if let Some(override_val) = TEST_SCROLL_PIXEL_SNAP.with(std::cell::Cell::get) {
        return override_val;
    }
    static OVERRIDE: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        parse_scroll_pixel_snap_override(rune_core::env::var(SCROLL_PIXEL_SNAP_ENV).as_deref())
    })
}

#[inline]
fn should_snap_scroll_to_pixels(s: f32) -> bool {
    scroll_pixel_snap_for(s, cfg!(target_os = "android"), scroll_pixel_snap_env())
}

impl RuntimeCore {
    /// Whether growth stack `id` currently has active row growth, climbs, or slides.
    #[inline]
    pub(in crate::runtime::paint) fn growth_stack_moving(&self, id: rune_motion::NodeId) -> bool {
        self.motion.has_active_growth
            && self.motion.stacks.get(&id).is_some_and(|stack| {
                stack.moving || stack.growing || stack.slides.shifts().next().is_some()
            })
    }

    /// Whether growth stack `id` may step or mutate `RigidGlide` state this frame (moving growth
    /// or an active/settling/snapped `RigidTrack`).
    #[inline]
    pub(in crate::runtime::paint) fn growth_rigid_active(&self, id: rune_motion::NodeId) -> bool {
        self.paint.pixel_snap.has_active_or_snapped_rigid(id) || self.growth_stack_moving(id)
    }

    /// Computes vertical rigid-motion flags `(y_driven, reflow_only_y, hold_corr_y, target_y_end)`
    /// for scroll viewport `i`. `hold_corr_y` is true when scroll moves solely to track a
    /// growing/folding stack (pinned tail, `give_way` collapse, or `keep_on_screen` anchor, with
    /// no user scroll/glide/momentum/touch). When `target_y_end` is also true (unpinned active
    /// `give_way` converging to `st.laid()`, where `SnapPhase` holds constant), `RigidGlide`
    /// aligns `corr` to the resting target pixel grid during early motion; pinned viewports keep
    /// `from_corr` locked while `SnapPhase` absorbs the pinned reflow so `rc == from_corr` at rest.
    fn scroll_rigid_motion_y(&self, i: usize, st: &ScrollState) -> (bool, bool, bool, bool) {
        let n = &self.tree.nodes[i];
        let id = n.id;
        let stack_moving = self.viewport_growth_moving(i);
        let touch_y = self
            .pointer
            .touch_scroll()
            .is_some_and(|ts| ts.id() == id && !ts.horizontal());
        let scroll_driven = n.scroll.is_some()
            && (matches!(
                st.mode,
                scroll_mode::ScrollMode::Wheel { .. }
                    | scroll_mode::ScrollMode::Glide { .. }
                    | scroll_mode::ScrollMode::Momentum { .. }
            ) || st.slack.height() != 0.0
                || touch_y);
        let hand_y = st.mode.hand().scrolling || st.mode.hand().direct;
        let user_hand_y = st.user_hand_moving();
        let hold_target_y = n.scroll.is_some()
            && stack_moving
            && !user_hand_y
            && self.viewport_fold_hold_target_y(i, st).is_some();
        let holding_keep_y = n.scroll.is_some()
            && self.scroll.requests.has_keeps()
            && self.scroll.requests.keeps().any(|k| k.viewport == n.path.as_str());
        let growth_tracks_scroll = st.pinned() || hold_target_y || holding_keep_y;
        let hold_corr_y =
            n.scroll.is_some() && !scroll_driven && !user_hand_y && stack_moving && growth_tracks_scroll;
        let y_driven = scroll_driven || (n.scroll.is_some() && (st.pinned() || hold_target_y) && stack_moving);
        let target_y_end = hold_corr_y && hold_target_y && !st.pinned();
        let reflow_only_y = !y_driven
            && !hand_y
            && !user_hand_y
            && !(stack_moving && growth_tracks_scroll)
            && self.scene.store().active_len() == 0;
        (y_driven, reflow_only_y, hold_corr_y, target_y_end)
    }

    #[cfg(test)]
    pub(in crate::runtime) fn debug_scroll_rigid_motion_y(&self, i: usize, st: &ScrollState) -> (bool, bool, bool, bool) {
        self.scroll_rigid_motion_y(i, st)
    }

    /// Whether any enclosing vertical scroll viewport above node `i` snapped Y to `Rest` on this
    /// paint frame (e.g. a `wheel_glide(false)` discrete notch or `scroll_to_instant` jump).
    #[inline]
    fn enclosing_scroll_snapped_y(&self, i: usize) -> bool {
        if !self.paint.pixel_snap.any_snapped_y_this_frame() {
            return false;
        }
        let mut cur = self.tree.nodes[i].parent();
        while let Some(p) = cur {
            let pn = &self.tree.nodes[p];
            if pn.scroll.is_some() && self.paint.pixel_snap.snapped_y_this_frame(pn.id) {
                return true;
            }
            cur = pn.parent();
        }
        false
    }

    /// Updates inherited continuous rigid-translation glide state (`next_cold.rigid_corr` /
    /// `next_cold.rigid_gliding`) for scroll viewports and growth stacks so all descendants
    /// share one uniform sub-pixel shift while moving and ease smoothly onto `round(rigid)` at rest.
    pub(super) fn step_node_rigid_glide(
        &mut self,
        i: usize,
        pcold: &InhCold,
        next_cold: &mut InhCold,
        next_rigid: [f32; 2],
        scroll_drawn_y: Option<f64>,
        s: f32,
    ) {
        let n = &self.tree.nodes[i];
        let is_scroll = n.scroll.is_some() || n.scroll_axes.x();
        let is_growth = n.growth.is_some();
        if !is_scroll && !is_growth {
            return;
        }
        let id = n.id;
        let raw = [
            pixel_snap::quantize_px(next_rigid[0] * s),
            quantize_rigid_y(
                next_rigid[1],
                next_cold.scroll_rigid_err,
                next_cold.snap_phase,
                next_cold.snap_phase_err,
                s,
            ),
        ];
        if self.host.renderer_kind.is_cpu() {
            // CPU software rendering snaps rigid scroll and growth translations to whole physical
            // pixels (`round(raw)`) so `PaintKeep` and `CpuPainter`'s tile scroll blitter hit and
            // glyph `subpy` stays 0. Keep `rigid_tracks` synced at `Rest` so a later CPU->GPU
            // handover starts smoothly across half-pixel boundaries.
            self.paint.pixel_snap.rest_rigid(id, raw);
            next_cold.rigid_corr = [0.0; 2];
            next_cold.rigid_gliding = [false; 2];
            return;
        }
        let mut scroll_snapped_y = false;
        if is_scroll
            && let Some(st) = self.scroll.scrolls.get(&id)
        {
            if should_snap_scroll_to_pixels(s) {
                // High-DPI mobile scroll (or explicit `RUNE_SCROLL_PIXEL_SNAP=1`): snap rigid
                // scroll translations to whole physical pixels (`round(raw)`) so every drag and
                // fling frame produces an exact integer `(dx, dy)` for `ScrollBlit` and stable
                // `inh_base` for `PaintKeep`.
                self.paint.pixel_snap.rest_rigid(id, raw);
                for a in 0..2 {
                    if !pcold.rigid_gliding[a] {
                        next_cold.rigid_corr[a] = 0.0;
                        next_cold.rigid_gliding[a] = false;
                    }
                }
            } else {
                let (y_driven, reflow_only_y, hold_corr_y, target_y_end) = self.scroll_rigid_motion_y(i, st);
                let direct_y = n.scroll.is_some() && st.user_hand_moving();
                let target_raw_y = if target_y_end
                    && let Some(drawn_now) = scroll_drawn_y
                {
                    let target_offset = self.viewport_fold_hold_target_y(i, st).unwrap_or_else(|| st.laid().unwrap_or(st.max));
                    let target_rigid_y64 = f64::from(next_rigid[1])
                        + next_cold.scroll_rigid_err
                        + (drawn_now - target_offset);
                    if target_offset.is_finite() && target_rigid_y64.is_finite() {
                        let y32 = target_rigid_y64 as f32;
                        Some(quantize_rigid_y(
                            y32,
                            target_rigid_y64 - f64::from(y32),
                            next_cold.snap_phase,
                            next_cold.snap_phase_err,
                            s,
                        ))
                    } else {
                        None
                    }
                } else {
                    None
                };
                let touch_x = self
                    .pointer
                    .touch_scroll()
                    .is_some_and(|ts| ts.id() == id && ts.horizontal());
                let x_driven = n.scroll_axes.x()
                    && (!matches!(st.x.motion, XMotion::Rest) || touch_x);
                let fingers_held = self.scroll.wheel_active_phased(self.now_clock());
                let (corr, gliding) = self.paint.pixel_snap.rigid_glide_scroll(
                    id,
                    raw,
                    [x_driven, y_driven],
                    [false, direct_y],
                    [false, reflow_only_y],
                    [false, hold_corr_y],
                    [None, target_raw_y],
                    !fingers_held,
                );
                scroll_snapped_y = self.paint.pixel_snap.snapped_y_this_frame(id);
                for a in 0..2 {
                    if gliding[a] {
                        next_cold.rigid_corr[a] = corr[a];
                        next_cold.rigid_gliding[a] = true;
                    } else if !pcold.rigid_gliding[a] {
                        next_cold.rigid_corr[a] = 0.0;
                        next_cold.rigid_gliding[a] = false;
                    }
                }
            }
        }
        if is_growth {
            if next_cold.rigid_gliding[1] {
                // An enclosing scroll viewport or outer growth stack owns the active rigid glide.
                // Reset this stack's track to `Rest` at the current `raw` so when the outer glide
                // finishes settling, this stack rebases onto the new resting pixel phase instead
                // of resuming a stale pre-scroll `from_corr`.
                self.paint.pixel_snap.rest_rigid(id, raw);
            } else {
                let stack_moving = self.growth_stack_moving(id);
                if scroll_snapped_y || self.enclosing_scroll_snapped_y(i) {
                    // An enclosing scroll viewport snapped Y to `Rest` on this frame (e.g. a
                    // `wheel_glide(false)` discrete notch or `scroll_to_instant` jump): snap any
                    // stale track on this growth stack so idle stacks land cleanly and active
                    // stacks rebase onto the new resting pixel phase.
                    self.paint.pixel_snap.snap_rigid_y(id);
                }
                let (corr, gliding) = self.paint.pixel_snap.rigid_glide_with(
                    id,
                    raw,
                    [false, stack_moving],
                    [true, !stack_moving],
                    [false, stack_moving],
                    stack_moving,
                );
                if gliding[1] {
                    next_cold.rigid_corr[1] = corr[1];
                    next_cold.rigid_gliding[1] = true;
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "scroll_pose_tests.rs"]
mod tests;
