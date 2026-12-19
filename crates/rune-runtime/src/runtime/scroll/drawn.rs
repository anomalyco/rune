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
#[doc(hidden)] pub fn grid_f64(v: f64, s: f32) -> f64 {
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
#[doc(hidden)] pub enum PixelHold {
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
    #[doc(hidden)] pub fn y(self) -> f64 {
        match self {
            PixelHold::Unseen => 0.0,
            PixelHold::Stepping { drawn, .. } | PixelHold::Holding { drawn, .. } => drawn,
        }
    }

    /// The offset to draw this frame's `exact` content offset at, and the hold after it.
    /// `offset` is the viewport's layout offset, which a held step never draws away from.
    #[doc(hidden)] pub fn draw(self, exact: f64, offset: f64, pinned: bool, s: f32) -> (f64, PixelHold) {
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
#[doc(hidden)] pub enum SnapPhase {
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
#[doc(hidden)] pub struct DebugPhaseLog(Option<(u64, f64, f64, f32, bool, bool, f32)>);

#[cfg(debug_assertions)]
impl PartialEq for DebugPhaseLog {
    fn eq(&self, _: &Self) -> bool { true }
}

/// Top and bottom target edges (in points, relative to the viewport top) of a scroll
/// viewport's tail row.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct TailEdges {
    #[doc(hidden)] pub id: NodeId,
    #[doc(hidden)] pub top: f64,
    #[doc(hidden)] pub bottom: f64,
}

/// Snapshot of a scroll viewport's last paint used to detect synchronous commit reflow.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct SnapAnchor {
    #[doc(hidden)] pub commit_gen: u64,
    #[doc(hidden)] pub drawn: f64,
    #[doc(hidden)] pub exact: f64,
    #[doc(hidden)] pub pinned: bool,
    #[doc(hidden)] pub tail: Option<TailEdges>,
    /// Settled direct child rows from the last pinned commit (top-to-bottom), used to match the
    /// last surviving un-inverted row when the tail row is replaced, appended, removed, or
    /// reshaped without anchoring an edge to scroll.
    #[doc(hidden)] pub rows: Vec<TailEdges>,
    /// Cumulative `AnchorShift` delta (points) applied lazily to `rows` on lookup.
    rows_shift: f64,
    settled: bool,
    /// True when `(drawn, exact, tail, rows)` holds a settled baseline (preserved across
    /// unsettled pinned growth animations so settling absorbs the compensated shift).
    has_baseline: bool,
    #[doc(hidden)] pub virtual_before: f32,
    /// Animated growth offset (`exact - unanimated_exact`) kept across `Still` frames.
    anim_phase_offset: f64,
}

/// One direct child row captured by [`RuntimeCore::scroll_snap_sample_into`].
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct RowSample {
    #[doc(hidden)] pub edges: TailEdges,
    settled: bool,
    h_settled: bool,
    row_dy: f64,
    after_phase_pt: f64,
    bottom_dy: f64,
}

/// Subtree sample metadata captured by [`RuntimeCore::scroll_snap_sample_into`]; pinned direct
/// child rows are written into the caller-supplied reusable `Vec<RowSample>`.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct SnapSample {
    #[doc(hidden)] pub tail: Option<TailEdges>,
    #[doc(hidden)] pub tail_settled: bool,
    tail_h_settled: bool,
    tail_row_dy: f64,
    tail_after_phase_pt: f64,
    tail_bottom_dy: f64,
    #[doc(hidden)] pub virtual_before: f32,
    controls_scroll: bool,
}

/// Reusable scratch buffers for `SnapPhase` sampling and pinned-reflow row matching.
#[derive(Default)]
#[doc(hidden)] pub struct SnapScratch {
    #[doc(hidden)] pub rows: Vec<RowSample>,
    matched: Vec<Option<(usize, bool)>>,
    prev_map: HashMap<NodeId, usize>,
}

