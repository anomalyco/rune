//! Bottom-pinned commit reflow matching and 1/64 device-pixel phase-wrapping helpers for [`SnapPhase`].
use super::*;

/// Classification of a bottom-pinned commit's vertical phase update (in points).
#[doc(hidden)] pub enum PinnedReflow {
    /// No phase update (no-op commit, non-overflowing viewport, or uncancelled internal reshape).
    None,
    /// Pure stationary pinned reflow: add `exact` to `phase_px` and `quant` (`dd - exact`) to
    /// `quant_px` so repeated fractional updates telescope to `(drawn_k - drawn_0) * scale`.
    Pure { exact: f64, quant: f64 },
    /// Rigid tail translation alongside independent scroll/tail motion (e.g. bottom padding
    /// growth/shrink or viewport resize): absorb the full shared layout shift `exact` and clear
    /// `quant_px` so mixed shrink/grow matches a control with identical final layout.
    MixedRigid { exact: f64 },
}

#[inline]
#[doc(hidden)] pub fn scaled_ulp_tol_px(mag: f64, scale: f64, floor_px: f64) -> f64 {
    (8.0 * mag * f64::from(f32::EPSILON) * scale).max(floor_px)
}

#[inline]
fn row_edges_tol(pt: TailEdges, ct: TailEdges, prev_exact: f64, exact: f64, scale: f64) -> f64 {
    let mag = [prev_exact, exact, pt.top, ct.top, pt.bottom, ct.bottom]
        .into_iter().fold(1.0f64, |m, v| m.max(v.abs()));
    scaled_ulp_tol_px(mag, scale, 1.0 / 64.0)
}

