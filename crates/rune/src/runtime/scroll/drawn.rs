//! Where a scroll viewport drew its content last frame, and the hold that keeps a pinned end's
//! pixel through a sub-pixel reversal.
//!
//! As a pinned growth stack's rows and slack settle, its offset can creep back and forth by a
//! fraction of a rounding quantum, which the drawn offset would otherwise follow between two
//! values and re-rasterize the rows under it. A step straight back by less than one quantum
//! holds the pixel it drew; a step one way rounds as ever.
use super::*;

/// Rounds `v` points to the 1/64 device-pixel grid in `f64`: divides in `f32` below `2^24`
/// quanta so `grid(rounded as f32, s) == rounded as f32` holds bit-for-bit for `PaintKeep`
/// scroll-shift eligibility, and keeps full `f64` precision at and above `2^24` quanta.
#[inline]
fn grid_f64(v: f64, s: f32) -> f64 {
    let q = 64.0 * f64::from(s);
    if !v.is_finite() || !q.is_finite() || q <= 0.0 {
        return v;
    }
    let k = (v * q).round();
    if k.abs() < 16_777_216.0 {
        f64::from((k as f32) / (64.0 * s))
    } else if k.is_finite() {
        k / q
    } else {
        v
    }
}

/// Where a scroll viewport drew its content's vertical offset last frame, stored in wide `f64`
/// so sub-point reversal holds and Accessibility/paint shifts stay exact past `2^24` points.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum PixelHold {
    /// Nothing drawn yet.
    #[default]
    Unseen,
    /// Drawn at `drawn`, stepping `dir` (-1, 0 or 1), with `pinned` the mode it stepped in.
    Stepping { drawn: f64, dir: i8, pinned: bool },
    /// Held at `drawn` through a reversal at a pinned end, last stepping `dir`.
    Holding { drawn: f64, dir: i8 },
}

impl PixelHold {
    /// The vertical offset the last frame drew at, in wide `f64` points.
    pub(crate) fn y(self) -> f64 {
        match self {
            PixelHold::Unseen => 0.0,
            PixelHold::Stepping { drawn, .. } | PixelHold::Holding { drawn, .. } => drawn,
        }
    }

    /// The offset to draw this frame's `exact` content offset at, and the hold after it.
    /// `offset` is the viewport's layout offset, which a held step never draws away from.
    pub(in crate::runtime) fn draw(self, exact: f64, offset: f64, pinned: bool, s: f32) -> (f64, PixelHold) {
        let rounded = grid_f64(exact, s);
        let (drawn, dir, stepped_pinned) = match self {
            PixelHold::Unseen => (0.0, 0, false),
            PixelHold::Stepping { drawn, dir, pinned } => (drawn, dir, pinned),
            PixelHold::Holding { drawn, dir } => (drawn, dir, true),
        };
        let step = if rounded > drawn { 1 } else if rounded < drawn { -1 } else { 0 };
        // Only a step drawn at a pinned end may be reversed into a hold. A direction a gesture
        // or glide left behind is not the settle's, and holding it would swallow the first real
        // step after the end pins.
        let back = pinned
            && stepped_pinned
            && rounded != grid_f64(offset, s)
            && step == -dir
            && ((exact - drawn) * f64::from(s)).abs() < 1.0 / 64.0;
        if back {
            return (drawn, PixelHold::Holding { drawn, dir });
        }
        let dir = if rounded == drawn { dir } else { step };
        // A frame that drew no step keeps the mode that last stepped: pinning while the end
        // holds still doesn't make the gesture's direction the settle's.
        let stepped_pinned = if rounded == drawn { stepped_pinned } else { pinned };
        (rounded, PixelHold::Stepping { drawn: rounded, dir, pinned: stepped_pinned })
    }
}

/// Explicit state machine tracking the vertical device-pixel phase in `[-0.5, 0.5)` (quantized
/// onto the 1/64 px grid) absorbed from synchronous reflow and virtual-window shifts above
/// stationary rows.
///
/// The phase travels in `InhCold::snap_phase` and is added to `pinh.rigid[1] * scale` rather
/// than mutating `pinh.rigid[1]`, so `pinh.rigid[1]` keeps exact `f32` scroll deltas for
/// `PaintKeep` scroll-shift copies and stuck vertical headers drop it to stay flush with the
/// viewport edge.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum SnapPhase {
    #[default]
    Unseen,
    Active {
        /// Effective device scale this phase belongs to; any scale or `Cx::zoom` change resets it.
        scale: f32,
        /// Exact accumulated unquantized layout-reflow device-pixel phase in `[0.0, 1.0)`;
        /// quantized to 1/64 px only on return so repeated commits never accumulate rounding drift.
        phase_px: f64,
        /// Accumulated `drawn` 1/64 px quantization residual (device px) kept across stationary
        /// reflow/anchor shifts so repeated fractional updates telescope to `(drawn_k - drawn_0) * scale`,
        /// and cleared on rigid tail translations accompanied by real bottom-pinned scroll motion.
        quant_px: f64,
        /// Whole device pixels wrapped out of `phase_px` so scaled snap layers treat compensated
        /// reflow as stationary instead of leaving `LayerPhase::Rest`.
        shift_int: i64,
        /// Pending anchor-preserving offset delta (points) recorded since the last paint by
        /// `shift_anchor`, `apply_keeps`, `follow_keeps`, or `fold_hold`.
        pending_shift: f64,
        /// Last paint snapshot for detecting synchronous reflow on a new commit.
        anchor: Option<SnapAnchor>,
        /// Debug self-check snapshot (`PartialEq`-transparent so debug and release equality match).
        #[cfg(debug_assertions)]
        last_returned: DebugPhaseLog,
    },
}