/// Events driving [`SnapPhase`].
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub enum SnapEvent {
    /// Content above an anchored reader shifted `delta` points and `ScrollState::offset`
    /// moved by the same amount to keep the anchor stationary on screen.
    AnchorShift(f64),
    /// A scroll viewport is painting on a frame that needs fresh layout sampling.
    #[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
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

#[doc(hidden)] pub mod reflow;
#[doc(hidden)] pub use reflow::{pair_phase_px, pair_phase_quad};
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use reflow::wrap_phase_px;
use reflow::{ReflowContext, add_phase_px, apply_reflow, match_pinned_reflow, scaled_ulp_tol_px};
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use reflow::{combine_phase_px, combine_phase_triple, pair_phase_triple};

impl SnapPhase {
    /// Whether this paint frame needs a subtree sample (`scroll_snap_sample_into`). Pure scroll and
    /// animation frames with unchanged `commit_gen`, `pinned`, and `scale` skip the walk.
    #[doc(hidden)] pub fn needs_sample(&self, commit_gen: u64, pinned: bool, scale: f32) -> bool {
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
    #[doc(hidden)] pub fn current_phase(&self) -> f32 {
        match self {
            SnapPhase::Active { phase_px, quant_px, .. } => pair_phase_px(*phase_px, *quant_px).0,
            SnapPhase::Unseen => 0.0,
        }
    }

    /// Records a pure scroll frame's drawn and exact offsets without recomputing layout phase.
    #[doc(hidden)] pub fn note_still(&mut self, drawn64: f64, exact: f64) {
        if let SnapPhase::Active { scale, anchor: Some(a), .. } = self {
            let exact_eff = if exact.is_finite() { exact } else { drawn64 };
            if a.anim_phase_offset != 0.0 {
                a.exact = exact_eff - a.anim_phase_offset;
                a.drawn = grid_f64(a.exact, *scale);
            } else {
                a.drawn = drawn64;
                a.exact = exact_eff;
            }
        }
    }

    /// Advances the state machine and returns the current quantized vertical rigid-scroll phase.
    #[doc(hidden)] pub fn step(&mut self, event: SnapEvent) -> f32 {
        self.step_pair(event).0
    }

    /// Advances the state machine and returns `(rigid_phase_px, rigid_phase_err, exact_phase_px, shift_int)`.
    #[doc(hidden)] pub fn step_quad(&mut self, event: SnapEvent) -> (f32, f64, f64, i64) {
        match event {
            SnapEvent::Concealed => {
                *self = SnapPhase::Unseen;
                (0.0, 0.0, 0.0, 0)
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
                    pair_phase_quad(*phase_px, *quant_px, *shift_int)
                } else {
                    (0.0, 0.0, 0.0, 0)
                }
            }
            SnapEvent::Still { drawn, exact } => {
                self.note_still(drawn, exact);
                match self {
                    SnapPhase::Active { phase_px, quant_px, shift_int, #[cfg(debug_assertions)] anchor, #[cfg(debug_assertions)] last_returned, .. } => {
                        let out = pair_phase_quad(*phase_px, *quant_px, *shift_int);
                        #[cfg(debug_assertions)]
                        if let Some((_, d, e, _, _, _, p)) = &mut last_returned.0 {
                            let (nd, ne) = anchor.as_ref().map_or((drawn, if exact.is_finite() { exact } else { drawn }), |a| (a.drawn, a.exact));
                            (*d, *e, *p) = (nd, ne, out.0);
                        }
                        out
                    }
                    SnapPhase::Unseen => (0.0, 0.0, 0.0, 0),
                }
            }
            SnapEvent::Paint { commit_gen, drawn, exact, pinned, tail, tail_settled, virtual_before, scale } => {
                let (mut matched, mut prev_map) = (Vec::new(), HashMap::default());
                self.step_paint(
                    commit_gen, f64::from(drawn), exact, 0.0, pinned, tail, tail_settled,
                    tail_settled, 0.0, virtual_before, drawn > 0.0 && exact > 0.0, &[], &mut matched, &mut prev_map, scale,
                )
            }
        }
    }

    /// Advances the state machine and returns `(rigid_phase_px, exact_phase_px, shift_int)`.
    #[doc(hidden)] pub fn step_triple(&mut self, event: SnapEvent) -> (f32, f64, i64) {
        let (r, _, e, k) = self.step_quad(event);
        (r, e, k)
    }

    /// Advances the state machine and returns `(rigid_phase_px, exact_phase_px)` paired on the
    /// same integer wrap branch.
    #[doc(hidden)] pub fn step_pair(&mut self, event: SnapEvent) -> (f32, f64) {
        let (r, e, _) = self.step_triple(event);
        (r, e)
    }

    #[allow(clippy::too_many_arguments)]
    fn step_paint(
        &mut self,
        commit_gen: u64,
        drawn64: f64,
        exact: f64,
        anim_phase_offset: f64,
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
    ) -> (f32, f64, f64, i64) {
        if !scale.is_finite() || scale <= 0.0 {
            *self = SnapPhase::Unseen;
            return (0.0, 0.0, 0.0, 0);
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
                rows: reuse, rows_shift: 0.0, settled: true, has_baseline: true, virtual_before, anim_phase_offset,
            })
        };
        let build_empty_unsettled = || {
            Some(SnapAnchor {
                commit_gen, drawn: drawn64, exact: exact64, pinned, tail: None,
                rows: Vec::new(), rows_shift: 0.0, settled: false, has_baseline: false, virtual_before, anim_phase_offset,
            })
        };
        let make_active = |phase_px, quant_px, shift_int, anchor, settled: bool, out_px: f32| {
            let _ = (settled, out_px);
            SnapPhase::Active {
                scale, phase_px, quant_px, shift_int, pending_shift: 0.0, anchor,
                #[cfg(debug_assertions)]
                last_returned: DebugPhaseLog(Some((commit_gen, drawn64, exact64, scale, pinned, settled, out_px))),
            }
        };
        let prev_state = std::mem::take(self);
        match prev_state {
            SnapPhase::Unseen => {
                let anchor = if tail_settled { build_settled(Vec::new()) } else { build_empty_unsettled() };
                *self = make_active(0.0, 0.0, 0, anchor, tail_settled, 0.0);
                (0.0, 0.0, 0.0, 0)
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
                        grid_f64(prev.exact - pending_shift, scale) + pending_shift
                    } else {
                        prev.drawn
                    };
                    if pending_shift != 0.0 {
                        let residual = drawn64 - prev_drawn;
                        let exact_tol_px = scaled_ulp_tol_px(prev.exact.abs().max(exact64.abs()).max(1.0), s64, 1e-3);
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
                        && prev.has_baseline && prev.pinned && pinned && (had_commit || !prev.settled)
                    {
                        let ctx = ReflowContext { prev_drawn, drawn: drawn64, prev_exact: prev.exact, exact: exact64, scale: s64 };
                        let (r, _) = match_pinned_reflow(prev.tail, &prev.rows, prev.rows_shift, tail, true, 0.0, cur_rows, false, !prev.settled, false, ctx, matched, prev_map);
                        apply_reflow(r, drawn64, exact64, s64, &mut phase_px, &mut quant_px, &mut shift_int);
                    }
                    let out = pair_phase_quad(phase_px, quant_px, shift_int);
                    #[cfg(debug_assertions)]
                    if let Some((pcg, pd, pe, ps, pp, true, po)) = last_returned.0
                        && pending_shift == 0.0 && pcg == commit_gen && pd == drawn64 && pe == exact64 && ps == scale && pp == pinned
                    {
                        let diff = ((out.0 - po) + 0.5).rem_euclid(1.0) - 0.5;
                        debug_assert!(diff.abs() <= 1.0 / 64.0 + 1e-6, "SnapPhase drifted while settled: {po} -> {}", out.0);
                    }
                    let reuse = anchor.map(|a| a.rows).unwrap_or_default();
                    *self = make_active(phase_px, quant_px, shift_int, build_settled(reuse), true, out.0);
                    out
                } else if pinned
                    && let (Some(prev), Some(prev_drawn)) = (anchor.as_mut(), prev_drawn_opt)
                    && prev.has_baseline && prev.pinned
                {
                    // Keep the last settled baseline while pinned growth animates, returning a
                    // transient phase compensated by the surviving row's rigid `row_dy`.
                    let (mut lp, mut lq, mut li) = (phase_px, quant_px, shift_int);
                    #[cfg(debug_assertions)] let mut used_dy = 0.0f64;
                    if !cur_rows.is_empty() || tail_h_settled {
                        let ctx = ReflowContext { prev_drawn, drawn: drawn64, prev_exact: prev.exact, exact: exact64, scale: s64 };
                        let (r, row_dy) = match_pinned_reflow(prev.tail, &prev.rows, prev.rows_shift, tail, tail_h_settled, tail_row_dy, cur_rows, true, false, tracks_row_dy, ctx, matched, prev_map);
                        #[cfg(debug_assertions)] { used_dy = row_dy; }
                        apply_reflow(r, drawn64 - row_dy, exact64 - row_dy, s64, &mut lp, &mut lq, &mut li);
                    }
                    let out = pair_phase_quad(lp, lq, li);
                    #[cfg(debug_assertions)]
                    if let Some((pcg, pd, pe, ps, pp, false, po)) = last_returned.0
                        && used_dy == 0.0 && pending_shift == 0.0 && pcg == commit_gen && pd == drawn64 && pe == exact64 && ps == scale && pp == pinned
                    {
                        debug_assert_eq!(out.0, po, "SnapPhase spun while scroll and layout were stationary: {po} -> {}", out.0);
                    }
                    (prev.commit_gen, prev.drawn, prev.settled, prev.virtual_before, prev.anim_phase_offset) = (commit_gen, prev_drawn, false, virtual_before, anim_phase_offset);
                    *self = make_active(phase_px, quant_px, shift_int, anchor, false, out.0);
                    out
                } else {
                    let out = pair_phase_quad(phase_px, quant_px, shift_int);
                    *self = make_active(phase_px, quant_px, shift_int, build_empty_unsettled(), false, out.0);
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
    #[doc(hidden)] pub fn step_scroll_snap(
        &mut self, i: usize, id: NodeId, commit_gen: u64, drawn: f64, exact: f64,
        pinned: bool, held: bool, hold: PixelHold, needs: bool, scale: f32,
    ) -> (f32, f64, f64, i64) {
        let sample = needs.then(|| {
            let mut rows = std::mem::take(&mut self.scroll.snap_scratch.rows);
            let s = self.scroll_snap_sample_into(i, pinned, &mut rows);
            self.scroll.snap_scratch.rows = rows;
            s
        });
        let Some(st) = self.scroll.scrolls.get_mut(&id) else { return (0.0, 0.0, 0.0, 0) };
        (st.held, st.drawn, st.paint_drawn_y, st.paint_exact_y, st.paint_scroll_idx) = (held, hold, drawn, exact, Some(i));
        let sc = &mut self.scroll.snap_scratch;
        let tracks_row_dy = drawn > 0.0 && exact > 0.0 && st.offset > 0.0 && st.slack.height() == 0.0;
        match sample {
            Some(s) => {
                let causal = pinned && s.controls_scroll && st.slack.height() == 0.0
                    && (s.tail_after_phase_pt != 0.0 || s.tail_bottom_dy != 0.0);
                let anim_scroll = if causal {
                    match st.prev_layout_overflow {
                        Some(l1) if !(l1 > 0.0 && l1 + s.tail_bottom_dy > 0.0) => {
                            (l1 + s.tail_bottom_dy).max(0.0) - (l1.max(0.0) - s.tail_after_phase_pt).max(0.0)
                        }
                        _ => s.tail_after_phase_pt + s.tail_bottom_dy,
                    }
                } else { 0.0 };
                let (u_exact, u_drawn) = if anim_scroll != 0.0 {
                    let ue = exact - anim_scroll;
                    (ue, grid_f64(ue, scale))
                } else { (exact, drawn) };
                st.snap_phase.step_paint(
                    commit_gen, u_drawn, u_exact, anim_scroll, pinned, s.tail, s.tail_settled, s.tail_h_settled,
                    s.tail_row_dy, s.virtual_before, tracks_row_dy && s.controls_scroll && !causal, &sc.rows, &mut sc.matched, &mut sc.prev_map, scale,
                )
            }
            None => st.snap_phase.step_quad(SnapEvent::Still { drawn, exact }),
        }
    }

    /// Samples tail geometry and settled direct child rows for scroll viewport `i` on a commit
    /// frame, descending through single-child wrappers so non-growth layouts anchor to their
    /// deepest stable row stack.
    #[doc(hidden)] pub fn scroll_snap_sample_into(&self, i: usize, pinned: bool, rows: &mut Vec<RowSample>) -> SnapSample {
        rows.clear();
        let top = self.node_target(i)[1];
        let mut container = self.scroll_stack(i).unwrap_or(i);
        let live_children = |p: usize| {
            (p + 1..self.tree.nodes.len())
                .take_while(move |&j| self.tree.nodes[j].parent() >= Some(p))
                .filter(move |&j| {
                    self.tree.nodes[j].parent() == Some(p)
                        && !self.is_exiting(self.tree.nodes[j].id)
                        && self.scene.contains(self.tree.nodes[j].id)
                })
        };
        if self.tree.nodes[container].growth.is_none() {
            loop {
                let mut kids = live_children(container);
                let (Some(first), None) = (kids.next(), kids.next()) else { break };
                if live_children(first).next().is_none() {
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
            base_y64 += f64::from(self.node_local(cur).y);
            if cn.virtual_list() && let Some(v) = self.commit.virtuals.get(cn.path.as_str()) {
                base_y64 += v.layout_origin;
            }
            let Some(p) = cn.parent() else { break };
            cur = p;
        }
        let use_local = cur == i;
        let top64 = f64::from(top);
        let exact_dy_of = |idx: usize| -> f64 {
            if !self.paint.row_dy_exact.is_empty() { self.paint.row_dy_exact_at(idx) } else { f64::from(self.paint.row_dy_at(idx)) }
        };
        let row_entry = |j: usize, base_y: f64, anc_dy: f64, anc_phase: f64, anc_settled: bool| -> RowSample {
            let n = &self.tree.nodes[j];
            let row_h = self.paint.row_h_at(j);
            let nr = self.node_local(j);
            let h_settled = row_h < 0.0 || (row_h - nr.h).abs() <= 1e-4;
            let local_dy = exact_dy_of(j);
            let row_dy = anc_dy + local_dy;
            let bottom_dy = row_dy + if row_h >= 0.0 { f64::from(row_h) - f64::from(nr.h) } else { 0.0 };
            let settled = anc_settled && local_dy.abs() <= 1e-4 && h_settled;
            let cum_phase = anc_phase + self.paint.row_phase_pt_at(j);
            let after_phase_pt = anc_phase + self.paint.row_after_phase_pt_at(j);
            let (raw_top, raw_bottom) = if use_local {
                let y = base_y + f64::from(nr.y);
                (y, y + f64::from(nr.h))
            } else {
                let nt = self.node_target(j);
                (f64::from(nt[1]) - top64, f64::from(nt[3]) - top64)
            };
            let edges = TailEdges { id: n.id, top: raw_top - cum_phase, bottom: raw_bottom - after_phase_pt };
            RowSample { edges, settled, h_settled, row_dy, after_phase_pt, bottom_dy }
        };
        let prefers_tail = |ch: usize| self.node_h(&self.tree.nodes[ch]) > 1e-4 || self.motion.stacks.contains_key(&self.tree.nodes[ch].id);
        let (mut tail_node, mut last) = if pinned {
            let (mut pref, mut fallback) = (None, None);
            for j in live_children(container) {
                let entry = row_entry(j, base_y64, 0.0, 0.0, true);
                rows.push(entry);
                fallback = Some((j, entry));
                if prefers_tail(j) { pref = Some((j, entry)); }
            }
            pref.or(fallback).map_or((None, None), |(j, e)| (Some(j), Some(e)))
        } else {
            let last_idx = live_children(container).filter(|&ch| prefers_tail(ch)).last().or_else(|| live_children(container).last());
            (last_idx, last_idx.map(|j| row_entry(j, base_y64, 0.0, 0.0, true)))
        };
        // Descend into nested growth stacks so `SnapPhase` sees the deepest tail row's causal phase.
        let has_nested_stacks = !self.motion.stacks.is_empty()
            && (self.tree.nodes[container].growth.is_none() || self.motion.stacks.len() > 1);
        if has_nested_stacks {
            let (mut anc_base_y64, mut anc_row_dy, mut anc_phase, mut anc_settled) = (base_y64, 0.0f64, 0.0f64, true);
            while let Some(cur_j) = tail_node && let Some(cur_entry) = last {
                if self.tree.nodes[cur_j].scroll.is_some() { break; }
                let mut probe = cur_j;
                let mut extra_y64 = f64::from(self.node_local(cur_j).y);
                if self.tree.nodes[cur_j].virtual_list()
                    && let Some(v) = self.commit.virtuals.get(self.tree.nodes[cur_j].path.as_str())
                {
                    extra_y64 += v.layout_origin;
                }
                let mut extra_dy = exact_dy_of(cur_j);
                let mut extra_phase = self.paint.row_phase_pt_at(cur_j);
                let mut extra_settled = cur_entry.settled;
                let mut found_stack = (self.tree.nodes[cur_j].growth.is_some()
                    && self.motion.stacks.contains_key(&self.tree.nodes[cur_j].id))
                    .then_some(cur_j);
                if found_stack.is_none() {
                    for _ in 0..8 {
                        let Some(child) = live_children(probe).filter(|&ch| prefers_tail(ch)).last().or_else(|| live_children(probe).last()) else { break };
                        let cn = &self.tree.nodes[child];
                        if cn.scroll.is_some() { break; }
                        let cr = self.node_local(child);
                        extra_y64 += f64::from(cr.y);
                        if cn.virtual_list() && let Some(v) = self.commit.virtuals.get(cn.path.as_str()) {
                            extra_y64 += v.layout_origin;
                        }
                        let c_dy = exact_dy_of(child);
                        let c_rh = self.paint.row_h_at(child);
                        extra_dy += c_dy;
                        extra_phase += self.paint.row_phase_pt_at(child);
                        extra_settled &= c_dy.abs() <= 1e-4 && (c_rh < 0.0 || (c_rh - cr.h).abs() <= 1e-4);
                        if cn.growth.is_some() && self.motion.stacks.contains_key(&cn.id) {
                            found_stack = Some(child);
                            break;
                        }
                        probe = child;
                    }
                }
                let Some(nested) = found_stack else { break };
                (anc_base_y64, anc_row_dy, anc_phase) = (anc_base_y64 + extra_y64, anc_row_dy + extra_dy, anc_phase + extra_phase);
                anc_settled &= extra_settled;
                let (next_node, mut next_last) = if pinned {
                    let mut last_idx = None;
                    for j in live_children(nested) {
                        rows.push(row_entry(j, anc_base_y64, anc_row_dy, anc_phase, anc_settled));
                        last_idx = Some(j);
                    }
                    (last_idx, last_idx.and_then(|_| rows.last().copied()))
                } else {
                    let last_idx = live_children(nested).last();
                    (last_idx, last_idx.map(|j| row_entry(j, anc_base_y64, anc_row_dy, anc_phase, anc_settled)))
                };
                if next_node.is_none() { break; }
                // Preserve any non-delegated outer-row `bottom_dy` and `after_phase_pt` residual
                // when descending into a nested stack.
                let cur_in_outer_stack = self.tree.nodes[cur_j]
                    .parent()
                    .is_some_and(|p| self.motion.stacks.contains_key(&self.tree.nodes[p].id));
                if cur_in_outer_stack
                    && self.paint.row_h_at(cur_j) >= 0.0
                    && let Some(ref mut nl) = next_last
                {
                    let bottom_res = cur_entry.bottom_dy - nl.bottom_dy;
                    if bottom_res.abs() > 1e-6 {
                        nl.bottom_dy += bottom_res;
                    }
                    let after_res = cur_entry.after_phase_pt - nl.after_phase_pt;
                    if after_res.abs() > 1e-6 {
                        nl.after_phase_pt += after_res;
                        nl.edges.bottom -= after_res;
                    }
                    nl.h_settled &= cur_entry.h_settled;
                    nl.settled &= cur_entry.settled;
                    if pinned && let Some(back) = rows.last_mut() {
                        *back = *nl;
                    }
                }
                (tail_node, last) = (next_node, next_last);
            }
        }
        let (tail, tail_settled, tail_h_settled, tail_row_dy, tail_after_phase_pt, tail_bottom_dy) = last.map_or(
            (None, true, true, 0.0, 0.0, 0.0),
            |r| (Some(r.edges), r.settled, r.h_settled, r.row_dy, r.after_phase_pt, r.bottom_dy),
        );
        // True when `container`'s direct-child branch is the tallest scroll child controlling overflow.
        let branch = std::iter::successors(Some(container), |&c| self.tree.nodes[c].parent().filter(|&p| p != i)).last();
        let child_end = |c: usize| {
            let nt = self.node_target(c);
            f64::from(nt[1] - top) + self.stack_extent(c).unwrap_or(f64::from(nt[3] - nt[1]))
        };
        let controls_scroll = branch.is_none_or(|b| {
            let be = child_end(b);
            self.scroll_children(i).all(|c| c == b || child_end(c) <= be + 0.5)
        });
        SnapSample { tail, tail_settled, tail_h_settled, tail_row_dy, tail_after_phase_pt, tail_bottom_dy, virtual_before, controls_scroll }
    }
}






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
