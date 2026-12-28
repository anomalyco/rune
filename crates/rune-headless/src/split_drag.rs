//! Explicit, zero-allocation state machine for clamped 1-D splitter and resize-handle drags.
//!
//! Supports point-sized panes (`scale = 1.0`) and normalized ratio splits (`scale = available`
//! with [`ratio_bounds`] / [`clamp_ratio`]).

mod key;
mod ratio;
mod transition;

pub use key::{SplitKeyAxis, SplitKeyConfig, SplitKeyOutcome, step_key};
pub use ratio::{clamp_ratio, clamp_value, ratio_bounds, snap_value};
pub use transition::step;

#[cfg(test)]
#[path = "split_drag_tests.rs"]
mod tests;

/// Sign mapping from positive pointer travel along the drag axis to value change.
/// Combine edge side and layout direction via `DragDirection::from_reversed(trailing ^ rtl)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DragDirection {
    /// Positive axis travel increases the value.
    #[default]
    Forward,
    /// Positive axis travel decreases the value.
    Reversed,
}

impl DragDirection {
    /// Returns [`Self::Reversed`] when `reversed` is `true`, otherwise [`Self::Forward`].
    pub const fn from_reversed(reversed: bool) -> Self {
        if reversed {
            Self::Reversed
        } else {
            Self::Forward
        }
    }
    /// Signed multiplier (`1.0` for [`Self::Forward`], `-1.0` for [`Self::Reversed`]).
    pub const fn sign(self) -> f32 {
        match self {
            Self::Forward => 1.0,
            Self::Reversed => -1.0,
        }
    }
    /// Applies this direction's sign to `delta`, returning `0.0` when `delta` is non-finite.
    pub fn apply(self, delta: f32) -> f32 {
        if delta.is_finite() {
            self.sign() * delta
        } else {
            0.0
        }
    }
}

/// Configuration controlling how [`step`] maps pointer travel into clamped value updates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SplitDragConfig {
    /// Sign mapping from positive axis travel to value change.
    pub direction: DragDirection,
    /// Axis travel required to promote `Pressed -> Dragging` (`0.0` = any nonzero travel).
    pub threshold: f32,
    /// Divisor from pointer travel to value units (`1.0` for points, available span for ratios).
    pub scale: f32,
    /// Optional quantization bucket size (`Some(4.0)`, `Some(32.0)`). Exact bounds always fire.
    pub bucket_step: Option<f32>,
    /// Minimum delta to emit [`SplitDragEffect::UpdateLive`] (default `f32::EPSILON`).
    pub epsilon: f32,
    /// When `true`, [`SplitDragEvent::Press`] ignores multi-click presses (`clicks > 1`).
    pub ignore_multi_click: bool,
    /// Snap distance in value units around each detent (`0.0` disables snapping).
    pub snap_threshold: f32,
    /// Inline snap detent targets in value units (first `detent_len` entries are active).
    detents: [f32; Self::MAX_DETENTS],
    detent_len: u8,
}

impl Default for SplitDragConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl SplitDragConfig {
    /// Maximum number of snap detents stored inline without heap allocation.
    pub const MAX_DETENTS: usize = 8;

    /// Default point-space configuration (`scale = 1.0`, `threshold = 0.0`, `Forward`).
    pub const fn new() -> Self {
        Self {
            direction: DragDirection::Forward,
            threshold: 0.0,
            scale: 1.0,
            bucket_step: None,
            epsilon: f32::EPSILON,
            ignore_multi_click: false,
            snap_threshold: 0.0,
            detents: [0.0; Self::MAX_DETENTS],
            detent_len: 0,
        }
    }
    /// Alias for [`Self::new`] emphasizing point/pixel coordinates (`scale = 1.0`).
    pub const fn points() -> Self {
        Self::new()
    }
    /// Ratio-space configuration dividing pointer travel in points by `available`.
    pub const fn ratio(available: f32) -> Self {
        Self {
            scale: available,
            ..Self::new()
        }
    }
    /// Sets [`Self::direction`].
    pub const fn direction(mut self, direction: DragDirection) -> Self {
        self.direction = direction;
        self
    }
    /// Sets [`Self::direction`] via [`DragDirection::from_reversed`].
    pub const fn reversed(mut self, reversed: bool) -> Self {
        self.direction = DragDirection::from_reversed(reversed);
        self
    }
    /// Sets [`Self::threshold`] in axis points; non-finite or negative values become `0.0`.
    pub fn threshold(mut self, threshold: f32) -> Self {
        self.threshold = nonneg(threshold);
        self
    }
    /// Sets [`Self::scale`]. Non-finite or `<= 0.0` values cause `Moved` to be ignored.
    pub const fn scale(mut self, scale: f32) -> Self {
        self.scale = scale;
        self
    }
    /// Sets [`Self::bucket_step`]; non-finite or `<= 0.0` values become `None`.
    pub fn bucket_step(mut self, step: Option<f32>) -> Self {
        self.bucket_step = pos(step);
        self
    }
    /// Sets [`Self::epsilon`]; non-finite or negative values become `0.0`.
    pub fn epsilon(mut self, epsilon: f32) -> Self {
        self.epsilon = nonneg(epsilon);
        self
    }
    /// Sets [`Self::ignore_multi_click`].
    pub const fn ignore_multi_click(mut self, ignore: bool) -> Self {
        self.ignore_multi_click = ignore;
        self
    }
    /// Sets [`Self::snap_threshold`] in value units (points when `scale == 1.0`, ratio units when
    /// using [`Self::ratio`]). Non-finite or `<= 0.0` values disable snapping.
    pub fn snap(mut self, threshold: f32) -> Self {
        self.snap_threshold = nonneg(threshold);
        self
    }
    /// Sets up to [`Self::MAX_DETENTS`] snap detent targets in value units. Non-finite values and
    /// entries beyond [`Self::MAX_DETENTS`] are ignored.
    pub fn detents(mut self, detents: impl AsRef<[f32]>) -> Self {
        self.set_detents_inner(detents.as_ref());
        self
    }
    /// Returns the configured finite snap detent targets.
    pub fn snap_detents(&self) -> &[f32] {
        &self.detents[..usize::from(self.detent_len)]
    }
    fn set_detents_inner(&mut self, detents: &[f32]) {
        self.detents = [0.0; Self::MAX_DETENTS];
        let mut len = 0;
        for &d in detents {
            if len == Self::MAX_DETENTS {
                break;
            }
            if d.is_finite() {
                self.detents[len] = d;
                len += 1;
            }
        }
        self.detent_len = len as u8;
    }
}

