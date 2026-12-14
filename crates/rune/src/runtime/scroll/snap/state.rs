//! Retained per-viewport CSS Scroll Snap state, pending wheel intent, and strategy/hit values.

use super::*;

/// Pending post-wheel snap intent for direct (non-notched) wheel deltas.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(in crate::runtime::scroll) enum PendingSnap {
    #[default]
    None,
    /// Unphased 1:1 wheel deltas accumulated since `origin`; resolved once per frame step.
    From(f64),
    /// Snap nearest to the current offset (after a phased gesture ends).
    Nearest,
    /// A phased trackpad gesture is active on this axis; wait for `wheel_ended`.
    Phased,
    /// A continuous direct scroll gesture (`autoscroll`, `drag_edge`, selection `edge_scroll`)
    /// is active on this axis; settle once it stops holding the viewport.
    Held,
}

/// Per-axis target and deferred wheel snap state (`0 = Y`, `1 = X` via `usize::from(h)`).
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::runtime::scroll) struct AxisSnap {
    pub(in crate::runtime::scroll) target: Option<NodeId>,
    pub(in crate::runtime::scroll) settled: Option<f64>,
    pub(in crate::runtime::scroll) pending: PendingSnap,
}

/// Per-viewport retained CSS Scroll Snap state stored inline on [`ScrollState`].
#[derive(Clone, Debug, Default)]
pub(in crate::runtime) struct SnapState {
    pub(in crate::runtime::scroll) axes: [AxisSnap; 2],
    pub(in crate::runtime::scroll) last_commit: u64,
    pub(in crate::runtime::scroll) last_view: [f32; 2],
    pub(in crate::runtime::scroll) last_max: [f64; 2],
    pub(in crate::runtime::scroll) initialized: bool,
    pub(in crate::runtime::scroll) was_coasting: [bool; 2],
    pub(in crate::runtime::scroll) last_axis_x: bool,
    /// `None` before the first settled report; `Some(key)` holds the last reported child key.
    pub(in crate::runtime::scroll) reported: Option<Option<Rc<str>>>,
}

const _: () = assert!(
    std::mem::size_of::<AxisSnap>()
        == std::mem::size_of::<Option<NodeId>>() + std::mem::size_of::<Option<f64>>() + std::mem::size_of::<PendingSnap>()
);

impl SnapState {
    #[inline]
    pub(super) fn clear_targets(&mut self) {
        self.axes = [AxisSnap::default(); 2];
        self.was_coasting = [false; 2];
    }

    #[inline]
    pub(super) fn target(&self, h: bool) -> Option<NodeId> { self.axes[usize::from(h)].target }

    #[inline]
    pub(super) fn settled(&self, h: bool) -> Option<f64> { self.axes[usize::from(h)].settled }

    #[inline]
    pub(in crate::runtime::scroll) fn clear_axis(&mut self, h: bool) {
        self.axes[usize::from(h)] = AxisSnap::default();
        self.was_coasting[usize::from(h)] = false;
    }

    #[inline]
    pub(in crate::runtime::scroll) fn set_target(&mut self, h: bool, id: Option<NodeId>, settled: Option<f64>) {
        let a = &mut self.axes[usize::from(h)];
        (a.target, a.settled) = (id, settled);
        if id.is_some() { self.last_axis_x = h; }
    }

    #[inline]
    pub(super) fn pending(&self, h: bool) -> PendingSnap { self.axes[usize::from(h)].pending }

    #[inline]
    pub(in crate::runtime::scroll) fn set_pending(&mut self, h: bool, p: PendingSnap) {
        self.axes[usize::from(h)].pending = p;
    }

    #[inline]
    pub(in crate::runtime::scroll) fn record_hit(&mut self, h: bool, hit: Option<SnapHit>) {
        self.set_pending(h, PendingSnap::None);
        self.set_target(h, hit.map(|x| x.id), hit.map(|x| x.offset));
    }

    #[inline]
    pub(in crate::runtime) fn was_coasting(&self, h: bool) -> bool { self.was_coasting[usize::from(h)] }

    #[inline]
    pub(super) fn set_was_coasting(&mut self, h: bool, v: bool) { self.was_coasting[usize::from(h)] = v; }
}

/// How a scroll operation selects among eligible snap points on one axis.
#[derive(Clone, Copy, Debug)]
pub(in crate::runtime::scroll) enum SnapStrategy {
    /// Nearest eligible snap point to `intended`.
    Nearest { intended: f64 },
    /// Nearest eligible snap point to `intended` strictly in `dir` (`+1.0` / `-1.0`) from `start`,
    /// stopping at the first `ScrollSnapStop::Always` candidate crossed along the way.
    EndAndDirection { start: f64, intended: f64, dir: f64 },
}

/// Selected snap candidate on one axis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime::scroll) struct SnapHit {
    pub(in crate::runtime::scroll) id: NodeId,
    pub(in crate::runtime::scroll) offset: f64,
}
