//! Where a scroll viewport drew its content last frame, and the hold that keeps a pinned end's
//! pixel through a sub-pixel reversal.
//!
//! As a pinned growth stack's rows and slack settle, its offset can creep back and forth by a
//! fraction of a rounding quantum, which the drawn offset would otherwise follow between two
//! values and re-rasterize the rows under it. A step straight back by less than one quantum
//! holds the pixel it drew; a step one way rounds as ever.
use super::*;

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
    pub(in crate::runtime) fn draw(self, exact: f32, offset: f32, pinned: bool, s: f32) -> (f32, PixelHold) {
        // `grid` rounds to 1/64 of a device pixel, so a hold spanning under one quantum only
        // absorbs rounding noise. Real travel always lands at the layout offset.
        let rounded = grid(exact, s);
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
            && rounded != grid(offset, s)
            && step == -dir
            && ((exact - drawn) * s).abs() < 1.0 / 64.0;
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

/// Tracks the cumulative vertical content shift (in points) absorbed into a scroll viewport's
/// offset by reflow above stationary rows, keeping the rigid pixel-snap phase invariant across
/// resize/reflow commits at fractional scales (`1.25×`, `1.5×`, `1.75×`, zoomed).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct SnapOrigin {
    /// Cumulative reflow offset absorbed into this viewport's scroll offset (points), wrapped
    /// modulo 1 device pixel on paint so `drawn - origin` stays near `drawn`.
    origin: f64,
    /// Last painted tail anchor: `(commit_gen, drawn_offset, tail_node_id, tail_content_y)`.
    tail: Option<(u64, f32, NodeId, f32)>,
}

impl SnapOrigin {
    /// Records an anchor shift (`VirtualList` / history load above a detached reader).
    pub(in crate::runtime) fn shift(&mut self, delta: f64) {
        if delta != 0.0 && delta.is_finite() {
            self.origin += delta;
        }
    }

    /// Resets when the viewport is concealed.
    pub(in crate::runtime) fn reset(&mut self) {
        *self = Self::default();
    }

    /// Updates `origin` when a new commit synchronously shifted a pinned viewport's tail row
    /// and its drawn scroll offset in the same direction (e.g. a message above wrapped during a
    /// pane or window resize), then returns the rigid scroll translation to subtract from
    /// `pinh.rigid[1]` (in points, quantized onto the 1/64 px grid at `s`).
    ///
    /// Pure animation frames (`commit_gen` unchanged) only track the latest tail position so
    /// smooth streaming and fold animations keep whole-pixel lockstep motion.
    pub(in crate::runtime) fn rigid_scroll(
        &mut self,
        commit_gen: u64,
        drawn: f32,
        pinned: bool,
        tail: Option<(NodeId, f32)>,
        s: f32,
    ) -> f32 {
        let prev = self.tail;
        self.tail = tail.map(|(id, y)| (commit_gen, drawn, id, y));
        if pinned
            && let (Some((prev_gen, prev_drawn, prev_id, prev_y)), Some((cur_id, cur_y))) = (prev, tail)
            && prev_gen != commit_gen
            && prev_id == cur_id
        {
            let dy = f64::from(cur_y) - f64::from(prev_y);
            let dd = f64::from(drawn) - f64::from(prev_drawn);
            if dy * dd > 0.0 {
                self.origin += dy.signum() * dy.abs().min(dd.abs());
            }
        }
        if self.origin == 0.0 {
            return drawn;
        }
        let s64 = f64::from(s);
        let phase_px = (self.origin * s64).rem_euclid(1.0);
        let phase_px = if phase_px < 1.0 / 512.0 || phase_px > 1.0 - 1.0 / 512.0 { 0.0 } else { phase_px };
        self.origin = phase_px / s64;
        if phase_px == 0.0 {
            drawn
        } else {
            grid((f64::from(drawn) - self.origin) as f32, s)
        }
    }
}

impl RuntimeCore {
    /// The last present row inside scroll viewport `i` and its presented vertical position
    /// relative to the viewport's layout top (in points), used by [`SnapOrigin::rigid_scroll`].
    pub(in crate::runtime) fn pinned_snap_tail(&self, i: usize) -> Option<(NodeId, f32)> {
        let top = self.tree.nodes[i].target[1];
        let container = self.scroll_stack(i).unwrap_or(i);
        let last = (container + 1..self.tree.nodes.len())
            .take_while(|&j| self.tree.nodes[j].parent >= Some(container))
            .filter(|&j| {
                self.tree.nodes[j].parent == Some(container)
                    && !self.is_exiting(self.tree.nodes[j].id)
                    && self.scene.contains(self.tree.nodes[j].id)
            })
            .last()?;
        if self.paint.row_dy[last].abs() > 1e-4 {
            return None;
        }
        let n = &self.tree.nodes[last];
        Some((n.id, n.target[1] - top))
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

    #[test]
    fn snap_origin_absorbs_pinned_commit_reflow_and_preserves_phase() {
        let tail = NodeId(42);
        for scale in [1.25f32, 1.5, 1.75] {
            let mut so = SnapOrigin::default();
            let r0 = so.rigid_scroll(1, 300.0, true, Some((tail, 400.0)), scale);
            assert_eq!(r0, 300.0);
            let phase0 = (r0 * scale).rem_euclid(1.0);
            // Reflow above shifts both the tail row and the pinned scroll offset by +21 pt.
            let r1 = so.rigid_scroll(2, 321.0, true, Some((tail, 421.0)), scale);
            let phase1 = (r1 * scale).rem_euclid(1.0);
            assert!((phase1 - phase0).abs() < 1e-3, "scale {scale}: phase drifted {phase0} -> {phase1}");
            // Pure animation frames (same commit_gen) leave snap_origin unchanged.
            let r2 = so.rigid_scroll(2, 321.5, true, Some((tail, 421.5)), scale);
            assert!(((r2 - r1) - 0.5).abs() < 1.0 / 32.0, "scale {scale}: pure animation must step with drawn");
        }
    }

    #[test]
    fn snap_origin_absorbs_detached_anchor_shift_and_resets() {
        let mut so = SnapOrigin::default();
        let tail = NodeId(9);
        let r0 = so.rigid_scroll(1, 200.0, false, Some((tail, 500.0)), 1.25);
        so.shift(21.0);
        let r1 = so.rigid_scroll(2, 221.0, false, Some((tail, 521.0)), 1.25);
        assert!(((r1 - r0) * 1.25 - ((r1 - r0) * 1.25).round()).abs() < 1e-3);
        so.reset();
        assert_eq!(so.rigid_scroll(3, 221.0, false, Some((tail, 521.0)), 1.25), 221.0);
    }
}