/// True when `pt -> ct` either translated rigidly or kept one edge anchored to `de`, invariant
/// under any shared reflow strictly above the row.
#[inline]
fn row_decisive(pt: TailEdges, ct: TailEdges, prev_exact: f64, exact: f64, scale: f64) -> bool {
    let (d_top, d_bottom, de) = (ct.top - pt.top, ct.bottom - pt.bottom, exact - prev_exact);
    let tol = row_edges_tol(pt, ct, prev_exact, exact, scale);
    (d_top - d_bottom).abs() * scale <= tol || (d_top - de).abs() * scale <= tol || (d_bottom - de).abs() * scale <= tol
}

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct ReflowContext {
    #[doc(hidden)] pub prev_drawn: f64,
    #[doc(hidden)] pub drawn: f64,
    #[doc(hidden)] pub prev_exact: f64,
    #[doc(hidden)] pub exact: f64,
    #[doc(hidden)] pub scale: f64,
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn match_pinned_reflow(
    prev_tail: Option<TailEdges>,
    prev_rows: &[TailEdges],
    prev_shift: f64,
    cur_tail: Option<TailEdges>,
    tail_ok: bool,
    tail_row_dy: f64,
    cur_rows: &[RowSample],
    transient: bool,
    settled_from_motion: bool,
    tracks_row_dy: bool,
    ctx: ReflowContext,
    matched: &mut Vec<Option<(usize, bool)>>,
    prev_map: &mut HashMap<NodeId, usize>,
) -> (PinnedReflow, f64) {
    let eval = |prev_e: TailEdges, cur_e: TailEdges, row_dy: f64| {
        // Only compensate `row_dy` while scroll is actually tracking this stack's presented end
        // (`tracks_row_dy`: overflowing with `drawn > 0`, zero slack, and this stack driving max).
        let use_dy = transient && tracks_row_dy;
        let (drawn, exact) = if use_dy { (ctx.drawn - row_dy, ctx.exact - row_dy) } else { (ctx.drawn, ctx.exact) };
        let r = pinned_reflow_absorbed(prev_e, cur_e, ctx.prev_drawn, drawn, ctx.prev_exact, exact, ctx.scale, transient, settled_from_motion);
        (!matches!(r, PinnedReflow::None) || row_decisive(prev_e, cur_e, ctx.prev_exact, exact, ctx.scale))
            .then_some((r, if use_dy { row_dy } else { 0.0 }))
    };
    let fast_same_tail = match (prev_tail, cur_tail) {
        (Some(pt), Some(ct)) if pt.id == ct.id && tail_ok => {
            if let Some(r) = eval(pt, ct, tail_row_dy) { return r; }
            true
        }
        _ => false,
    };
    let (prev_slice, shift) = if !prev_rows.is_empty() { (prev_rows, prev_shift) } else { (prev_tail.as_slice(), 0.0) };
    if prev_slice.is_empty() || cur_rows.is_empty() {
        return (PinnedReflow::None, 0.0);
    }
    let use_map = prev_slice.len() > 32;
    if use_map {
        prev_map.clear();
        prev_map.extend(prev_slice.iter().enumerate().map(|(idx, r)| (r.id, idx)));
    }
    matched.clear();
    matched.reserve(cur_rows.len());
    let mut max_prev: Option<usize> = None;
    for row in cur_rows {
        let found = if use_map { prev_map.get(&row.edges.id).copied() } else { prev_slice.iter().position(|r| r.id == row.edges.id) };
        matched.push(found.map(|pi| {
            let prefix_ok = max_prev.is_none_or(|m| pi > m);
            max_prev = Some(max_prev.map_or(pi, |m| m.max(pi)));
            (pi, prefix_ok)
        }));
    }
    let last_ci = cur_rows.len() - 1;
    let mut suffix_min = usize::MAX;
    for ci in (0..cur_rows.len()).rev() {
        let Some((pi, prefix_ok)) = matched[ci] else { continue };
        let uninverted = prefix_ok && pi < suffix_min;
        suffix_min = suffix_min.min(pi);
        let row = cur_rows[ci];
        let row_ok = if transient { row.h_settled } else { row.settled };
        if !uninverted || !row_ok || (fast_same_tail && ci == last_ci) {
            continue;
        }
        let mut prev_e = prev_slice[pi];
        prev_e.top += shift;
        prev_e.bottom += shift;
        if let Some(r) = eval(prev_e, row.edges, row.row_dy) {
            return r;
        }
    }
    (PinnedReflow::None, 0.0)
}

/// Classifies the vertical translation (points) cancelled by a bottom-pinned scroll correction on
/// a settled tail row. Compares both target edges against the unquantized paint offset so internal
/// growth inside the last row (fixed top, moving bottom) is absorbed alongside reflow above it,
/// while mixed rigid translations (e.g. an earlier row shrinking while tail padding grows) absorb
/// the exact shared layout translation regardless of the net scroll delta's sign or magnitude.
#[allow(clippy::too_many_arguments)]
fn pinned_reflow_absorbed(
    prev_tail: TailEdges,
    cur_tail: TailEdges,
    prev_drawn: f64,
    drawn: f64,
    prev_exact: f64,
    exact: f64,
    scale: f64,
    transient: bool,
    settled_from_motion: bool,
) -> PinnedReflow {
    let (d_top, d_bottom) = (cur_tail.top - prev_tail.top, cur_tail.bottom - prev_tail.bottom);
    let (dd, de) = (drawn - prev_drawn, exact - prev_exact);
    let edge_tol_px = row_edges_tol(prev_tail, cur_tail, prev_exact, exact, scale);
    let cancels = |edge_d: f64| edge_d * de > 0.0 && (edge_d - de).abs() * scale <= edge_tol_px;
    let drawn_tracks_exact = (dd - de).abs() * scale <= 1.0 / 32.0 + 1e-3;
    if cancels(d_top) && drawn_tracks_exact {
        PinnedReflow::Pure { exact: d_top, quant: dd - d_top }
    } else if cancels(d_bottom)
        && drawn_tracks_exact
        && !(settled_from_motion && (d_top - d_bottom).abs() * scale > edge_tol_px)
    {
        PinnedReflow::Pure { exact: d_bottom, quant: dd - d_bottom }
    } else if (d_top - d_bottom).abs() * scale <= edge_tol_px {
        if de.abs() * scale <= edge_tol_px && d_top.abs() * scale <= edge_tol_px {
            if transient && drawn_tracks_exact && dd.abs() * scale > 1e-9 {
                PinnedReflow::Pure { exact: 0.0, quant: dd }
            } else {
                PinnedReflow::None
            }
        } else if prev_exact > 0.0 && exact > 0.0 {
            // Both edges translated rigidly while strictly overflowing at the bottom edge:
            // bottom-pinning absorbs the entire shared layout shift `d_top`, leaving only
            // `de - d_top` (tail padding / viewport size change) as real screen motion.
            PinnedReflow::MixedRigid { exact: d_top }
        } else if d_top * de > 0.0 && d_top * dd > 0.0 {
            // Crossing the non-overflow boundary (`exact == 0`) only cancels the portion
            // actually absorbed by scroll.
            PinnedReflow::MixedRigid { exact: d_top.signum() * d_top.abs().min(de.abs()).min(dd.abs()) }
        } else {
            PinnedReflow::None
        }
    } else {
        PinnedReflow::None
    }
}

#[inline]
fn center_with_carry(px: f64) -> (f64, i64) {
    if !px.is_finite() { return (0.0, 0); }
    let r = px.rem_euclid(1.0);
    let (c, k) = if r >= 0.5 { (r - 1.0, 1) } else { (r, 0) };
    (if c.abs() < 1e-9 { 0.0 } else { c }, k)
}

#[inline]
fn quantize_phase_64(px: f64) -> (f32, i64) {
    if !px.is_finite() { return (0.0, 0); }
    let q = (px * 64.0).round() as i64;
    let rq = q.rem_euclid(64);
    let centered_q = if rq >= 32 { rq - 64 } else { rq };
    (centered_q as f32 / 64.0 + 0.0, (q - centered_q) / 64)
}

/// Wraps a device-pixel phase onto the exact 1/64 px grid in `[-0.5, 0.5)`.
#[doc(hidden)] pub fn wrap_phase_px(px: f64) -> f32 {
    quantize_phase_64(px).0
}

/// Wraps an unquantized device-pixel phase into `[-0.5, 0.5)`, snapping sub-1e-9
/// floating-point cancellation noise back to `0.0`.
#[inline]
#[doc(hidden)] pub fn center_phase_px(px: f64) -> f64 {
    center_with_carry(px).0
}