#[cfg(debug_assertions)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct DebugPhaseLog(Option<(u64, f64, f64, f32, bool, bool, f32)>);

#[cfg(debug_assertions)]
impl PartialEq for DebugPhaseLog {
    fn eq(&self, _: &Self) -> bool { true }
}

/// Top and bottom target edges (in points, relative to the viewport top) of a scroll
/// viewport's tail row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TailEdges {
    pub(in crate::runtime) id: NodeId,
    pub(in crate::runtime) top: f64,
    pub(in crate::runtime) bottom: f64,
}

/// Snapshot of a scroll viewport's last paint used to detect synchronous commit reflow.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SnapAnchor {
    commit_gen: u64,
    drawn: f64,
    exact: f64,
    pinned: bool,
    tail: Option<TailEdges>,
    /// Settled direct child rows from the last pinned commit (top-to-bottom), used to match the
    /// last surviving un-inverted row when the tail row is replaced, appended, removed, or
    /// reshaped without anchoring an edge to scroll.
    rows: Vec<TailEdges>,
    /// Cumulative `AnchorShift` delta (points) applied lazily to `rows` on lookup.
    rows_shift: f64,
    settled: bool,
    /// True when `(drawn, exact, tail, rows)` holds a settled baseline (preserved across
    /// unsettled pinned growth animations so settling absorbs the compensated shift).
    has_baseline: bool,
    virtual_before: f32,
}

/// One direct child row captured by [`RuntimeCore::scroll_snap_sample_into`].
#[derive(Clone, Copy, Debug)]
pub(in crate::runtime) struct RowSample {
    edges: TailEdges,
    settled: bool,
    h_settled: bool,
    row_dy: f64,
}

/// Subtree sample metadata captured by [`RuntimeCore::scroll_snap_sample_into`]; pinned direct
/// child rows are written into the caller-supplied reusable `Vec<RowSample>`.
#[derive(Clone, Copy, Debug)]
pub(in crate::runtime) struct SnapSample {
    tail: Option<TailEdges>,
    tail_settled: bool,
    tail_h_settled: bool,
    tail_row_dy: f64,
    virtual_before: f32,
    controls_scroll: bool,
}

/// Reusable scratch buffers for `SnapPhase` sampling and pinned-reflow row matching.
#[derive(Default)]
pub(in crate::runtime) struct SnapScratch {
    rows: Vec<RowSample>,
    matched: Vec<Option<(usize, bool)>>,
    prev_map: HashMap<NodeId, usize>,
}

/// Events driving [`SnapPhase`].
#[derive(Clone, Copy, Debug)]
pub(in crate::runtime) enum SnapEvent {
    /// Content above an anchored reader shifted `delta` points and `ScrollState::offset`
    /// moved by the same amount to keep the anchor stationary on screen.
    AnchorShift(f64),
    /// A scroll viewport is painting on a frame that needs fresh layout sampling.
    #[cfg_attr(not(test), allow(dead_code))]
    Paint {
        commit_gen: u64,
        drawn: f32,
        exact: f64,
        pinned: bool,
        tail: Option<TailEdges>,
        tail_settled: bool,
        virtual_before: f32,
        scale: f32,
    },
    /// A pure scroll / animation frame with unchanged `commit_gen`, `pinned`, and `scale`.
    Still { drawn: f64, exact: f64 },
    /// The viewport was concealed.
    Concealed,
}

