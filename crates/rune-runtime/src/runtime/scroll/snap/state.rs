//! Retained per-viewport CSS Scroll Snap state, pending wheel intent, and strategy/hit values.

use super::*;

/// Pending post-wheel snap intent for direct (non-notched) wheel deltas.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum PendingSnap {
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
#[doc(hidden)] pub struct AxisSnap {
    #[doc(hidden)] pub target: Option<NodeId>,
    #[doc(hidden)] pub settled: Option<f64>,
    #[doc(hidden)] pub pending: PendingSnap,
}

/// Per-viewport retained CSS Scroll Snap state stored inline on [`ScrollState`].
#[derive(Clone, Debug, Default)]
#[doc(hidden)] pub struct SnapState {
    #[doc(hidden)] pub axes: [AxisSnap; 2],
    #[doc(hidden)] pub last_commit: u64,
    #[doc(hidden)] pub last_view: [f32; 2],
    #[doc(hidden)] pub last_max: [f64; 2],
    #[doc(hidden)] pub initialized: bool,
    #[doc(hidden)] pub was_coasting: [bool; 2],
    #[doc(hidden)] pub last_axis_x: bool,
    /// `None` before the first settled report; `Some(key)` holds the last reported child key.
    #[doc(hidden)] pub reported: Option<Option<Rc<str>>>,
    /// Accumulated fractional wheel-detent ticks per axis (`0 = Y`, `1 = X`) in scroll-offset
    /// direction while waiting for a full detent (`>= 1.0`).
    #[doc(hidden)] pub wheel_ticks: [f64; 2],
    /// Accumulated raw scroll-offset delta (points) paired with [`Self::wheel_ticks`].
    #[doc(hidden)] pub wheel_delta: [f64; 2],
}

const _: () = assert!(
    std::mem::size_of::<AxisSnap>()
        == std::mem::size_of::<Option<NodeId>>() + std::mem::size_of::<Option<f64>>() + std::mem::size_of::<PendingSnap>()
);

impl SnapState {
    #[inline]
    #[doc(hidden)] pub fn clear_targets(&mut self) {
        self.axes = [AxisSnap::default(); 2];
        self.was_coasting = [false; 2];
        self.wheel_ticks = [0.0; 2];
        self.wheel_delta = [0.0; 2];
    }

    #[inline]
    #[doc(hidden)] pub fn target(&self, h: bool) -> Option<NodeId> { self.axes[usize::from(h)].target }

    #[inline]
    #[doc(hidden)] pub fn settled(&self, h: bool) -> Option<f64> { self.axes[usize::from(h)].settled }

    #[inline]
    #[doc(hidden)] pub fn clear_axis(&mut self, h: bool) {
        self.axes[usize::from(h)] = AxisSnap::default();
        self.was_coasting[usize::from(h)] = false;
        self.clear_wheel_accum(h);
    }

    #[inline]
    #[doc(hidden)] pub fn clear_wheel_accum(&mut self, h: bool) {
        let a = usize::from(h);
        self.wheel_ticks[a] = 0.0;
        self.wheel_delta[a] = 0.0;
    }

    #[inline]
    #[doc(hidden)] pub fn set_wheel_accum(&mut self, h: bool, ticks: f64, delta: f64) {
        let a = usize::from(h);
        self.wheel_ticks[a] = ticks;
        self.wheel_delta[a] = delta;
    }

    /// Accumulates fractional sub-detent wheel packets (`0 < |ticks| < 1`) until a full logical
    /// detent (`>= 1.0`) is reached so high-resolution wheels step scroll-snap containers once per
    /// detent instead of once per sub-detent packet. Returns `Some((step_delta, rem_ticks,
    /// rem_delta))` when a step should run, or `None` while still accumulating.
    #[doc(hidden)] pub fn consume_wheel_delta(
        &mut self,
        h: bool,
        delta: f64,
        ticks: Option<f32>,
    ) -> Option<(f64, f64, f64)> {
        const EPS: f64 = 1e-4;
        if !delta.is_finite() || delta == 0.0 {
            return Some((0.0, 0.0, 0.0));
        }
        let Some(raw_t) = ticks.filter(|t| t.is_finite() && *t != 0.0) else {
            self.clear_wheel_accum(h);
            return Some((delta, 0.0, 0.0));
        };
        let mag = f64::from(raw_t).abs();
        if mag + EPS >= 1.0 {
            self.clear_wheel_accum(h);
            return Some((delta, 0.0, 0.0));
        }
        let signed_t = delta.signum() * mag;
        let a = usize::from(h);
        let (mut acc_t, mut acc_d) = (self.wheel_ticks[a], self.wheel_delta[a]);
        if acc_t != 0.0 && acc_t.signum() != signed_t.signum() {
            acc_t = 0.0;
            acc_d = 0.0;
        }
        acc_t += signed_t;
        acc_d += delta;
        let abs_t = acc_t.abs();
        if abs_t + EPS >= 1.0 {
            let whole = (abs_t + EPS).floor();
            let rem_abs = (abs_t - whole).max(0.0);
            let (rem_t, rem_d) = if rem_abs <= EPS {
                (0.0, 0.0)
            } else {
                (acc_t.signum() * rem_abs, acc_d * (rem_abs / abs_t))
            };
            self.set_wheel_accum(h, rem_t, rem_d);
            Some((acc_d - rem_d, rem_t, rem_d))
        } else {
            self.set_wheel_accum(h, acc_t, acc_d);
            None
        }
    }

    #[inline]
    #[doc(hidden)] pub fn set_target(&mut self, h: bool, id: Option<NodeId>, settled: Option<f64>) {
        let a = &mut self.axes[usize::from(h)];
        (a.target, a.settled) = (id, settled);
        if id.is_some() { self.last_axis_x = h; }
    }

    #[inline]
    #[doc(hidden)] pub fn pending(&self, h: bool) -> PendingSnap { self.axes[usize::from(h)].pending }

    #[inline]
    #[doc(hidden)] pub fn set_pending(&mut self, h: bool, p: PendingSnap) {
        self.axes[usize::from(h)].pending = p;
        if p != PendingSnap::None { self.clear_wheel_accum(h); }
    }

    #[inline]
    #[doc(hidden)] pub fn record_hit(&mut self, h: bool, hit: Option<SnapHit>) {
        self.set_pending(h, PendingSnap::None);
        self.set_target(h, hit.map(|x| x.id), hit.map(|x| x.offset));
        self.clear_wheel_accum(h);
    }

    #[inline]
    #[doc(hidden)] pub fn was_coasting(&self, h: bool) -> bool { self.was_coasting[usize::from(h)] }

    #[inline]
    #[doc(hidden)] pub fn set_was_coasting(&mut self, h: bool, v: bool) { self.was_coasting[usize::from(h)] = v; }
}

/// How a scroll operation selects among eligible snap points on one axis.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub enum SnapStrategy {
    /// Nearest eligible snap point to `intended`.
    Nearest { intended: f64 },
    /// Nearest eligible snap point to `intended` strictly in `dir` (`+1.0` / `-1.0`) from `start`,
    /// stopping at the first `ScrollSnapStop::Always` candidate crossed along the way.
    EndAndDirection { start: f64, intended: f64, dir: f64 },
}

/// Selected snap candidate on one axis.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct SnapHit {
    #[doc(hidden)] pub id: NodeId,
    #[doc(hidden)] pub offset: f64,
}
