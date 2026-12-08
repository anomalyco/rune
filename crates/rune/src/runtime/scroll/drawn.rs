//! Where a scroll viewport drew its content last frame, and the hold that keeps a pinned end's
//! pixel through a sub-pixel reversal.
//!
//! As a pinned growth stack's rows and slack settle, its offset can creep back and forth by a
//! fraction of a rounding quantum, which the drawn offset would otherwise follow between two
//! values and re-rasterize the rows under it. A step straight back by less than one quantum
//! holds the pixel it drew; a step one way rounds as ever.
use super::*;

/// Rounds `v` points to the 1/64 device-pixel grid in `f64` so `v * (64 * s)` keeps full
/// precision near half-quanta while returning the exact `f32` representative of `grid(_, s)`.
#[inline]
fn grid_f64(v: f64, s: f32) -> f32 {
    let k = (v * (64.0 * f64::from(s))).round();
    if k.abs() < 16_777_216.0 { (k as f32) / (64.0 * s) } else { grid(v as f32, s) }
}

/// Where a scroll viewport drew its content's vertical offset last frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum PixelHold {
    /// Nothing drawn yet.
    #[default]
    Unseen,
    /// Drawn at `drawn`, stepping `dir` (-1, 0 or 1), with `pinned` the mode it stepped in.
    Stepping { drawn: f32, dir: i8, pinned: bool },
    /// Held at `drawn` through a reversal at a pinned end, last stepping `dir`.
    Holding { drawn: f32, dir: i8 },
}

impl PixelHold {
    /// The vertical offset the last frame drew at, in points.
    pub(crate) fn y(self) -> f32 {
        match self {
            PixelHold::Unseen => 0.0,
            PixelHold::Stepping { drawn, .. } | PixelHold::Holding { drawn, .. } => drawn,
        }
    }

    /// The offset to draw this frame's `exact` content offset at, and the hold after it.
    /// `offset` is the viewport's layout offset, which a held step never draws away from.
    pub(in crate::runtime) fn draw(self, exact: f64, offset: f64, pinned: bool, s: f32) -> (f32, PixelHold) {
        // Round to 1/64 of a device pixel in `f64` (avoiding `f32` `v * (64 * s)` mantissa loss
        // near half-quanta) while dividing in `f32` so `grid(rounded, s) == rounded` holds for
        // `PaintKeep` scroll-shift eligibility.
        let rounded = grid_f64(exact, s);
        let (drawn, dir, stepped_pinned) = match self {
            PixelHold::Unseen => (0.0, 0, false),
            PixelHold::Stepping { drawn, dir, pinned } => (drawn, dir, pinned),
            PixelHold::Holding { drawn, dir } => (drawn, dir, true),
        };
        let step = (rounded - drawn).signum() as i8;
        // Only a step drawn at a pinned end may be reversed into a hold. A direction a gesture
        // or glide left behind is not the settle's, and holding it would swallow the first real
        // step after the end pins.
        let back = pinned
            && stepped_pinned
            && rounded != grid_f64(offset, s)
            && step == -dir
            && ((exact - f64::from(drawn)) * f64::from(s)).abs() < 1.0 / 64.0;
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
        /// Pending anchor-preserving offset delta (points) recorded since the last paint by
        /// `shift_anchor`, `apply_keeps`, `follow_keeps`, or `fold_hold`.
        pending_shift: f64,
        /// Last paint snapshot for detecting synchronous reflow on a new commit.
        anchor: Option<SnapAnchor>,
    },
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
    virtual_before: f32,
}

/// Subtree sample captured on a commit frame by [`RuntimeCore::scroll_snap_sample`].
#[derive(Clone, Debug)]
pub(in crate::runtime) struct SnapSample {
    tail: Option<TailEdges>,
    tail_settled: bool,
    virtual_before: f32,
    rows: Vec<(TailEdges, bool)>,
}