#[inline]
#[doc(hidden)] pub fn add_phase_px(phase_px: &mut f64, shift_int: &mut i64, delta_px: f64) {
    if delta_px == 0.0 || !delta_px.is_finite() { return; }
    let total = *phase_px + delta_px;
    let rem = total.rem_euclid(1.0);
    *shift_int = shift_int.saturating_add((total - rem).round() as i64);
    if center_phase_px(rem) == 0.0 {
        if rem >= 0.5 { *shift_int = shift_int.saturating_add(1); }
        *phase_px = 0.0;
    } else {
        *phase_px = rem;
    }
}

#[inline]
#[doc(hidden)] pub fn apply_reflow(r: PinnedReflow, drawn_eff: f64, exact_eff: f64, s64: f64, phase: &mut f64, quant: &mut f64, shift: &mut i64) {
    match r {
        PinnedReflow::None => {}
        PinnedReflow::Pure { exact, quant: q } => { add_phase_px(phase, shift, exact * s64); *quant += q * s64; }
        PinnedReflow::MixedRigid { exact } => {
            add_phase_px(phase, shift, exact * s64);
            let c = center_phase_px(*phase);
            if c == 0.0 { *quant = 0.0; return; }
            let q = ((drawn_eff * s64 * 64.0).round() - ((exact_eff * s64 - c) * 64.0).round()) / 64.0 - c;
            *quant = if q.abs() <= 1.0 / 32.0 + 1e-3 { q } else { 0.0 };
        }
    }
}

/// Pairs `(rigid_px, rigid_err, exact_px, shift_int)` on the same integer wrap branch so
/// `rigid_px + rigid_err` preserves the exact unquantized `(phase_px + quant_px)` residual
/// without ±1/64 px double-quantization wobble and `exact_px + shift_int` equals the unwrapped
/// absorbed device-pixel reflow.
#[inline]
#[doc(hidden)] pub fn pair_phase_quad(
    phase_px: f64,
    quant_px: f64,
    shift_int: i64,
) -> (f32, f64, f64, i64) {
    let (exact, center_carry) = center_with_carry(phase_px);
    let quant = if quant_px.is_finite() { quant_px } else { 0.0 };
    let sum = exact + quant;
    let (rigid, wrap_int) = quantize_phase_64(sum);
    let err = (sum - wrap_int as f64) - f64::from(rigid);
    let rigid_err = if !err.is_finite() || err.abs() < 1e-11 { 0.0 } else { err };
    let paired_exact = exact - wrap_int as f64;
    let total_int = shift_int.saturating_add(center_carry).saturating_add(wrap_int);
    (rigid, rigid_err, if paired_exact == 0.0 { 0.0 } else { paired_exact }, total_int)
}

/// Pairs `(rigid_px, exact_px, shift_int)` on the same integer wrap branch so
/// `exact_px + shift_int` equals the unwrapped absorbed device-pixel reflow.
#[inline]
#[doc(hidden)] pub fn pair_phase_triple(phase_px: f64, quant_px: f64, shift_int: i64) -> (f32, f64, i64) {
    let (r, _, e, k) = pair_phase_quad(phase_px, quant_px, shift_int);
    (r, e, k)
}

/// Pairs a 1/64-px rigid-scroll phase in `[-0.5, 0.5)` with its exact unquantized layout-reflow
/// phase on the **same** integer wrap branch so `u = exact_y * s - exact` and
/// `v = -drawn * s + rigid` never disagree by 1 device pixel across the `±0.5` seam.
#[inline]
#[doc(hidden)] pub fn pair_phase_px(phase_px: f64, quant_px: f64) -> (f32, f64) {
    let (r, e, _) = pair_phase_triple(phase_px, quant_px, 0);
    (r, e)
}

/// Composes two `(rigid_px, exact_px, shift_int)` triples from nested scroll viewports while
/// keeping both fractional components and integer wrap count aligned.
#[cfg(any(test, feature = "test-helpers"))]
#[inline]
#[doc(hidden)] pub fn combine_phase_triple(a: (f32, f64, i64), b: (f32, f64, i64)) -> (f32, f64, i64) {
    let exact_sum = a.1 + b.1;
    let quant_sum = (f64::from(a.0) - a.1) + (f64::from(b.0) - b.1);
    let (rem, carry) = if exact_sum.is_finite() {
        let r = exact_sum.rem_euclid(1.0);
        (r, (exact_sum - r).round() as i64)
    } else {
        (0.0, 0)
    };
    pair_phase_triple(rem, quant_sum, a.2.saturating_add(b.2).saturating_add(carry))
}

/// Composes two `(rigid_px, exact_px)` phase pairs from nested scroll viewports while keeping
/// both components on the same integer wrap branch.
#[cfg(any(test, feature = "test-helpers"))]
#[inline]
#[doc(hidden)] pub fn combine_phase_px(a: (f32, f64), b: (f32, f64)) -> (f32, f64) {
    let (r, e, _) = combine_phase_triple((a.0, a.1, 0), (b.0, b.1, 0));
    (r, e)
}
