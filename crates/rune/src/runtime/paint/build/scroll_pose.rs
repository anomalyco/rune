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
    let cur_cold = paint.inh_cold_of(pinh);
    let need_err = cur_cold.in_scroll
        && (virtual_origin != 0.0
            || virtual_sub_err != 0.0
            || cur_cold.scroll_dy_err != 0.0
            || cur_cold.scroll_rigid_err != 0.0
            || (rdy != 0.0 && grid(rdy, s) != rdy));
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
        let stack_moving = self.motion.has_active_growth
            && self.scroll_stack(i).is_some_and(|ci| self.growth_stack_moving(self.tree.nodes[ci].id));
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
        let giving_y = n.scroll.is_some() && stack_moving && !user_hand_y && self.viewport_giving_way(i);
        let hold_corr_y = n.scroll.is_some() && !scroll_driven && !user_hand_y && stack_moving;
        let y_driven = scroll_driven || (n.scroll.is_some() && (st.pinned() || giving_y) && stack_moving);
        let target_y_end = hold_corr_y && giving_y && !st.pinned();
        let reflow_only_y =
            !y_driven && !hand_y && !user_hand_y && !stack_moving && self.scene.store().active_len() == 0;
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
                    let target_offset = st.laid().unwrap_or(st.max);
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
                // Keep the growth stack's raw baseline synced while an enclosing scroll viewport
                // owns the active rigid glide so landing at rest never trips a stale-delta glide.
                self.paint.pixel_snap.advance_rigid_raw(id, raw);
            } else {
                let stack_moving = self.growth_stack_moving(id);
                if !stack_moving && (scroll_snapped_y || self.enclosing_scroll_snapped_y(i)) {
                    // An enclosing scroll viewport snapped Y to `Rest` on this frame (e.g. a
                    // `wheel_glide(false)` discrete notch or `scroll_to_instant` jump): snap any
                    // stale settling track on this idle growth stack so it lands at `Rest` cleanly.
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
mod tests {
    use super::*;
    use rune_motion::{Mount, NodeId, NodeSpec, Rect, Scene, Transition, Vec2};

    #[test]
    fn resolve_scroll_pose_y_single_slot_lookup_matches_override_and_custom_anchor() {
        let mut scene = Scene::new();
        scene.set_pixel_scale(1.5);
        let parent = NodeId(1);
        let child = NodeId(2);
        let custom_anchor = Vec2::new(0.25, 0.8);
        scene.insert(parent, NodeSpec::new(Rect::new(0.0, 10.5, 200.0, 200.0)), Mount::Initial);
        scene.insert(
            child,
            NodeSpec::new(Rect::new(4.0, 12.25, 80.0, 20.0))
                .parent(parent)
                .transition(Transition::asymmetric(
                    Transition::scale_anchor(0.92, custom_anchor),
                    Transition::scale_anchor(0.95, Vec2::new(0.5, 0.5)),
                )),
            Mount::Initial,
        );
        scene.frame_at(0.0);

        let exact = scene.exact_rect(child).unwrap();
        let pinh = Inh { dy: -16.5, rigid: [0.0, -16.5], ..Inh::default() };
        let pcold_scroll = InhCold { in_scroll: true, ..InhCold::DEFAULT };
        let r_exact = [6.0, 9.375, 126.0, 39.375];
        let raw_edges_px = r_exact;

        for snap_disabled in [false, true] {
            for origin in [None, Some([0.5, 0.25])] {
                let a = resolve_scroll_pose_y(
                    &scene, child, None, r_exact, raw_edges_px, [0.0, -16.5], -1.0, origin,
                    [None, None], [80.0, 20.0], [0.0, 0.0], &pinh, &pcold_scroll, -24.75,
                    None, 1.0, 1.0, true, snap_disabled, false, 1.5,
                );
                let b = resolve_scroll_pose_y(
                    &scene, child, Some(exact), r_exact, raw_edges_px, [0.0, -16.5], -1.0, origin,
                    [None, None], [80.0, 20.0], [0.0, 0.0], &pinh, &pcold_scroll, -24.75,
                    None, 1.0, 1.0, true, snap_disabled, false, 1.5,
                );
                assert_eq!(a.r_paint_exact.map(f32::to_bits), b.r_paint_exact.map(f32::to_bits));
                assert_eq!(a.unscaled_px.map(f32::to_bits), b.unscaled_px.map(f32::to_bits));
                assert_eq!(a.pivot_y_px.map(f32::to_bits), b.pivot_y_px.map(f32::to_bits));
                assert_eq!(a.exact_anchor_y.to_bits(), b.exact_anchor_y.to_bits());
                assert_eq!(a.exact_anchor_to_y.to_bits(), b.exact_anchor_to_y.to_bits());
                assert_eq!(a.has_exact_anchor, b.has_exact_anchor);
            }
        }

        // Verify custom scene anchor (y = 0.8) actually drives `pivot_y_px` when `origin` is None.
        let sp_custom = resolve_scroll_pose_y(
            &scene, child, None, r_exact, raw_edges_px, [0.0, -16.5], -1.0, None,
            [None, None], [80.0, 20.0], [0.0, 0.0], &pinh, &pcold_scroll, -24.75,
            None, 1.0, 1.0, true, false, false, 1.5,
        );
        let sp_mid = resolve_scroll_pose_y(
            &scene, child, None, r_exact, raw_edges_px, [0.0, -16.5], -1.0, Some([0.5, 0.5]),
            [None, None], [80.0, 20.0], [0.0, 0.0], &pinh, &pcold_scroll, -24.75,
            None, 1.0, 1.0, true, false, false, 1.5,
        );
        assert_ne!(sp_custom.pivot_y_px, sp_mid.pivot_y_px, "custom scene anchor_frac.y must be preserved");
    }
    struct ScopedScrollPixelSnap(Option<Option<bool>>);

    impl ScopedScrollPixelSnap {
        fn set(val: Option<bool>) -> Self {
            let prev = TEST_SCROLL_PIXEL_SNAP.with(|c| c.replace(Some(val)));
            Self(prev)
        }
    }

    impl Drop for ScopedScrollPixelSnap {
        fn drop(&mut self) {
            TEST_SCROLL_PIXEL_SNAP.with(|c| c.set(self.0));
        }
    }

    #[test]
    fn scroll_pixel_snap_policy_and_override_snap_rigid_scroll_to_integer_pixels() {
        assert_eq!(SCROLL_PIXEL_SNAP_ENV, "RUNE_SCROLL_PIXEL_SNAP");
        for truthy in ["1", "true", "TRUE", "on", "yes", "  1 "] {
            assert_eq!(parse_scroll_pixel_snap_override(Some(truthy)), Some(true));
        }
        for falsy in ["0", "false", "FALSE", "off", "no", " 0 "] {
            assert_eq!(parse_scroll_pixel_snap_override(Some(falsy)), Some(false));
        }
        for ignored in [None, Some(""), Some("  "), Some("auto"), Some("2")] {
            assert_eq!(parse_scroll_pixel_snap_override(ignored), None);
        }

        // Desktop defaults stay continuous; high-DPI Android (`scale >= 2.0`) defaults to integer snap.
        assert!(!scroll_pixel_snap_for(1.0, false, None));
        assert!(!scroll_pixel_snap_for(2.0, false, None));
        assert!(!scroll_pixel_snap_for(3.0, false, None));
        assert!(!scroll_pixel_snap_for(1.0, true, None));
        assert!(!scroll_pixel_snap_for(1.5, true, None));
        assert!(scroll_pixel_snap_for(2.0, true, None));
        assert!(scroll_pixel_snap_for(2.625, true, None));
        assert!(scroll_pixel_snap_for(3.0, true, None));
        assert!(scroll_pixel_snap_for(1.5, false, Some(true)));
        assert!(!scroll_pixel_snap_for(3.0, true, Some(false)));

        // End-to-end runtime check: with `RUNE_SCROLL_PIXEL_SNAP=1` at fractional high-DPI scale
        // (2.625x), fractional scroll deltas produce exact integer physical pixel translations
        // across every frame (ready for `ScrollBlit` and `PaintKeep`).
        use crate::render::KIND_RECT;
        use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, col, el};

        fn grid_view(_: &(), _: &mut Cx<()>) -> El {
            col()
                .key("scroll")
                .size(360.0, 640.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .children((0..24u32).map(|i| {
                    el().key(format!("card-{i}"))
                        .size(320.0, 80.0)
                        .fill(Color { r: 0.2, g: 0.3, b: 0.4, a: 1.0 })
                }))
        }

        let _guard = ScopedScrollPixelSnap::set(Some(true));
        let mut rt = Runtime::new((), grid_view, (360.0, 640.0), Env::new(true, 2.625));
        rt.set_system_reduced_motion(false);
        rt.frame(0.0);

        let card_ys = |rt: &Runtime<()>| -> Vec<f32> {
            rt.instances
                .iter()
                .filter(|q| q.params[1] == KIND_RECT && q.rect[2] > 500.0)
                .map(|q| q.rect[1])
                .collect()
        };

        let mut prev_ys = card_ys(&rt);
        assert!(prev_ys.len() >= 4, "expected visible card rects");
        let initial_y0 = prev_ys[0];
        for step in 1..=6 {
            rt.wheel(180.0, 320.0, -7.3);
            rt.frame(1.0 / 90.0);
            let ys = card_ys(&rt);
            assert!(ys.len() >= 4);
            for &y in &ys {
                assert_eq!(
                    y.fract(),
                    0.0,
                    "step {step}: snapped scroll card y={y} must land on an integer physical pixel",
                );
            }
            let dy = ys[0] - prev_ys[0];
            assert_eq!(dy.fract(), 0.0, "step {step}: frame delta dy={dy} must be integer px");
            prev_ys = ys;
        }
        assert!(
            prev_ys[0] < initial_y0,
            "expected scroll to advance cards upward ({} -> {})",
            initial_y0,
            prev_ys[0],
        );
    }
}