/// Anchor origin status for an active [`SplitDragState::Dragging`] gesture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DragAnchor {
    /// Still anchored at the initial press.
    #[default]
    Initial,
    /// Reanchored mid-gesture; no subsequent `Moved` has been applied yet.
    ReanchoredPending,
    /// Reanchored mid-gesture and updated by at least one `Moved`.
    Reanchored,
}

/// Explicit state machine for a clamped 1-D splitter drag (`Copy`, zero heap allocation).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum SplitDragState {
    /// No pointer press is active on the divider.
    #[default]
    Idle,
    /// Pressed on the divider; waiting for travel to satisfy [`SplitDragConfig::threshold`].
    Pressed {
        origin: f32,
        base_value: f32,
        initial_value: f32,
        min: f32,
        max: f32,
        reanchored: bool,
    },
    /// Travel crossed the drag threshold and is actively resizing the divider.
    Dragging {
        origin: f32,
        base_value: f32,
        initial_value: f32,
        current: f32,
        bucket_baseline: f32,
        min: f32,
        max: f32,
        anchor: DragAnchor,
    },
}

impl SplitDragState {
    /// Returns `true` when no press or drag is active.
    pub const fn is_idle(&self) -> bool {
        matches!(self, Self::Idle)
    }
    /// Returns `true` while pressed before crossing the drag threshold.
    pub const fn is_pressed(&self) -> bool {
        matches!(self, Self::Pressed { .. })
    }
    /// Returns `true` once travel has crossed the drag threshold.
    pub const fn is_dragging(&self) -> bool {
        matches!(self, Self::Dragging { .. })
    }
    /// Returns `true` while either [`Self::Pressed`] or [`Self::Dragging`].
    pub const fn is_active(&self) -> bool {
        !self.is_idle()
    }
    /// Original pre-drag value captured on press, if active.
    pub const fn initial_value(&self) -> Option<f32> {
        match *self {
            Self::Idle => None,
            Self::Pressed {
                initial_value: v, ..
            }
            | Self::Dragging {
                initial_value: v, ..
            } => Some(v),
        }
    }
    /// Current anchor base value (updated by [`SplitDragEvent::Reanchor`]), if active.
    pub const fn base_value(&self) -> Option<f32> {
        match *self {
            Self::Idle => None,
            Self::Pressed { base_value: v, .. } | Self::Dragging { base_value: v, .. } => Some(v),
        }
    }
    /// Latest live value (or clamped `base_value` right after `Reanchor`), if active.
    pub const fn current_value(&self) -> Option<f32> {
        match *self {
            Self::Idle => None,
            Self::Pressed {
                base_value: b,
                min,
                max,
                reanchored: true,
                ..
            }
            | Self::Dragging {
                base_value: b,
                min,
                max,
                anchor: DragAnchor::ReanchoredPending,
                ..
            } => Some(if b < min {
                min
            } else if b > max {
                max
            } else {
                b
            }),
            Self::Pressed {
                initial_value: v, ..
            }
            | Self::Dragging { current: v, .. } => Some(v),
        }
    }
    /// Active `(min, max)` clamp bounds, if pressed or dragging.
    pub const fn bounds(&self) -> Option<(f32, f32)> {
        match *self {
            Self::Idle => None,
            Self::Pressed { min, max, .. } | Self::Dragging { min, max, .. } => Some((min, max)),
        }
    }
    /// Bitwise equality comparison distinguishing `-0.0` from `+0.0`.
    pub fn same_bits(self, other: Self) -> bool {
        let pack = |s: Self| match s {
            Self::Idle => (0u8, [0.0; 7]),
            Self::Pressed {
                origin: o,
                base_value: b,
                initial_value: i,
                min: l,
                max: h,
                reanchored: r,
            } => (1 + u8::from(r), [o, b, i, l, h, 0.0, 0.0]),
            Self::Dragging {
                origin: o,
                base_value: b,
                initial_value: i,
                current: c,
                bucket_baseline: k,
                min: l,
                max: h,
                anchor,
            } => (3 + anchor as u8, [o, b, i, c, k, l, h]),
        };
        let ((ta, a), (tb, b)) = (pack(self), pack(other));
        ta == tb && a.map(f32::to_bits) == b.map(f32::to_bits)
    }
    /// Advances this state machine with `event` under `config`. Equivalent to [`step`].
    pub fn step(&mut self, event: SplitDragEvent, config: &SplitDragConfig) -> SplitDragEffects {
        step(self, event, config)
    }
}