/// Events driving [`SnapPhase`].
#[derive(Clone, Copy, Debug)]
pub(in crate::runtime) enum SnapEvent {
    /// Content above an anchored reader shifted `delta` points and `ScrollState::offset`
    /// moved by the same amount to keep the anchor stationary on screen.
    AnchorShift(f64),
    /// A scroll viewport is painting on a frame that needs fresh layout sampling.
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
    Still { drawn: f32, exact: f64 },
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
fn row_edges_tol(
    prev_tail: TailEdges,
    cur_tail: TailEdges,
    prev_exact: f64,
    exact: f64,
    scale: f64,
) -> f64 {
    let mag = prev_exact
        .abs()
        .max(exact.abs())
        .max(prev_tail.top.abs())
        .max(cur_tail.top.abs())
        .max(prev_tail.bottom.abs())
        .max(cur_tail.bottom.abs())
        .max(1.0);
    (8.0 * mag * f64::from(f32::EPSILON) * scale).max(1.0 / 64.0)
}

/// True when `prev_tail -> cur_tail` either translated rigidly or kept one edge anchored to `de`.
/// All three differences (`d_top - d_bottom`, `d_top - de`, `d_bottom - de`) are invariant under
/// any shared reflow strictly above the row, so a reflowed viewport and its control agree on
/// whether to stop at this row or scan earlier surviving rows.
#[inline]
fn row_decisive(
    prev_tail: TailEdges,
    cur_tail: TailEdges,
    prev_exact: f64,
    exact: f64,
    scale: f64,
) -> bool {
    let d_top = cur_tail.top - prev_tail.top;
    let d_bottom = cur_tail.bottom - prev_tail.bottom;
    let de = exact - prev_exact;
    let tol = row_edges_tol(prev_tail, cur_tail, prev_exact, exact, scale);
    (d_top - d_bottom).abs() * scale <= tol
        || (d_top - de).abs() * scale <= tol
        || (d_bottom - de).abs() * scale <= tol
}

#[derive(Clone, Copy)]
struct ReflowContext {
    prev_drawn: f64,
    drawn: f64,
    prev_exact: f64,
    exact: f64,
    scale: f64,
}

fn match_pinned_reflow(
    prev_tail: Option<TailEdges>,
    prev_rows: &[TailEdges],
    prev_shift: f64,
    cur_tail: Option<TailEdges>,
    cur_rows: &[(TailEdges, bool)],
    ctx: ReflowContext,
) -> PinnedReflow {
    let eval = |prev_e: TailEdges, cur_e: TailEdges| {
        let r = pinned_reflow_absorbed(
            prev_e, cur_e, ctx.prev_drawn, ctx.drawn, ctx.prev_exact, ctx.exact, ctx.scale,
        );
        if !matches!(r, PinnedReflow::None)
            || row_decisive(prev_e, cur_e, ctx.prev_exact, ctx.exact, ctx.scale)
        {
            Some(r)
        } else {
            None
        }
    };
    let fast_same_tail = match (prev_tail, cur_tail) {
        (Some(pt), Some(ct)) if pt.id == ct.id => {
            if let Some(r) = eval(pt, ct) {
                return r;
            }
            true
        }
        _ => false,
    };
    let (prev_slice, shift) =
        if !prev_rows.is_empty() { (prev_rows, prev_shift) } else { (prev_tail.as_slice(), 0.0) };
    if prev_slice.is_empty() || cur_rows.is_empty() {
        return PinnedReflow::None;
    }
    let prev_map: Option<HashMap<NodeId, usize>> = (prev_slice.len() > 32)
        .then(|| prev_slice.iter().enumerate().map(|(idx, r)| (r.id, idx)).collect());
    let find_prev = |id: NodeId| -> Option<usize> {
        match &prev_map {
            Some(m) => m.get(&id).copied(),
            None => prev_slice.iter().position(|r| r.id == id),
        }
    };
    let mut matched: Vec<Option<(usize, bool)>> = Vec::with_capacity(cur_rows.len());
    let mut max_prev: Option<usize> = None;
    for &(row, _) in cur_rows {
        let entry = find_prev(row.id).map(|pi| {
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
        if !uninverted || !cur_rows[ci].1 || (fast_same_tail && ci == last_ci) {
            continue;
        }
        let mut prev_e = prev_slice[pi];
        prev_e.top += shift;
        prev_e.bottom += shift;
        if let Some(r) = eval(prev_e, cur_rows[ci].0) {
            return r;
        }
    }
    PinnedReflow::None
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

/// Pairs a 1/64-px rigid-scroll phase in `[-0.5, 0.5)` with its exact unquantized layout-reflow
/// phase on the **same** integer wrap branch so `u = exact_y * s - exact` and
/// `v = -drawn * s + rigid` never disagree by 1 device pixel across the `±0.5` seam.
#[inline]
pub(in crate::runtime) fn pair_phase_px(phase_px: f64, quant_px: f64) -> (f32, f64) {
    let exact = center_phase_px(phase_px);
    let quant = if quant_px.is_finite() { quant_px } else { 0.0 };
    let q = ((exact + quant) * 64.0).round() as i64;
    let r = q.rem_euclid(64);
    let centered_q = if r >= 32 { r - 64 } else { r };
    let shift_int = (q - centered_q) / 64;
    let paired_exact = exact - shift_int as f64;
    (centered_q as f32 / 64.0 + 0.0, if paired_exact == 0.0 { 0.0 } else { paired_exact })
}

/// Composes two `(rigid_px, exact_px)` phase pairs from nested scroll viewports while keeping
/// both components on the same integer wrap branch.
#[inline]
pub(in crate::runtime) fn combine_phase_px(a: (f32, f64), b: (f32, f64)) -> (f32, f64) {
    let exact_sum = a.1 + b.1;
    let quant_sum = (f64::from(a.0) - a.1) + (f64::from(b.0) - b.1);
    pair_phase_px(exact_sum, quant_sum)
}

impl SnapPhase {
    /// Whether this paint frame needs a subtree sample (`scroll_snap_sample`). Pure scroll and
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
    pub(in crate::runtime) fn note_still(&mut self, drawn: f32, exact: f64) {
        if let SnapPhase::Active { anchor: Some(a), .. } = self {
            let drawn64 = f64::from(drawn);
            a.drawn = drawn64;
            a.exact = if exact.is_finite() { exact } else { drawn64 };
        }
    }

    /// Advances the state machine and returns the current quantized vertical rigid-scroll phase.
    pub(in crate::runtime) fn step(&mut self, event: SnapEvent) -> f32 {
        self.step_pair(event).0
    }

    /// Advances the state machine from a full subtree [`SnapSample`] captured on paint.
    pub(in crate::runtime) fn step_sample(
        &mut self,
        commit_gen: u64,
        drawn: f32,
        exact: f64,
        pinned: bool,
        sample: SnapSample,
        scale: f32,
    ) -> (f32, f64) {
        self.step_paint(
            commit_gen, drawn, exact, pinned, sample.tail, sample.tail_settled,
            sample.virtual_before, &sample.rows, scale,
        )
    }

    /// Advances the state machine and returns `(rigid_phase_px, exact_phase_px)` paired on the
    /// same integer wrap branch.
    pub(in crate::runtime) fn step_pair(&mut self, event: SnapEvent) -> (f32, f64) {
        match event {
            SnapEvent::Concealed => {
                *self = SnapPhase::Unseen;
                (0.0, 0.0)
            }
            SnapEvent::AnchorShift(delta) => {
                if let SnapPhase::Active { phase_px, quant_px, pending_shift, anchor, .. } = self {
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
                    pair_phase_px(*phase_px, *quant_px)
                } else {
                    (0.0, 0.0)
                }
            }
            SnapEvent::Still { drawn, exact } => {
                self.note_still(drawn, exact);
                match self {
                    SnapPhase::Active { phase_px, quant_px, .. } => pair_phase_px(*phase_px, *quant_px),
                    SnapPhase::Unseen => (0.0, 0.0),
                }
            }
            SnapEvent::Paint { commit_gen, drawn, exact, pinned, tail, tail_settled, virtual_before, scale } => {
                self.step_paint(commit_gen, drawn, exact, pinned, tail, tail_settled, virtual_before, &[], scale)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn step_paint(
        &mut self,
        commit_gen: u64,
        drawn: f32,
        exact: f64,
        pinned: bool,
        tail: Option<TailEdges>,
        tail_settled: bool,
        virtual_before: f32,
        cur_rows: &[(TailEdges, bool)],
        scale: f32,
    ) -> (f32, f64) {
        if !scale.is_finite() || scale <= 0.0 {
            *self = SnapPhase::Unseen;
            return (0.0, 0.0);
        }
        let drawn64 = f64::from(drawn);
        let exact64 = if exact.is_finite() { exact } else { drawn64 };
        let build_anchor = |mut reuse: Vec<TailEdges>, prev_settled_tail: Option<TailEdges>| {
            reuse.clear();
            if tail_settled {
                if pinned && cur_rows.len() > 1 {
                    reuse.extend(cur_rows.iter().filter(|&&(_, ok)| ok).map(|&(r, _)| r));
                } else if !pinned {
                    reuse = Vec::new();
                }
                Some(SnapAnchor {
                    commit_gen, drawn: drawn64, exact: exact64, pinned, tail,
                    rows: reuse, rows_shift: 0.0, settled: true, virtual_before,
                })
            } else {
                // Mark unsettled so once the animation finishes we re-capture a fresh
                // (drawn, exact, tail, rows) snapshot rather than diffing against stale edges.
                Some(SnapAnchor {
                    commit_gen, drawn: drawn64, exact: exact64, pinned, tail: prev_settled_tail,
                    rows: if pinned { reuse } else { Vec::new() },
                    rows_shift: 0.0, settled: false, virtual_before,
                })
            }
        };
        let prev_state = std::mem::take(self);
        match prev_state {
            SnapPhase::Unseen => {
                *self = SnapPhase::Active {
                    scale, phase_px: 0.0, quant_px: 0.0, pending_shift: 0.0,
                    anchor: build_anchor(Vec::new(), None),
                };
                (0.0, 0.0)
            }
            SnapPhase::Active { scale: old_scale, anchor, .. } if old_scale != scale => {
                // DPI or `Cx::zoom` change re-rasterizes the whole viewport; drop old phase.
                let reuse = anchor.map(|a| a.rows).unwrap_or_default();
                *self = SnapPhase::Active {
                    scale, phase_px: 0.0, quant_px: 0.0, pending_shift: 0.0,
                    anchor: build_anchor(reuse, None),
                };
                (0.0, 0.0)
            }
            SnapPhase::Active { scale: _, mut phase_px, mut quant_px, pending_shift, anchor } => {
                let s64 = f64::from(scale);
                let mut delta_px = pending_shift * s64;
                let mut mixed_rigid = false;
                if let Some(prev) = anchor.as_ref() {
                    let mut prev_drawn = prev.drawn;
                    if pending_shift != 0.0 {
                        let residual = drawn64 - prev_drawn;
                        let ulp = prev.exact.abs().max(exact64.abs()).max(1.0) * f64::from(f32::EPSILON);
                        let exact_tol_px = (8.0 * ulp * s64).max(1e-3);
                        // `grid(off + delta, s) - (grid(off, s) + delta)` is bounded by
                        // 1/64 px; keep that quantization residual in `quant_px` so pure
                        // anchor shifts telescope to `(drawn_k - drawn_0) * s`.
                        if (exact64 - prev.exact).abs() * s64 <= exact_tol_px
                            && residual.abs() * s64 <= 1.0 / 64.0 + 1e-3
                        {
                            quant_px += residual * s64;
                            prev_drawn = drawn64;
                        }
                    }
                    if prev.commit_gen != commit_gen {
                        let dbefore = f64::from(virtual_before) - f64::from(prev.virtual_before);
                        if dbefore != 0.0 {
                            // `row_dy[ci]` adds `+dbefore` into `pinh.rigid[1]`; cancel
                            // its fractional pixel phase so sliding the virtual window
                            // never hops.
                            delta_px -= dbefore * s64;
                        }
                        if prev.settled && prev.pinned && pinned && tail_settled {
                            let ctx = ReflowContext {
                                prev_drawn, drawn: drawn64, prev_exact: prev.exact, exact: exact64, scale: s64,
                            };
                            match match_pinned_reflow(
                                prev.tail, &prev.rows, prev.rows_shift, tail, cur_rows, ctx,
                            ) {
                                PinnedReflow::None => {}
                                PinnedReflow::Pure { exact, quant } => {
                                    delta_px += exact * s64;
                                    quant_px += quant * s64;
                                }
                                PinnedReflow::MixedRigid { exact } => {
                                    delta_px += exact * s64;
                                    mixed_rigid = true;
                                }
                            }
                        }
                    }
                }
                if delta_px != 0.0 {
                    phase_px = (phase_px + delta_px).rem_euclid(1.0);
                    if center_phase_px(phase_px) == 0.0 {
                        phase_px = 0.0;
                    }
                }
                if mixed_rigid {
                    let centered = center_phase_px(phase_px);
                    if centered == 0.0 {
                        quant_px = 0.0;
                    } else {
                        // Match the 1/64 px rounding of an unreflowed control at
                        // `exact - absorbed` so mixed tail updates never flip `round(rigid)`
                        // across a half-pixel boundary.
                        let drawn_px = (drawn64 * s64 * 64.0).round() / 64.0;
                        let ctrl_px = ((exact64 * s64 - centered) * 64.0).round() / 64.0;
                        let q = (drawn_px - ctrl_px) - centered;
                        quant_px = if q.abs() <= 1.0 / 32.0 + 1e-3 { q } else { 0.0 };
                    }
                }
                let (reuse, prev_settled_tail) = match anchor {
                    Some(a) => (a.rows, a.settled.then_some(a.tail).flatten()),
                    None => (Vec::new(), None),
                };
                *self = SnapPhase::Active {
                    scale, phase_px, quant_px, pending_shift: 0.0,
                    anchor: build_anchor(reuse, prev_settled_tail),
                };
                pair_phase_px(phase_px, quant_px)
            }
        }
    }
}

impl RuntimeCore {
    /// Samples tail geometry and settled direct child rows for scroll viewport `i` on a commit
    /// frame. Descends through single-child wrapper containers (such as
    /// `scroll -> col().px(16) -> rows`) so non-growth wrapping layouts still anchor to their
    /// deepest stable row stack.
    pub(in crate::runtime) fn scroll_snap_sample(&self, i: usize, pinned: bool) -> SnapSample {
        let top = self.tree.nodes[i].target[1];
        let mut container = self.scroll_stack(i).unwrap_or(i);
        if self.tree.nodes[container].growth.is_none() {
            loop {
                let mut kids = (container + 1..self.tree.nodes.len())
                    .take_while(|&j| self.tree.nodes[j].parent >= Some(container))
                    .filter(|&j| {
                        self.tree.nodes[j].parent == Some(container)
                            && !self.is_exiting(self.tree.nodes[j].id)
                            && self.scene.contains(self.tree.nodes[j].id)
                    });
                let (Some(first), None) = (kids.next(), kids.next()) else { break };
                let has_child = (first + 1..self.tree.nodes.len())
                    .take_while(|&j| self.tree.nodes[j].parent >= Some(first))
                    .any(|j| {
                        self.tree.nodes[j].parent == Some(first)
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
        let virtual_before = self.commit.virtuals
            .get(&self.tree.nodes[container].path)
            .filter(|v| v.uses_growth_rows())
            .map_or(0.0, |v| grid(v.before, self.env.scale));
        let top64 = f64::from(top);
        let row_entry = |j: usize| -> (TailEdges, bool) {
            let n = &self.tree.nodes[j];
            let row_h = self.paint.row_h[j];
            let h_settled = row_h < 0.0 || (row_h - (n.target[3] - n.target[1])).abs() <= 1e-4;
            let settled = self.paint.row_dy[j].abs() <= 1e-4 && h_settled;
            let edges = TailEdges {
                id: n.id,
                top: f64::from(n.target[1]) - top64,
                bottom: f64::from(n.target[3]) - top64,
            };
            (edges, settled)
        };
        let kids = (container + 1..self.tree.nodes.len())
            .take_while(|&j| self.tree.nodes[j].parent >= Some(container))
            .filter(|&j| {
                self.tree.nodes[j].parent == Some(container)
                    && !self.is_exiting(self.tree.nodes[j].id)
                    && self.scene.contains(self.tree.nodes[j].id)
            });
        if pinned {
            let rows: Vec<(TailEdges, bool)> = kids.map(row_entry).collect();
            let (tail, tail_settled) =
                rows.last().copied().map_or((None, true), |(edges, ok)| (Some(edges), ok));
            SnapSample { tail, tail_settled, virtual_before, rows }
        } else {
            let (tail, tail_settled) =
                kids.last().map(row_entry).map_or((None, true), |(edges, ok)| (Some(edges), ok));
            SnapSample { tail, tail_settled, virtual_before, rows: Vec::new() }
        }
    }
}

#[cfg(test)]
#[path = "snap_phase_tests.rs"]
mod snap_phase_tests;

#[cfg(test)]
#[path = "snap_phase_glyph_tests.rs"]
mod snap_phase_glyph_tests;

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
        assert_eq!(at, grid(100.006, 2.0), "the step drew, not held");
        assert_eq!(next, PixelHold::Stepping { drawn: grid(100.006, 2.0), dir: 1, pinned: true });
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
        assert_eq!(at, grid(100.006, 2.0), "the first real step drew, not held");
        assert_eq!(next, PixelHold::Stepping { drawn: grid(100.006, 2.0), dir: 1, pinned: true });
    }

    #[test]
    fn motion_one_way_rounds_as_before() {
        let (at, next) = drawn(1).draw(100.013, 100.0, true, 2.0);
        assert_eq!(at, grid(100.013, 2.0));
        assert_eq!(next, PixelHold::Stepping { drawn: grid(100.013, 2.0), dir: 1, pinned: true });
    }

    #[test]
    fn the_layout_offset_always_lands() {
        // No slack or stuck offset: the exact offset is the layout offset, so it draws there.
        let (at, _) = drawn(-1).draw(100.006, 100.006, true, 2.0);
        assert_eq!(at, grid(100.006, 2.0));
    }

    #[test]
    fn a_held_pixel_let_go_lands_where_the_content_is() {
        let held = PixelHold::Holding { drawn: 100.0, dir: 1 };
        let (at, next) = held.draw(100.02, 100.0, true, 2.0);
        assert_eq!(at, grid(100.02, 2.0), "past one quantum, it steps");
        assert_eq!(next, PixelHold::Stepping { drawn: grid(100.02, 2.0), dir: 1, pinned: true });
    }

}
