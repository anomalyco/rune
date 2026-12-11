//! Fixed-capacity rolling live bar ring and explicit Y-axis ceiling hysteresis state machine.
//!
//! Fed directly on the UI thread by [`super::PerfObserverHandle::observe`] from
//! [`crate::WindowMonitor::latest_frame`] in `O(1)` with zero heap allocation, and sampled
//! passively during paint by `El::shape_with_rev`.

use std::time::Duration;

use rune::time::Instant;

use crate::FrameSample;
use crate::ui::snapshot::{FramePoint, dur_ms};

/// Number of recent `Drawn` frame bars retained in [`LiveRing`].
pub const PLOT_CAPACITY: usize = 180;

/// Fallback frame work budget in milliseconds when a non-finite or non-positive value is passed.
pub const DEFAULT_BUDGET_MS: f32 = 5.0;

/// Minimum Y-axis ceiling in milliseconds for the frame histogram and tape charts.
pub const BASE_CEIL_MS: f32 = 8.0;

/// Discrete Y-axis ceiling rungs (milliseconds) to keep axis labels readable and steady.
pub const CEIL_RUNGS: [f32; 6] = [8.0, 16.0, 24.0, 32.0, 48.0, 64.0];

/// Downward ceiling hold duration so transient spikes do not ping-pong Y-axis labels.
pub const CEIL_HOLD_DOWN: Duration = Duration::from_millis(1_800);

/// Clamps invalid budgets back to [`DEFAULT_BUDGET_MS`].
#[inline]
pub fn sanitize_budget_ms(budget_ms: f32) -> f32 {
    if budget_ms.is_finite() && budget_ms > 0.0 {
        budget_ms
    } else {
        DEFAULT_BUDGET_MS
    }
}

/// Base Y-axis ceiling for a given frame work budget: `max(8.0, budget * 1.6)`.
///
/// Falls back to `f32::MAX` (never infinity) if `budget_ms * 1.6` overflows `f32`.
#[inline]
pub fn base_ceil_for_budget(budget_ms: f32) -> f32 {
    let budget = f64::from(sanitize_budget_ms(budget_ms));
    let raw = f64::from(BASE_CEIL_MS).max(budget * 1.6);
    if raw.is_finite() && raw <= f64::from(f32::MAX) {
        raw as f32
    } else {
        f32::MAX
    }
}

/// Selects the smallest rung in [`CEIL_RUNGS`] covering `max_seen * 1.08`, staying at
/// `max(8.0, budget * 1.6)` when `max_seen <= base_ceil`.
pub fn ceil_rung_for_max(max_seen: f64, budget_ms: f32) -> f32 {
    let base_ceil_f32 = base_ceil_for_budget(budget_ms);
    let base_ceil = f64::from(base_ceil_f32);
    if !max_seen.is_finite() || max_seen <= base_ceil {
        return base_ceil_f32;
    }
    let target = max_seen * 1.08;
    for rung in CEIL_RUNGS {
        let r = f64::from(rung);
        if r >= target && r >= base_ceil {
            return rung;
        }
    }
    CEIL_RUNGS[CEIL_RUNGS.len() - 1].max(base_ceil_f32)
}

/// Compact per-frame GPU bar sample stored in [`LiveRing`].
///
/// Negative `work_ms` or `p995_ms` denotes unavailable data (`None`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiveBar {
    pub work_ms: f32,
    pub p995_ms: f32,
    pub alloc_bytes: Option<u64>,
}

impl Default for LiveBar {
    fn default() -> Self {
        Self {
            work_ms: -1.0,
            p995_ms: -1.0,
            alloc_bytes: None,
        }
    }
}

impl LiveBar {
    /// Builds a bar entry from a [`FrameSample`] produced by [`crate::WindowMonitor`].
    #[inline]
    pub fn from_sample(sample: &FrameSample) -> Self {
        let work_ms = sample
            .work
            .map(|d| dur_ms(d) as f32)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(-1.0);
        let p995_ms = sample
            .rolling_p995
            .map(|b| dur_ms(b.lower) as f32)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(-1.0);
        Self {
            work_ms,
            p995_ms,
            alloc_bytes: sample.ui_alloc.map(|a| a.bytes),
        }
    }

    /// Builds a bar entry from a projected snapshot [`FramePoint`].
    #[inline]
    pub fn from_point(point: &FramePoint) -> Self {
        let work_ms = point
            .work_ms
            .map(|v| v as f32)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(-1.0);
        let p995_ms = point
            .rolling_p995
            .map(|b| b.lower_ms as f32)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(-1.0);
        Self {
            work_ms,
            p995_ms,
            alloc_bytes: point.ui_alloc_bytes,
        }
    }