/// Input events accepted by [`step`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SplitDragEvent {
    /// Pressed at `origin` with current `value` and bounds `[min, max]` (`max` may be `+inf`).
    Press {
        origin: f32,
        value: f32,
        min: f32,
        max: f32,
        clicks: u32,
    },
    /// Moved to axis coordinate `position` (or travel since press when `origin == 0.0`).
    Moved { position: f32 },
    /// Replaces `origin`, `base_value`, and `[min, max]` mid-gesture while keeping `initial_value`.
    Reanchor {
        origin: f32,
        base_value: f32,
        min: f32,
        max: f32,
    },
    /// Released normally, ending any active gesture.
    Release,
    /// Cancelled (`Escape`, focus loss, or preemption), restoring `initial_value`.
    Cancel,
    /// Resets directly to `value` and returns to [`SplitDragState::Idle`].
    Reset { value: f32 },
}

impl SplitDragEvent {
    /// Single-click [`Self::Press`] (`clicks: 1`).
    pub const fn press(origin: f32, value: f32, min: f32, max: f32) -> Self {
        Self::press_clicks(origin, value, min, max, 1)
    }
    /// [`Self::Press`] carrying an explicit `clicks` count.
    pub const fn press_clicks(origin: f32, value: f32, min: f32, max: f32, clicks: u32) -> Self {
        Self::Press {
            origin,
            value,
            min,
            max,
            clicks,
        }
    }
}

/// Primary value effect emitted by [`step`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SplitDragEffect {
    /// Deduplicated live/preview value computed from pointer movement.
    UpdateLive(f32),
    /// Final value when a `Pressed` or `Dragging` gesture releases normally.
    Commit { value: f32, changed: bool },
    /// Pre-drag `initial_value` to restore when a `Pressed` or `Dragging` gesture cancels.
    Cancel { restore: f32, changed: bool },
    /// Explicit reset value emitted in response to [`SplitDragEvent::Reset`].
    Reset { value: f32 },
}

/// Stack-allocated, `Copy` result returned by [`step`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SplitDragEffects {
    /// Primary value transition emitted by this step, if any.
    pub effect: Option<SplitDragEffect>,
    /// `true` on the exact `Moved` transition from `Pressed` to `Dragging`.
    pub became_dragging: bool,
    /// `true` on `Moved` when `bucket_step` is active and a bucket or exact bound was hit.
    pub bucket_or_bound_crossed: bool,
}

impl SplitDragEffects {
    /// Empty effect record representing a no-op transition.
    pub const EMPTY: Self = Self {
        effect: None,
        became_dragging: false,
        bucket_or_bound_crossed: false,
    };
    const fn only(effect: SplitDragEffect) -> Self {
        Self {
            effect: Some(effect),
            ..Self::EMPTY
        }
    }
    /// Returns `true` when no effect, drag promotion, or bucket/bound crossing occurred.
    pub const fn is_empty(&self) -> bool {
        self.effect.is_none() && !self.became_dragging && !self.bucket_or_bound_crossed
    }
    /// Extracts the value of [`SplitDragEffect::UpdateLive`], if emitted.
    pub const fn live(&self) -> Option<f32> {
        match self.effect {
            Some(SplitDragEffect::UpdateLive(v)) => Some(v),
            _ => None,
        }
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<SplitDragState>() <= 32);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<SplitDragEffects>() <= 16);

/// Returns `true` for a primary/single click (`clicks <= 1`).
pub const fn is_primary_click(clicks: u32) -> bool {
    clicks <= 1
}

fn normalize_bounds(min: f32, max: f32) -> Option<(f32, f32)> {
    (min.is_finite() && (max.is_finite() || max == f32::INFINITY)).then(|| (min, max.max(min)))
}
fn nonneg(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}
fn pos(v: Option<f32>) -> Option<f32> {
    v.filter(|x| x.is_finite() && *x > 0.0)
}
fn value_changed(next: f32, prev: f32, eps: f32) -> bool {
    let e = nonneg(eps);
    if e == 0.0 {
        next != prev
    } else {
        (next - prev).abs() > e
    }
}
fn hit_bound(next: f32, prev: f32, min: f32, max: f32) -> bool {
    (next == min && prev != min) || (next == max && prev != max)
}