/// Classification of a bottom-pinned commit's vertical phase update (in points).
enum PinnedReflow {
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
fn row_edges_tol(pt: TailEdges, ct: TailEdges, prev_exact: f64, exact: f64, scale: f64) -> f64 {
    let mag = [prev_exact, exact, pt.top, ct.top, pt.bottom, ct.bottom]
        .into_iter().fold(1.0f64, |m, v| m.max(v.abs()));
    (8.0 * mag * f64::from(f32::EPSILON) * scale).max(1.0 / 64.0)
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
struct ReflowContext {
    prev_drawn: f64,
    drawn: f64,
    prev_exact: f64,
    exact: f64,
    scale: f64,
}

#[allow(clippy::too_many_arguments)]
fn match_pinned_reflow(
    prev_tail: Option<TailEdges>,
    prev_rows: &[TailEdges],
    prev_shift: f64,
    cur_tail: Option<TailEdges>,
    tail_ok: bool,
    tail_row_dy: f64,
    cur_rows: &[RowSample],
    transient: bool,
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
        let r = pinned_reflow_absorbed(prev_e, cur_e, ctx.prev_drawn, drawn, ctx.prev_exact, exact, ctx.scale);
        if !matches!(r, PinnedReflow::None) || row_decisive(prev_e, cur_e, ctx.prev_exact, exact, ctx.scale) {
            Some((r, if use_dy { row_dy } else { 0.0 }))
        } else {
            None
        }
    };
    let fast_same_tail = match (prev_tail, cur_tail) {
        (Some(pt), Some(ct)) if pt.id == ct.id && tail_ok => {
            if let Some(r) = eval(pt, ct, tail_row_dy) {
                return r;
            }
            true
        }
        _ => false,
    };
    let (prev_slice, shift) =
        if !prev_rows.is_empty() { (prev_rows, prev_shift) } else { (prev_tail.as_slice(), 0.0) };
    if prev_slice.is_empty() || cur_rows.is_empty() {
        return (PinnedReflow::None, 0.0);
    }
    let use_map = prev_slice.len() > 32;
    if use_map {
        prev_map.clear();
        prev_map.extend(prev_slice.iter().enumerate().map(|(idx, r)| (r.id, idx)));
    }
    let find_prev = |id: NodeId| -> Option<usize> {
        if use_map { prev_map.get(&id).copied() } else { prev_slice.iter().position(|r| r.id == id) }
    };
    matched.clear();
    matched.reserve(cur_rows.len());
    let mut max_prev: Option<usize> = None;
    for row in cur_rows {
        let entry = find_prev(row.edges.id).map(|pi| {
            let prefix_ok = max_prev.is_none_or(|m| pi > m);
            max_prev = Some(max_prev.map_or(pi, |m| m.max(pi)));
            (pi, prefix_ok)
        });
        matched.push(entry);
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
fn pinned_reflow_absorbed(
    prev_tail: TailEdges,
    cur_tail: TailEdges,
    prev_drawn: f64,
    drawn: f64,
    prev_exact: f64,
    exact: f64,
    scale: f64,
) -> PinnedReflow {
    let d_top = cur_tail.top - prev_tail.top;
    let d_bottom = cur_tail.bottom - prev_tail.bottom;
    let dd = drawn - prev_drawn;
    let de = exact - prev_exact;
    let edge_tol_px = row_edges_tol(prev_tail, cur_tail, prev_exact, exact, scale);
    let cancels = |edge_d: f64| edge_d * de > 0.0 && (edge_d - de).abs() * scale <= edge_tol_px;
    let drawn_tracks_exact = (dd - de).abs() * scale <= 1.0 / 32.0 + 1e-3;
    if cancels(d_top) && drawn_tracks_exact {
        PinnedReflow::Pure { exact: d_top, quant: dd - d_top }
    } else if cancels(d_bottom) && drawn_tracks_exact {
        PinnedReflow::Pure { exact: d_bottom, quant: dd - d_bottom }
    } else if (d_top - d_bottom).abs() * scale <= edge_tol_px {
        let no_scroll = de.abs() * scale <= edge_tol_px;
        let no_shift = d_top.abs() * scale <= edge_tol_px;
        if no_scroll && no_shift {
            PinnedReflow::None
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

/// Wraps a device-pixel phase onto the exact 1/64 px grid in `[-0.5, 0.5)`.
pub(in crate::runtime) fn wrap_phase_px(px: f64) -> f32 {
    if !px.is_finite() {
        return 0.0;
    }
    let q = (px * 64.0).round() as i64;
    let r = q.rem_euclid(64);
    let centered = if r >= 32 { r - 64 } else { r };
    centered as f32 / 64.0 + 0.0
}

/// Wraps an unquantized device-pixel phase into `[-0.5, 0.5)`, snapping sub-1e-9
/// floating-point cancellation noise back to `0.0`.
#[inline]
pub(in crate::runtime) fn center_phase_px(px: f64) -> f64 {
    if !px.is_finite() {
        return 0.0;
    }
    let r = px.rem_euclid(1.0);
    let centered = if r >= 0.5 { r - 1.0 } else { r };
    if centered.abs() < 1e-9 { 0.0 } else { centered }
}

#[inline]
fn add_phase_px(phase_px: &mut f64, shift_int: &mut i64, delta_px: f64) {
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
fn apply_reflow(r: PinnedReflow, drawn_eff: f64, exact_eff: f64, s64: f64, phase: &mut f64, quant: &mut f64, shift: &mut i64) {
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

/// Pairs `(rigid_px, exact_px, shift_int)` on the same integer wrap branch so
/// `exact_px + shift_int` equals the unwrapped absorbed device-pixel reflow.
#[inline]
pub(in crate::runtime) fn pair_phase_triple(phase_px: f64, quant_px: f64, shift_int: i64) -> (f32, f64, i64) {
    let (exact, center_carry) = if !phase_px.is_finite() {
        (0.0, 0i64)
    } else {
        let r = phase_px.rem_euclid(1.0);
        let (c, k) = if r >= 0.5 { (r - 1.0, 1) } else { (r, 0) };
        (if c.abs() < 1e-9 { 0.0 } else { c }, k)
    };
    let quant = if quant_px.is_finite() { quant_px } else { 0.0 };
    let q = ((exact + quant) * 64.0).round() as i64;
    let rq = q.rem_euclid(64);
    let centered_q = if rq >= 32 { rq - 64 } else { rq };
    let wrap_int = (q - centered_q) / 64;
    let paired_exact = exact - wrap_int as f64;
    let total_int = shift_int.saturating_add(center_carry).saturating_add(wrap_int);
    (centered_q as f32 / 64.0 + 0.0, if paired_exact == 0.0 { 0.0 } else { paired_exact }, total_int)
}

/// Pairs a 1/64-px rigid-scroll phase in `[-0.5, 0.5)` with its exact unquantized layout-reflow
/// phase on the **same** integer wrap branch so `u = exact_y * s - exact` and
/// `v = -drawn * s + rigid` never disagree by 1 device pixel across the `±0.5` seam.
#[inline]
pub(in crate::runtime) fn pair_phase_px(phase_px: f64, quant_px: f64) -> (f32, f64) {
    let (r, e, _) = pair_phase_triple(phase_px, quant_px, 0);
    (r, e)
}

/// Composes two `(rigid_px, exact_px, shift_int)` triples from nested scroll viewports while
/// keeping both fractional components and integer wrap count aligned.
#[cfg(test)]
#[inline]
pub(in crate::runtime) fn combine_phase_triple(a: (f32, f64, i64), b: (f32, f64, i64)) -> (f32, f64, i64) {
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
#[cfg(test)]
#[inline]
pub(in crate::runtime) fn combine_phase_px(a: (f32, f64), b: (f32, f64)) -> (f32, f64) {
    let (r, e, _) = combine_phase_triple((a.0, a.1, 0), (b.0, b.1, 0));
    (r, e)
}

impl SnapPhase {
    /// Whether this paint frame needs a subtree sample (`scroll_snap_sample_into`). Pure scroll and
    /// animation frames with unchanged `commit_gen`, `pinned`, and `scale` skip the walk.
    pub(in crate::runtime) fn needs_sample(&self, commit_gen: u64, pinned: bool, scale: f32) -> bool {
        match self {
            SnapPhase::Unseen => true,
            SnapPhase::Active { scale: s, pending_shift, anchor, .. } => {
                *s != scale
                    || *pending_shift != 0.0
                    || anchor.as_ref().is_none_or(|a| {
                        a.commit_gen != commit_gen || a.pinned != pinned || !a.settled
                    })
            }
        }
    }

    /// Returns the current quantized vertical rigid-scroll phase without mutating or cloning.
    pub(in crate::runtime) fn current_phase(&self) -> f32 {
        match self {
            SnapPhase::Active { phase_px, quant_px, .. } => pair_phase_px(*phase_px, *quant_px).0,
            SnapPhase::Unseen => 0.0,
        }
    }

    /// Records a pure scroll frame's drawn and exact offsets without recomputing layout phase.
    pub(in crate::runtime) fn note_still(&mut self, drawn64: f64, exact: f64) {
        if let SnapPhase::Active { anchor: Some(a), .. } = self {
            a.drawn = drawn64;
            a.exact = if exact.is_finite() { exact } else { drawn64 };
        }
    }

    /// Advances the state machine and returns the current quantized vertical rigid-scroll phase.
    pub(in crate::runtime) fn step(&mut self, event: SnapEvent) -> f32 {
        self.step_pair(event).0
    }

    /// Advances the state machine and returns `(rigid_phase_px, exact_phase_px, shift_int)`.
    pub(in crate::runtime) fn step_triple(&mut self, event: SnapEvent) -> (f32, f64, i64) {
        match event {
            SnapEvent::Concealed => {
                *self = SnapPhase::Unseen;
                (0.0, 0.0, 0)
            }
            SnapEvent::AnchorShift(delta) => {
                if let SnapPhase::Active { phase_px, quant_px, shift_int, pending_shift, anchor, .. } = self {
                    if delta != 0.0 && delta.is_finite() {
                        *pending_shift += delta;
                        // Advance the stored anchor by the same delta so a commit that also
                        // pins the viewport does not absorb this shift a second time.
                        if let Some(a) = anchor {
                            a.drawn += delta;
                            a.exact += delta;
                            if let Some(t) = &mut a.tail {
                                t.top += delta;
                                t.bottom += delta;
                            }
                            if !a.rows.is_empty() {
                                a.rows_shift += delta;
                            }
                        }
                    }
                    pair_phase_triple(*phase_px, *quant_px, *shift_int)
                } else {
                    (0.0, 0.0, 0)
                }
            }
            SnapEvent::Still { drawn, exact } => {
                self.note_still(drawn, exact);
                match self {
                    SnapPhase::Active { phase_px, quant_px, shift_int, #[cfg(debug_assertions)] last_returned, .. } => {
                        let out = pair_phase_triple(*phase_px, *quant_px, *shift_int);
                        #[cfg(debug_assertions)]
                        if let Some((_, d, e, _, _, _, p)) = &mut last_returned.0 {
                            (*d, *e, *p) = (drawn, if exact.is_finite() { exact } else { drawn }, out.0);
                        }
                        out
                    }
                    SnapPhase::Unseen => (0.0, 0.0, 0),
                }
            }
            SnapEvent::Paint { commit_gen, drawn, exact, pinned, tail, tail_settled, virtual_before, scale } => {
                let (mut matched, mut prev_map) = (Vec::new(), HashMap::default());
                self.step_paint(
                    commit_gen, f64::from(drawn), exact, pinned, tail, tail_settled,
                    tail_settled, 0.0, virtual_before, drawn > 0.0 && exact > 0.0, &[], &mut matched, &mut prev_map, scale,
                )
            }
        }
    }

    /// Advances the state machine and returns `(rigid_phase_px, exact_phase_px)` paired on the
    /// same integer wrap branch.
    pub(in crate::runtime) fn step_pair(&mut self, event: SnapEvent) -> (f32, f64) {
        let (r, e, _) = self.step_triple(event);
        (r, e)
    }

    #[allow(clippy::too_many_arguments)]
    fn step_paint(
        &mut self,
        commit_gen: u64,
        drawn64: f64,
        exact: f64,
        pinned: bool,
        tail: Option<TailEdges>,
        tail_settled: bool,
        tail_h_settled: bool,
        tail_row_dy: f64,
        virtual_before: f32,
        tracks_row_dy: bool,
        cur_rows: &[RowSample],
        matched: &mut Vec<Option<(usize, bool)>>,
        prev_map: &mut HashMap<NodeId, usize>,
        scale: f32,
    ) -> (f32, f64, i64) {
        if !scale.is_finite() || scale <= 0.0 {
            *self = SnapPhase::Unseen;
            return (0.0, 0.0, 0);
        }
        let exact64 = if exact.is_finite() { exact } else { drawn64 };
        let build_settled = |mut reuse: Vec<TailEdges>| {
            reuse.clear();
            if pinned && cur_rows.len() > 1 {
                reuse.extend(cur_rows.iter().filter(|r| r.settled).map(|r| r.edges));
            } else if !pinned {
                reuse = Vec::new();
            }
            Some(SnapAnchor {
                commit_gen, drawn: drawn64, exact: exact64, pinned, tail,
                rows: reuse, rows_shift: 0.0, settled: true, has_baseline: true, virtual_before,
            })
        };
        let build_empty_unsettled = || {
            Some(SnapAnchor {
                commit_gen, drawn: drawn64, exact: exact64, pinned, tail: None,
                rows: Vec::new(), rows_shift: 0.0, settled: false, has_baseline: false, virtual_before,
            })
        };
        let prev_state = std::mem::take(self);
        match prev_state {
            SnapPhase::Unseen => {
                let anchor = if tail_settled { build_settled(Vec::new()) } else { build_empty_unsettled() };
                *self = SnapPhase::Active {
                    scale, phase_px: 0.0, quant_px: 0.0, shift_int: 0, pending_shift: 0.0, anchor,
                    #[cfg(debug_assertions)]
                    last_returned: DebugPhaseLog(Some((commit_gen, drawn64, exact64, scale, pinned, tail_settled, 0.0))),
                };
                (0.0, 0.0, 0)
            }
            SnapPhase::Active { scale: old_scale, mut phase_px, mut quant_px, mut shift_int, pending_shift, mut anchor, #[cfg(debug_assertions)] last_returned } => {
                let scale_changed = old_scale != scale;
                if scale_changed {
                    // DPI or `Cx::zoom` change re-rasterizes the whole viewport; drop old phase
                    // before evaluating any same-frame reflow against the re-gridded baseline.
                    (phase_px, quant_px, shift_int) = (0.0, 0.0, 0);
                }
                let s64 = f64::from(scale);
                add_phase_px(&mut phase_px, &mut shift_int, pending_shift * s64);
                let mut prev_drawn_opt = None;
                let mut had_commit = false;
                if let Some(prev) = anchor.as_ref() {
                    let mut prev_drawn = if scale_changed {
                        f64::from(grid_f64(prev.exact - pending_shift, scale)) + pending_shift
                    } else {
                        prev.drawn
                    };
                    if pending_shift != 0.0 {
                        let residual = drawn64 - prev_drawn;
                        let ulp = prev.exact.abs().max(exact64.abs()).max(1.0) * f64::from(f32::EPSILON);
                        let exact_tol_px = (8.0 * ulp * s64).max(1e-3);
                        if (exact64 - prev.exact).abs() * s64 <= exact_tol_px
                            && residual.abs() * s64 <= 1.0 / 64.0 + 1e-3
                        {
                            quant_px += residual * s64;
                            prev_drawn = drawn64;
                        }
                    }
                    prev_drawn_opt = Some(prev_drawn);
                    had_commit = prev.commit_gen != commit_gen;
                    if had_commit {
                        let dbefore = f64::from(virtual_before) - f64::from(prev.virtual_before);
                        if dbefore != 0.0 {
                            // `row_dy[ci]` adds `+dbefore` into `pinh.rigid[1]`; cancel its
                            // phase so sliding the virtual window never hops.
                            add_phase_px(&mut phase_px, &mut shift_int, -dbefore * s64);
                        }
                    }
                }
                if tail_settled {
                    if let (Some(prev), Some(prev_drawn)) = (anchor.as_ref(), prev_drawn_opt)
                        && prev.has_baseline
                        && prev.pinned
                        && pinned
                        && (had_commit || !prev.settled)
                    {
                        let ctx = ReflowContext {
                            prev_drawn, drawn: drawn64, prev_exact: prev.exact, exact: exact64, scale: s64,
                        };
                        let (r, _) = match_pinned_reflow(
                            prev.tail, &prev.rows, prev.rows_shift, tail, true, 0.0, cur_rows, false, false, ctx, matched, prev_map,
                        );
                        apply_reflow(r, drawn64, exact64, s64, &mut phase_px, &mut quant_px, &mut shift_int);
                    }
                    let out = pair_phase_triple(phase_px, quant_px, shift_int);
                    #[cfg(debug_assertions)]
                    if let Some((pcg, pd, pe, ps, pp, true, po)) = last_returned.0
                        && pending_shift == 0.0 && pcg == commit_gen && pd == drawn64 && pe == exact64 && ps == scale && pp == pinned
                    {
                        let diff = ((out.0 - po) + 0.5).rem_euclid(1.0) - 0.5;
                        debug_assert!(diff.abs() <= 1.0 / 64.0 + 1e-6, "SnapPhase drifted while settled: {po} -> {}", out.0);
                    }
                    let reuse = anchor.map(|a| a.rows).unwrap_or_default();
                    *self = SnapPhase::Active {
                        scale, phase_px, quant_px, shift_int, pending_shift: 0.0,
                        anchor: build_settled(reuse),
                        #[cfg(debug_assertions)]
                        last_returned: DebugPhaseLog(Some((commit_gen, drawn64, exact64, scale, pinned, true, out.0))),
                    };
                    out
                } else if pinned
                    && let (Some(prev), Some(prev_drawn)) = (anchor.as_mut(), prev_drawn_opt)
                    && prev.has_baseline
                    && prev.pinned
                {
                    // Keep the last settled baseline while pinned growth animates, returning a
                    // transient phase compensated by the surviving row's rigid `row_dy`.
                    let (mut lp, mut lq, mut li) = (phase_px, quant_px, shift_int);
                    #[cfg(debug_assertions)] let mut used_dy = 0.0f64;
                    if !cur_rows.is_empty() || tail_h_settled {
                        let ctx = ReflowContext {
                            prev_drawn, drawn: drawn64, prev_exact: prev.exact, exact: exact64, scale: s64,
                        };
                        let (r, row_dy) = match_pinned_reflow(
                            prev.tail, &prev.rows, prev.rows_shift, tail, tail_h_settled, tail_row_dy,
                            cur_rows, true, tracks_row_dy, ctx, matched, prev_map,
                        );
                        #[cfg(debug_assertions)] { used_dy = row_dy; }
                        apply_reflow(r, drawn64 - row_dy, exact64 - row_dy, s64, &mut lp, &mut lq, &mut li);
                    }
                    let out = pair_phase_triple(lp, lq, li);
                    #[cfg(debug_assertions)]
                    if let Some((pcg, pd, pe, ps, pp, false, po)) = last_returned.0
                        && used_dy == 0.0 && pending_shift == 0.0 && pcg == commit_gen && pd == drawn64 && pe == exact64 && ps == scale && pp == pinned
                    {
                        debug_assert_eq!(out.0, po, "SnapPhase spun while scroll and layout were stationary: {po} -> {}", out.0);
                    }
                    prev.commit_gen = commit_gen;
                    prev.drawn = prev_drawn;
                    prev.settled = false;
                    prev.virtual_before = virtual_before;
                    *self = SnapPhase::Active {
                        scale, phase_px, quant_px, shift_int, pending_shift: 0.0, anchor,
                        #[cfg(debug_assertions)]
                        last_returned: DebugPhaseLog(Some((commit_gen, drawn64, exact64, scale, pinned, false, out.0))),
                    };
                    out
                } else {
                    let out = pair_phase_triple(phase_px, quant_px, shift_int);
                    *self = SnapPhase::Active {
                        scale, phase_px, quant_px, shift_int, pending_shift: 0.0,
                        anchor: build_empty_unsettled(),
                        #[cfg(debug_assertions)]
                        last_returned: DebugPhaseLog(Some((commit_gen, drawn64, exact64, scale, pinned, false, out.0))),
                    };
                    out
                }
            }
        }
    }
}

impl RuntimeCore {
    /// Samples subtree row geometry when `needs` is set and advances `ScrollState::snap_phase`,
    /// reusing `self.scroll.snap_scratch` so unsettled streaming frames allocate nothing.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime) fn step_scroll_snap(
        &mut self, i: usize, id: NodeId, commit_gen: u64, drawn: f64, exact: f64,
        pinned: bool, held: bool, hold: PixelHold, needs: bool, scale: f32,
    ) -> (f32, f64, i64) {
        let sample = needs.then(|| {
            let mut rows = std::mem::take(&mut self.scroll.snap_scratch.rows);
            let s = self.scroll_snap_sample_into(i, pinned, &mut rows);
            self.scroll.snap_scratch.rows = rows;
            s
        });
        let Some(st) = self.scroll.scrolls.get_mut(&id) else { return (0.0, 0.0, 0) };
        (st.held, st.drawn) = (held, hold);
        let sc = &mut self.scroll.snap_scratch;
        let tracks_row_dy = drawn > 0.0 && exact > 0.0 && st.offset > 0.0 && st.slack.height() == 0.0;
        match sample {
            Some(s) => st.snap_phase.step_paint(
                commit_gen, drawn, exact, pinned, s.tail, s.tail_settled, s.tail_h_settled,
                s.tail_row_dy, s.virtual_before, tracks_row_dy && s.controls_scroll, &sc.rows, &mut sc.matched, &mut sc.prev_map, scale,
            ),
            None => st.snap_phase.step_triple(SnapEvent::Still { drawn, exact }),
        }
    }

    /// Samples tail geometry and settled direct child rows for scroll viewport `i` on a commit
    /// frame, descending through single-child wrappers so non-growth layouts anchor to their
    /// deepest stable row stack.
    pub(in crate::runtime) fn scroll_snap_sample_into(&self, i: usize, pinned: bool, rows: &mut Vec<RowSample>) -> SnapSample {
        rows.clear();
        let top = self.tree.nodes[i].target[1];
        let mut container = self.scroll_stack(i).unwrap_or(i);
        if self.tree.nodes[container].growth.is_none() {
            loop {
                let mut kids = (container + 1..self.tree.nodes.len())
                    .take_while(|&j| self.tree.nodes[j].parent() >= Some(container))
                    .filter(|&j| {
                        self.tree.nodes[j].parent() == Some(container)
                            && !self.is_exiting(self.tree.nodes[j].id)
                            && self.scene.contains(self.tree.nodes[j].id)
                    });
                let (Some(first), None) = (kids.next(), kids.next()) else { break };
                let has_child = (first + 1..self.tree.nodes.len())
                    .take_while(|&j| self.tree.nodes[j].parent() >= Some(first))
                    .any(|j| {
                        self.tree.nodes[j].parent() == Some(first)
                            && !self.is_exiting(self.tree.nodes[j].id)
                            && self.scene.contains(self.tree.nodes[j].id)
                    });
                if !has_child {
                    break;
                }
                container = first;
                if self.tree.nodes[container].growth.is_some() {
                    break;
                }
            }
        }
        // Growth-row virtual origins (`v.before`) are compensated per-list in `scroll_pose` for
        // that list's descendants only, avoiding double compensation and sibling phase shifts.
        let virtual_before = 0.0;
        let mut base_y64 = 0.0f64;
        let mut cur = container;
        while cur != i {
            let cn = &self.tree.nodes[cur];
            base_y64 += f64::from(cn.local.y);
            if cn.virtual_list() && let Some(v) = self.commit.virtuals.get(cn.path.as_str()) {
                base_y64 += v.layout_origin;
            }
            let Some(p) = cn.parent() else { break };
            cur = p;
        }
        let use_local = cur == i;
        let top64 = f64::from(top);
        let row_entry = |j: usize| -> RowSample {
            let n = &self.tree.nodes[j];
            let row_h = self.paint.row_h[j];
            let h_settled = row_h < 0.0 || (row_h - n.local.h).abs() <= 1e-4;
            let row_dy = f64::from(self.paint.row_dy[j]);
            let settled = row_dy.abs() <= 1e-4 && h_settled;
            let (row_top, row_bottom) = if use_local {
                let y = base_y64 + f64::from(n.local.y);
                (y, y + f64::from(n.local.h))
            } else {
                (f64::from(n.target[1]) - top64, f64::from(n.target[3]) - top64)
            };
            RowSample { edges: TailEdges { id: n.id, top: row_top, bottom: row_bottom }, settled, h_settled, row_dy }
        };
        let kids = (container + 1..self.tree.nodes.len())
            .take_while(|&j| self.tree.nodes[j].parent() >= Some(container))
            .filter(|&j| {
                self.tree.nodes[j].parent() == Some(container)
                    && !self.is_exiting(self.tree.nodes[j].id)
                    && self.scene.contains(self.tree.nodes[j].id)
            });
        let last = if pinned {
            rows.extend(kids.map(row_entry));
            rows.last().copied()
        } else {
            kids.last().map(row_entry)
        };
        let (tail, tail_settled, tail_h_settled, tail_row_dy) =
            last.map_or((None, true, true, 0.0), |r| (Some(r.edges), r.settled, r.h_settled, r.row_dy));
        // True when `container`'s direct-child branch is the tallest scroll child controlling overflow.
        let branch = std::iter::successors(Some(container), |&c| self.tree.nodes[c].parent().filter(|&p| p != i)).last();
        let child_end = |c: usize| {
            let n = &self.tree.nodes[c];
            f64::from(n.target[1] - top) + self.stack_extent(c).unwrap_or(f64::from(n.target[3] - n.target[1]))
        };
        let controls_scroll = branch.is_none_or(|b| {
            let be = child_end(b);
            self.scroll_children(i).all(|c| c == b || child_end(c) <= be + 0.5)
        });
        SnapSample { tail, tail_settled, tail_h_settled, tail_row_dy, virtual_before, controls_scroll }
    }
}

#[cfg(test)]
#[path = "snap_phase_tests.rs"]
mod snap_phase_tests;

#[cfg(test)]
#[path = "snap_phase_glyph_tests.rs"]
mod snap_phase_glyph_tests;

#[cfg(test)]
#[path = "snap_phase_matrix_tests.rs"]
mod snap_phase_matrix_tests;

#[cfg(test)]
#[path = "virtual_window_origin_tests.rs"]
mod virtual_window_origin_tests;

#[cfg(test)]
#[path = "pixel_stability_tests.rs"]
mod pixel_stability_tests;

#[cfg(test)]
mod tests {
    use super::*;

    /// Drawn at 100 pt at 2× (`grid` is 1/128 pt there), last stepping `dir` at a pinned end.
    fn drawn(dir: i8) -> PixelHold {
        PixelHold::Stepping { drawn: 100.0, dir, pinned: true }
    }

    #[test]
    fn a_pinned_end_holds_its_pixel_through_a_reversal() {
        // The content creeps back by 0.012 device pixels, across a rounding boundary.
        let (at, next) = drawn(-1).draw(100.006, 100.0, true, 2.0);
        assert_eq!(at, 100.0, "held where it drew");
        assert_eq!(next, PixelHold::Holding { drawn: 100.0, dir: -1 });
    }

    #[test]
    fn a_direction_from_another_mode_does_not_hold() {
        // A gesture or glide drew the last step, then the end pinned. Its direction isn't the
        // settle's: the first step back is real motion and draws.
        let carried = PixelHold::Stepping { drawn: 100.0, dir: -1, pinned: false };
        let (at, next) = carried.draw(100.006, 100.0, true, 2.0);
        assert_eq!(at, f64::from(grid(100.006, 2.0)), "the step drew, not held");
        assert_eq!(next, PixelHold::Stepping { drawn: f64::from(grid(100.006, 2.0)), dir: 1, pinned: true });
    }

    #[test]
    fn a_stationary_pinned_frame_keeps_the_mode_that_stepped() {
        // The end pins and holds still for a frame before the content moves. That frame drew no
        // step, so it can't relabel the gesture's direction as the settle's.
        let carried = PixelHold::Stepping { drawn: 100.0, dir: -1, pinned: false };
        let (still, next) = carried.draw(100.0, 100.0, true, 2.0);
        assert_eq!(still, 100.0);
        assert_eq!(next, PixelHold::Stepping { drawn: 100.0, dir: -1, pinned: false });
        let (at, next) = next.draw(100.006, 100.0, true, 2.0);
        assert_eq!(at, f64::from(grid(100.006, 2.0)), "the first real step drew, not held");
        assert_eq!(next, PixelHold::Stepping { drawn: f64::from(grid(100.006, 2.0)), dir: 1, pinned: true });
    }

    #[test]
    fn motion_one_way_rounds_as_before() {
        let (at, next) = drawn(1).draw(100.013, 100.0, true, 2.0);
        assert_eq!(at, f64::from(grid(100.013, 2.0)));
        assert_eq!(next, PixelHold::Stepping { drawn: f64::from(grid(100.013, 2.0)), dir: 1, pinned: true });
    }

    #[test]
    fn the_layout_offset_always_lands() {
        // No slack or stuck offset: the exact offset is the layout offset, so it draws there.
        let (at, _) = drawn(-1).draw(100.006, 100.006, true, 2.0);
        assert_eq!(at, f64::from(grid(100.006, 2.0)));
    }

    #[test]
    fn a_held_pixel_let_go_lands_where_the_content_is() {
        let held = PixelHold::Holding { drawn: 100.0, dir: 1 };
        let (at, next) = held.draw(100.02, 100.0, true, 2.0);
        assert_eq!(at, f64::from(grid(100.02, 2.0)), "past one quantum, it steps");
        assert_eq!(next, PixelHold::Stepping { drawn: f64::from(grid(100.02, 2.0)), dir: 1, pinned: true });
    }

    #[test]
    fn wide_f64_pinned_end_holds_sub_quantum_reversal_past_320m() {
        let base = 320_000_001.0_f64;
        let prev = PixelHold::Stepping { drawn: base, dir: -1, pinned: true };
        // At scale 2.0, 1 quantum = 1/128 pt = 0.0078125 pt; creep back by 0.006 pt.
        let (at, next) = prev.draw(base + 0.006, base, true, 2.0);
        assert_eq!(at, base, "reversal past 2^24 pt holds exact f64 offset");
        assert_eq!(next, PixelHold::Holding { drawn: base, dir: -1 });
        // A full 1-pt step advances cleanly without f32 32-pt quantization.
        let (stepped, next2) = next.draw(base + 1.0, base + 1.0, true, 2.0);
        assert_eq!(stepped, base + 1.0);
        assert_eq!(next2, PixelHold::Stepping { drawn: base + 1.0, dir: 1, pinned: true });
    }

}
