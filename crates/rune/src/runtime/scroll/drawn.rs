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
#[derive(Clone, Copy, Debug, Default, PartialEq)]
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
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SnapAnchor {
    commit_gen: u64,
    drawn: f64,
    exact: f64,
    pinned: bool,
    tail: Option<TailEdges>,
    settled: bool,
    virtual_before: f32,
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
    let mag = prev_exact
        .abs()
        .max(exact.abs())
        .max(prev_tail.top.abs())
        .max(cur_tail.top.abs())
        .max(prev_tail.bottom.abs())
        .max(cur_tail.bottom.abs())
        .max(1.0);
    let edge_tol_px = (8.0 * mag * f64::from(f32::EPSILON) * scale).max(1.0 / 64.0);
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
        match *self {
            SnapPhase::Unseen => true,
            SnapPhase::Active { scale: s, pending_shift, anchor, .. } => {
                s != scale
                    || pending_shift != 0.0
                    || anchor.is_none_or(|a| a.commit_gen != commit_gen || a.pinned != pinned || !a.settled)
            }
        }
    }

    /// Advances the state machine and returns the current quantized vertical rigid-scroll phase.
    pub(in crate::runtime) fn step(&mut self, event: SnapEvent) -> f32 {
        self.step_pair(event).0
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
                        }
                    }
                    pair_phase_px(*phase_px, *quant_px)
                } else {
                    (0.0, 0.0)
                }
            }
            SnapEvent::Still { drawn, exact } => match self {
                SnapPhase::Active { phase_px, quant_px, anchor, .. } => {
                    if let Some(a) = anchor {
                        let drawn64 = f64::from(drawn);
                        a.drawn = drawn64;
                        a.exact = if exact.is_finite() { exact } else { drawn64 };
                    }
                    pair_phase_px(*phase_px, *quant_px)
                }
                SnapPhase::Unseen => (0.0, 0.0),
            },
            SnapEvent::Paint { commit_gen, drawn, exact, pinned, tail, tail_settled, virtual_before, scale } => {
                if !scale.is_finite() || scale <= 0.0 {
                    *self = SnapPhase::Unseen;
                    return (0.0, 0.0);
                }
                let drawn64 = f64::from(drawn);
                let exact64 = if exact.is_finite() { exact } else { drawn64 };
                let next_anchor_from = |prev: Option<SnapAnchor>| {
                    if tail_settled {
                        Some(SnapAnchor { commit_gen, drawn: drawn64, exact: exact64, pinned, tail, settled: true, virtual_before })
                    } else {
                        // Mark unsettled so once the animation finishes we re-capture a fresh
                        // (drawn, exact, tail) snapshot rather than diffing against stale edges.
                        Some(SnapAnchor {
                            commit_gen,
                            drawn: drawn64,
                            exact: exact64,
                            pinned,
                            tail: prev.and_then(|a| a.settled.then_some(a.tail).flatten()),
                            settled: false,
                            virtual_before,
                        })
                    }
                };
                match *self {
                    SnapPhase::Unseen => {
                        *self = SnapPhase::Active {
                            scale,
                            phase_px: 0.0,
                            quant_px: 0.0,
                            pending_shift: 0.0,
                            anchor: next_anchor_from(None),
                        };
                        (0.0, 0.0)
                    }
                    SnapPhase::Active { scale: old_scale, .. } if old_scale != scale => {
                        // DPI or `Cx::zoom` change re-rasterizes the whole viewport; drop old phase.
                        *self = SnapPhase::Active {
                            scale,
                            phase_px: 0.0,
                            quant_px: 0.0,
                            pending_shift: 0.0,
                            anchor: next_anchor_from(None),
                        };
                        (0.0, 0.0)
                    }
                    SnapPhase::Active { scale: _, mut phase_px, mut quant_px, pending_shift, anchor } => {
                        let s64 = f64::from(scale);
                        let mut delta_px = pending_shift * s64;
                        let mut mixed_rigid = false;
                        if let Some(prev) = anchor {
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
                                if prev.settled
                                    && prev.pinned
                                    && pinned
                                    && tail_settled
                                    && let (Some(prev_tail), Some(cur_tail)) = (prev.tail, tail)
                                    && prev_tail.id == cur_tail.id
                                {
                                    match pinned_reflow_absorbed(
                                        prev_tail, cur_tail, prev_drawn, drawn64, prev.exact, exact64, s64,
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
                        *self = SnapPhase::Active {
                            scale,
                            phase_px,
                            quant_px,
                            pending_shift: 0.0,
                            anchor: next_anchor_from(anchor),
                        };
                        pair_phase_px(phase_px, quant_px)
                    }
                }
            }
        }
    }
}

impl RuntimeCore {
    /// Samples `(tail, tail_settled, virtual_before)` for scroll viewport `i` on a commit frame.
    /// Descends through single-child wrapper containers (such as `scroll -> col().px(16) -> rows`)
    /// so non-growth wrapping layouts still anchor to their deepest stable tail row.
    pub(in crate::runtime) fn scroll_snap_sample(&self, i: usize) -> (Option<TailEdges>, bool, f32) {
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
        let last = (container + 1..self.tree.nodes.len())
            .take_while(|&j| self.tree.nodes[j].parent >= Some(container))
            .filter(|&j| {
                self.tree.nodes[j].parent == Some(container)
                    && !self.is_exiting(self.tree.nodes[j].id)
                    && self.scene.contains(self.tree.nodes[j].id)
            })
            .last();
        let Some(last) = last else {
            return (None, true, virtual_before);
        };
        let n = &self.tree.nodes[last];
        let row_h = self.paint.row_h[last];
        let h_settled = row_h < 0.0 || (row_h - (n.target[3] - n.target[1])).abs() <= 1e-4;
        let settled = self.paint.row_dy[last].abs() <= 1e-4 && h_settled;
        let top64 = f64::from(top);
        let tail = TailEdges {
            id: n.id,
            top: f64::from(n.target[1]) - top64,
            bottom: f64::from(n.target[3]) - top64,
        };
        (Some(tail), settled, virtual_before)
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