    /// Returns `Some(work_ms)` when strictly positive and finite.
    #[inline]
    pub fn work_ms_pos(self) -> Option<f32> {
        (self.work_ms.is_finite() && self.work_ms > 0.0).then_some(self.work_ms)
    }

    /// Returns `Some(p995_ms)` when non-negative and finite.
    #[inline]
    pub fn p995_ms_opt(self) -> Option<f32> {
        (self.p995_ms.is_finite() && self.p995_ms >= 0.0).then_some(self.p995_ms)
    }
}

/// Fixed 180-slot circular buffer of [`LiveBar`] entries (zero heap allocation, `O(1)` push).
#[derive(Clone, Debug)]
pub struct LiveRing {
    buf: [LiveBar; PLOT_CAPACITY],
    head: usize,
    len: usize,
}

impl Default for LiveRing {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveRing {
    /// Creates an empty rolling bar ring.
    pub fn new() -> Self {
        Self {
            buf: [LiveBar::default(); PLOT_CAPACITY],
            head: 0,
            len: 0,
        }
    }

    /// Pushes one newest bar, overwriting the oldest entry once full.
    #[inline]
    pub fn push(&mut self, bar: LiveBar) {
        self.buf[self.head] = bar;
        self.head = (self.head + 1) % PLOT_CAPACITY;
        if self.len < PLOT_CAPACITY {
            self.len += 1;
        }
    }

    /// Empties the ring in `O(1)` without altering backing storage.
    #[inline]
    pub fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }

    /// Number of retained bars (`0..=PLOT_CAPACITY`).
    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Returns `true` when zero bars are retained.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns the `i`-th bar in oldest-to-newest order (`None` if `i >= self.len()`).
    #[inline]
    pub fn get_oldest(&self, i: usize) -> Option<LiveBar> {
        if i >= self.len {
            return None;
        }
        let start = (self.head + PLOT_CAPACITY - self.len) % PLOT_CAPACITY;
        Some(self.buf[(start + i) % PLOT_CAPACITY])
    }

    /// Yields up to `n` newest bars in oldest-to-newest order.
    #[inline]
    pub fn iter_tail(&self, n: usize) -> impl Iterator<Item = LiveBar> + '_ {
        let count = n.min(self.len);
        let skip = self.len - count;
        let start = (self.head + PLOT_CAPACITY - self.len) % PLOT_CAPACITY;
        (skip..self.len).map(move |i| self.buf[(start + i) % PLOT_CAPACITY])
    }

    /// Copies all retained bars in oldest-to-newest order.
    pub fn to_vec(&self) -> Vec<LiveBar> {
        // At most two contiguous runs (before and after the wrap): two `memcpy`s, not a
        // modulo per bar.
        let start = (self.head + PLOT_CAPACITY - self.len) % PLOT_CAPACITY;
        let first = (PLOT_CAPACITY - start).min(self.len);
        let mut out = Vec::with_capacity(self.len);
        out.extend_from_slice(&self.buf[start..start + first]);
        out.extend_from_slice(&self.buf[..self.len - first]);
        out
    }

    /// Copies the ring contents into `dst` in place with zero heap allocation.
    #[inline]
    pub fn copy_into(&self, dst: &mut Self) {
        dst.buf = self.buf;
        dst.head = self.head;
        dst.len = self.len;
    }

    /// Maximum retained UI allocation bytes across the full ring so bars do not jump vertically
    /// when a single spike exits the leftmost visible pixel column.
    pub fn max_alloc_bytes(&self) -> u64 {
        let mut max_b = 0u64;
        for bar in self.iter_tail(self.len) {
            if let Some(b) = bar.alloc_bytes {
                max_b = max_b.max(b);
            }
        }
        max_b
    }

    /// Raw unsmoothed Y-axis ceiling rung across all retained bars plus the latest rolling P99.5.
    pub fn raw_ceil_rung(&self, budget_ms: f32, latest_p995: Option<f32>) -> f32 {
        let mut max_seen = 0.0f64;
        for bar in self.iter_tail(self.len) {
            if let Some(ms) = bar.work_ms_pos() {
                max_seen = max_seen.max(f64::from(ms));
            }
            if let Some(q) = bar.p995_ms_opt() {
                max_seen = max_seen.max(f64::from(q));
            }
        }
        if let Some(lp) = latest_p995.filter(|v| v.is_finite()) {
            max_seen = max_seen.max(f64::from(lp));
        }
        ceil_rung_for_max(max_seen, budget_ms)
    }
}

/// Explicit downward-hysteresis state machine for the frame chart Y-axis ceiling.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CeilState {
    Settled { rung_ms: f32 },
    HoldingDown { rung_ms: f32, hold_until: Instant },
}

/// Inputs to [`step_ceil`].
#[derive(Clone, Copy, Debug)]
pub enum CeilEvent {
    Sample { raw_rung: f32, now: Instant },
    Clear { base_ceil: f32 },
    Frozen,
}

impl CeilState {
    /// Initializes a settled ceiling at the base rung for `budget_ms`.
    #[inline]
    pub fn new(budget_ms: f32) -> Self {
        Self::Settled {
            rung_ms: base_ceil_for_budget(budget_ms),
        }
    }

    /// Currently active Y-axis ceiling rung in milliseconds.
    #[inline]
    pub fn rung_ms(self) -> f32 {
        match self {
            Self::Settled { rung_ms } | Self::HoldingDown { rung_ms, .. } => rung_ms,
        }
    }
}

/// Advances [`CeilState`].
///
/// Upward steps commit immediately so Y-axis labels stay synchronized with rising spikes;
/// downward drops hold for [`CEIL_HOLD_DOWN`] and never arm an idle wake on their own.
pub fn step_ceil(state: &mut CeilState, event: CeilEvent) {
    match event {
        CeilEvent::Frozen => {}
        CeilEvent::Clear { base_ceil } => {
            let rung_ms = if base_ceil.is_finite() && base_ceil > 0.0 {
                base_ceil
            } else {
                BASE_CEIL_MS
            };
            *state = CeilState::Settled { rung_ms };
        }
        CeilEvent::Sample { raw_rung, now } => {
            if !raw_rung.is_finite() || raw_rung <= 0.0 {
                return;
            }
            let cur = state.rung_ms();
            if raw_rung >= cur {
                *state = CeilState::Settled { rung_ms: raw_rung };
            } else {
                match *state {
                    CeilState::Settled { .. } => {
                        *state = CeilState::HoldingDown {
                            rung_ms: cur,
                            hold_until: now + CEIL_HOLD_DOWN,
                        };
                    }
                    CeilState::HoldingDown { hold_until, .. } if now >= hold_until => {
                        *state = CeilState::Settled { rung_ms: raw_rung };
                    }
                    CeilState::HoldingDown { .. } => {}
                }
            }
        }
    }
}

/// Integer device-pixel bar grid shared across horizontal and vertical bar charts so scrolling by
/// one bar per frame never strobes subpixel bar widths (`1 <-> 2 px` at `1x`, `3 <-> 4 px` at `2x`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PixelGrid {
    pub span_px: f32,
    pub step_px: f32,
    pub visible: usize,
    pub bar_pt: f32,
    pub px: f32,
}

impl PixelGrid {
    /// Computes an integer device-pixel grid for `span_pt` logical points at display `scale`.
    #[inline]
    pub fn for_span(span_pt: f32, scale: f32) -> Self {
        let sc = if scale.is_finite() && scale > 0.0 {
            scale.max(0.25)
        } else {
            1.0
        };
        let span = if span_pt.is_finite() && span_pt > 0.0 {
            span_pt
        } else {
            1.0
        };
        let scaled = span * sc;
        let span_px = if scaled.is_finite() {
            scaled.floor().max(1.0)
        } else {
            f32::from(u16::MAX)
        };
        let step_px = (span_px / PLOT_CAPACITY as f32).ceil().max(1.0);
        let visible = (span_px / step_px).floor().clamp(1.0, PLOT_CAPACITY as f32) as usize;
        let bar_px = match step_px as u32 {
            0..=2 => 1.0,
            3 => 2.0,
            s => (s - (s / 4).max(1)) as f32,
        };
        let px = 1.0 / sc;
        Self {
            span_px,
            step_px,
            visible,
            bar_pt: bar_px * px,
            px,
        }
    }

    /// Trailing-edge anchored leading coordinate in logical points.
    ///
    /// The newest slot (`count - 1`) ends flush to `span_px`, leaving a `step_px - bar_px`
    /// trailing gap after the bar.
    #[inline]
    pub fn slot_pos(self, i: usize, count: usize) -> f32 {
        (self.span_px - (count.saturating_sub(i) as f32 * self.step_px)) * self.px
    }
}

/// Appends `[x, y]` while collapsing consecutive collinear horizontal runs (e.g. rolling P99.5).
#[inline]
pub fn push_collinear_pt(pts: &mut Vec<[f32; 2]>, x: f32, y: f32) {
    let n = pts.len();
    if n >= 2 && (pts[n - 1][1] - y).abs() <= 1e-4 && (pts[n - 2][1] - y).abs() <= 1e-4 {
        pts[n - 1][0] = x;
    } else {
        pts.push([x, y]);
    }
}
