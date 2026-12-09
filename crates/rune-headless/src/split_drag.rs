//! Explicit, zero-allocation state machine for clamped 1-D splitter and resize-handle drags.
//!
//! Supports both point-sized panes (`scale = 1.0`, default) and normalized ratio splits
//! (`scale = available_points` with [`ratio_bounds`] / [`clamp_ratio`]) without prescribing
//! layout, persistence, window ownership, compact-pane policy, or commit cadence.

use std::mem::size_of;

use rune::{Key, KeyEvent};

#[cfg(test)]
#[path = "split_drag_tests.rs"]
mod tests;

/// Sign mapping from positive pointer travel along the drag axis to value change.
/// Combine edge side and layout direction via `DragDirection::from_reversed(trailing ^ rtl)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DragDirection {
    /// Positive axis travel increases the value (leading pane in LTR, top pane in vertical splits).
    #[default]
    Forward,
    /// Positive axis travel decreases the value (trailing pane in LTR, leading pane in RTL, bottom dock).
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
    /// Pointer travel in axis points required to promote `Pressed -> Dragging`.
    /// `0.0` promotes on any nonzero travel; values `> 0.0` require `|delta| >= threshold`.
    pub threshold: f32,
    /// Divisor converting signed pointer travel in points into value units (`1.0` for points,
    /// measured available span for ratios). Non-finite or `<= 0.0` safely ignores `Moved`.
    pub scale: f32,
    /// Optional quantization bucket size (for example `Some(4.0)` or `Some(32.0)`).
    /// Sets [`SplitDragEffects::bucket_or_bound_crossed`] on bucket changes and exact bound hits.
    pub bucket_step: Option<f32>,
    /// Minimum delta required to emit [`SplitDragEffect::UpdateLive`] (default `f32::EPSILON`).
    /// Exact transitions onto `min` or `max` always emit.
    pub epsilon: f32,
    /// When `true`, [`SplitDragEvent::Press`] ignores multi-click presses (`clicks > 1`).
    pub ignore_multi_click: bool,
}

impl Default for SplitDragConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl SplitDragConfig {
    /// Default point-space configuration (`scale = 1.0`, `threshold = 0.0`, `Forward`).
    pub const fn new() -> Self {
        Self {
            direction: DragDirection::Forward,
            threshold: 0.0,
            scale: 1.0,
            bucket_step: None,
            epsilon: f32::EPSILON,
            ignore_multi_click: false,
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
        self.threshold = sanitize_nonneg(threshold);
        self
    }
    /// Sets [`Self::scale`]. Non-finite or `<= 0.0` values cause `Moved` to be ignored.
    pub const fn scale(mut self, scale: f32) -> Self {
        self.scale = scale;
        self
    }
    /// Sets [`Self::bucket_step`]; non-finite or `<= 0.0` values become `None`.
    pub fn bucket_step(mut self, step: Option<f32>) -> Self {
        self.bucket_step = sanitize_positive(step);
        self
    }
    /// Sets [`Self::epsilon`]; non-finite or negative values become `0.0`.
    pub fn epsilon(mut self, epsilon: f32) -> Self {
        self.epsilon = sanitize_nonneg(epsilon);
        self
    }
    /// Sets [`Self::ignore_multi_click`].
    pub const fn ignore_multi_click(mut self, ignore: bool) -> Self {
        self.ignore_multi_click = ignore;
        self
    }
}

/// Explicit state machine for a clamped 1-D splitter drag (`Copy`, zero heap allocation).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum SplitDragState {
    /// No pointer press is active on the divider.
    #[default]
    Idle,
    /// Pointer pressed on the divider; waiting for travel to satisfy [`SplitDragConfig::threshold`].
    Pressed {
        origin: f32,
        /// Value from which pointer travel is added (not pre-clamped so unclamped starting states
        /// track the pointer directly).
        base_value: f32,
        /// Original value captured on press, preserved across [`SplitDragEvent::Reanchor`].
        initial_value: f32,
        min: f32,
        max: f32,
    },
    /// Pointer travel crossed the drag threshold and is actively resizing the divider.
    Dragging {
        origin: f32,
        base_value: f32,
        /// Original value captured on press, preserved across [`SplitDragEvent::Reanchor`].
        initial_value: f32,
        /// Most recent live value emitted (or `initial_value` before any live change).
        current: f32,
        /// Baseline used to detect bucket and exact-bound crossings without sub-bucket drift.
        bucket_baseline: f32,
        min: f32,
        max: f32,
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
    /// Latest live value while `Dragging`, or `initial_value` while `Pressed`.
    pub const fn current_value(&self) -> Option<f32> {
        match *self {
            Self::Idle => None,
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
        let ((ta, a), (tb, b)) = (self.bit_tuple(), other.bit_tuple());
        ta == tb && a.map(f32::to_bits) == b.map(f32::to_bits)
    }
    fn bit_tuple(self) -> (u8, [f32; 7]) {
        match self {
            Self::Idle => (0, [0.0; 7]),
            Self::Pressed {
                origin,
                base_value,
                initial_value,
                min,
                max,
            } => (1, [origin, base_value, initial_value, min, max, 0.0, 0.0]),
            Self::Dragging {
                origin,
                base_value,
                initial_value,
                current,
                bucket_baseline,
                min,
                max,
            } => (
                2,
                [
                    origin,
                    base_value,
                    initial_value,
                    current,
                    bucket_baseline,
                    min,
                    max,
                ],
            ),
        }
    }
    /// Advances this state machine with `event` under `config`. Equivalent to [`step`].
    pub fn step(&mut self, event: SplitDragEvent, config: &SplitDragConfig) -> SplitDragEffects {
        step(self, event, config)
    }
}

/// Input events accepted by [`step`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SplitDragEvent {
    /// Pointer pressed the divider at `origin` with current `value` and bounds `[min, max]`.
    /// When `min > max`, bounds collapse to `(min, min)`. Non-finite inputs are ignored.
    Press {
        origin: f32,
        value: f32,
        min: f32,
        max: f32,
        clicks: u32,
    },
    /// Pointer moved to axis coordinate `position` (or travel since press when `origin == 0.0`).
    Moved { position: f32 },
    /// Replaces `origin`, `base_value`, and `[min, max]` mid-gesture (`Pressed` or `Dragging`)
    /// while preserving `initial_value` for cancel rollback. Non-finite inputs are ignored.
    Reanchor {
        origin: f32,
        base_value: f32,
        min: f32,
        max: f32,
    },
    /// Pointer released normally, ending any active gesture.
    Release,
    /// Gesture cancelled (`Escape`, focus loss, or preemption), restoring `initial_value`.
    Cancel,
    /// Resets directly to `value` (for example on double-press) and returns to [`SplitDragState::Idle`].
    Reset { value: f32 },
}

impl SplitDragEvent {
    /// Convenience constructor for a single-click [`Self::Press`] (`clicks: 1`).
    pub const fn press(origin: f32, value: f32, min: f32, max: f32) -> Self {
        Self::Press {
            origin,
            value,
            min,
            max,
            clicks: 1,
        }
    }
    /// Convenience constructor for [`Self::Press`] carrying an explicit `clicks` count.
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
    /// `true` on `Moved` when [`SplitDragConfig::bucket_step`] is active and the clamped value
    /// crossed a bucket boundary or landed on an exact `min` or `max` bound.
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
const _: () = assert!(size_of::<SplitDragState>() <= 32);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<SplitDragEffects>() <= 16);

/// Returns `true` for a primary/single click (`clicks <= 1`), ignoring double/triple-click presses.
pub const fn is_primary_click(clicks: u32) -> bool {
    clicks <= 1
}

/// Clamps finite `value` into `[min, max.max(min)]`, returning `None` if any input is non-finite.
pub fn clamp_value(value: f32, min: f32, max: f32) -> Option<f32> {
    let (lo, hi) = normalize_bounds(min, max)?;
    value.is_finite().then(|| value.clamp(lo, hi))
}

/// Inclusive ratio bounds `(min, max)` in `0.0..=1.0` keeping both panes at or above their minimum
/// point sizes within `available` points. Returns `(0.0, 1.0)` when `available` is non-finite or
/// `<= 0.0`, and collapses proportionally when `min_first + min_second >= available`.
pub fn ratio_bounds(available: f32, min_first: f32, min_second: f32) -> (f32, f32) {
    if !available.is_finite() || available <= 0.0 {
        return (0.0, 1.0);
    }
    let (min_f, min_s) = (sanitize_nonneg(min_first), sanitize_nonneg(min_second));
    let sum = min_f + min_s;
    if sum >= available {
        let mid = if !sum.is_finite() {
            (f64::from(min_f) / (f64::from(min_f) + f64::from(min_s))) as f32
        } else if sum > 0.0 {
            (min_f / sum).clamp(0.0, 1.0)
        } else {
            0.5
        };
        return (mid, mid);
    }
    let lo = (min_f / available).clamp(0.0, 1.0);
    (lo, (1.0 - min_s / available).clamp(lo, 1.0))
}

/// Clamps `ratio` into [`ratio_bounds`]`(available, min_first, min_second)` (`NaN`/inf -> `0.5`).
pub fn clamp_ratio(ratio: f32, available: f32, min_first: f32, min_second: f32) -> f32 {
    let r = if ratio.is_finite() {
        ratio.clamp(0.0, 1.0)
    } else {
        0.5
    };
    let (lo, hi) = ratio_bounds(available, min_first, min_second);
    r.clamp(lo, hi)
}

/// Pure transition function advancing `state` for `event` under `config`.
pub fn step(
    state: &mut SplitDragState,
    event: SplitDragEvent,
    config: &SplitDragConfig,
) -> SplitDragEffects {
    use SplitDragEvent as Ev;
    use SplitDragState as St;
    match event {
        Ev::Press {
            origin,
            value,
            min,
            max,
            clicks,
        } => {
            let skip = config.ignore_multi_click && !is_primary_click(clicks);
            let Some((min, max)) = (!skip && origin.is_finite() && value.is_finite())
                .then(|| normalize_bounds(min, max))
                .flatten()
            else {
                return SplitDragEffects::EMPTY;
            };
            *state = St::Pressed {
                origin,
                base_value: value,
                initial_value: value,
                min,
                max,
            };
            SplitDragEffects::EMPTY
        }
        Ev::Reanchor {
            origin,
            base_value,
            min,
            max,
        } => {
            let Some((min, max)) = (origin.is_finite() && base_value.is_finite())
                .then(|| normalize_bounds(min, max))
                .flatten()
            else {
                return SplitDragEffects::EMPTY;
            };
            match state {
                St::Idle => {}
                St::Pressed {
                    origin: o,
                    base_value: b,
                    min: lo,
                    max: hi,
                    ..
                }
                | St::Dragging {
                    origin: o,
                    base_value: b,
                    min: lo,
                    max: hi,
                    ..
                } => {
                    (*o, *b, *lo, *hi) = (origin, base_value, min, max);
                }
            }
            SplitDragEffects::EMPTY
        }
        Ev::Moved { position } => apply_move(state, position, config),
        Ev::Release => finish_drag(state, false, config.epsilon),
        Ev::Cancel => finish_drag(state, true, config.epsilon),
        Ev::Reset { value } if value.is_finite() => {
            *state = St::Idle;
            SplitDragEffects::only(SplitDragEffect::Reset { value })
        }
        Ev::Reset { .. } => SplitDragEffects::EMPTY,
    }
}

fn finish_drag(state: &mut SplitDragState, cancelled: bool, epsilon: f32) -> SplitDragEffects {
    use SplitDragState as St;
    let (init, cur, changed) = match *state {
        St::Idle => return SplitDragEffects::EMPTY,
        St::Pressed {
            initial_value: i, ..
        } => (i, i, false),
        St::Dragging {
            initial_value: i,
            current: c,
            min,
            max,
            ..
        } => (i, c, differs_from_initial(c, i, min, max, epsilon)),
    };
    *state = St::Idle;
    let effect = if cancelled {
        SplitDragEffect::Cancel {
            restore: init,
            changed,
        }
    } else {
        SplitDragEffect::Commit {
            value: cur,
            changed,
        }
    };
    SplitDragEffects::only(effect)
}

fn apply_move(
    state: &mut SplitDragState,
    position: f32,
    config: &SplitDragConfig,
) -> SplitDragEffects {
    use SplitDragState as St;
    if !position.is_finite() || !config.scale.is_finite() || config.scale <= 0.0 {
        return SplitDragEffects::EMPTY;
    }
    let (o, b, init, prev_c, prev_k, min, max, from_pressed) = match *state {
        St::Idle => return SplitDragEffects::EMPTY,
        St::Pressed {
            origin: o,
            base_value: b,
            initial_value: i,
            min,
            max,
        } => (o, b, i, i, i, min, max, true),
        St::Dragging {
            origin: o,
            base_value: b,
            initial_value: i,
            current: c,
            bucket_baseline: k,
            min,
            max,
        } => (o, b, i, c, k, min, max, false),
    };
    let travel = position - o;
    if !travel.is_finite() || (from_pressed && !crosses_threshold(travel, config.threshold)) {
        return SplitDragEffects::EMPTY;
    }
    let raw_next = b + config.direction.apply(travel) / config.scale;
    if !raw_next.is_finite() {
        return SplitDragEffects::EMPTY;
    }
    let next = raw_next.clamp(min, max);
    let crossed = crossed_bucket(next, prev_k, min, max, config.bucket_step, config.epsilon);
    let emit_live = value_changed(next, prev_c, config.epsilon)
        || landed_on_bound(next, prev_c, min, max)
        || (crossed && next != prev_c);
    *state = St::Dragging {
        origin: o,
        base_value: b,
        initial_value: init,
        current: if emit_live { next } else { prev_c },
        bucket_baseline: if crossed { next } else { prev_k },
        min,
        max,
    };
    SplitDragEffects {
        effect: emit_live.then_some(SplitDragEffect::UpdateLive(next)),
        became_dragging: from_pressed,
        bucket_or_bound_crossed: crossed,
    }
}

/// Axis along which keyboard arrow keys resize a focused divider.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SplitKeyAxis {
    /// `Key::Left` and `Key::Right`.
    #[default]
    Horizontal,
    /// `Key::Up` and `Key::Down`.
    Vertical,
}

/// Parameters for [`step_key`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SplitKeyConfig {
    /// Which arrow pair moves the divider.
    pub axis: SplitKeyAxis,
    /// Sign mapping for positive arrow motion (`Right` or `Down`).
    pub direction: DragDirection,
    /// Step size for plain (unshifted) arrows, or `None` to leave plain arrows unhandled.
    pub fine: Option<f32>,
    /// Step size for `Shift+Arrow`, or `None` to leave shifted arrows unhandled.
    pub coarse: Option<f32>,
    /// Inclusive minimum bound.
    pub min: f32,
    /// Inclusive maximum bound (`max >= min` after normalization).
    pub max: f32,
    /// Target for unshifted `Key::Home` (`Some(default)` for shell panes, `Some(min)` for ratios).
    pub home: Option<f32>,
    /// Target for unshifted `Key::End`, or `None` to leave `End` unhandled.
    pub end: Option<f32>,
    /// Minimum difference used for [`SplitKeyOutcome::Set::changed`] (default `f32::EPSILON`).
    pub epsilon: f32,
}

impl SplitKeyConfig {
    /// Creates a config accepting plain (`fine`) and shifted (`coarse`) arrow keys.
    pub fn new(
        axis: SplitKeyAxis,
        direction: DragDirection,
        fine: f32,
        coarse: f32,
        min: f32,
        max: f32,
    ) -> Self {
        Self {
            axis,
            direction,
            fine: sanitize_positive(Some(fine)),
            coarse: sanitize_positive(Some(coarse)),
            min,
            max,
            home: None,
            end: None,
            epsilon: f32::EPSILON,
        }
    }
    /// Shorthand for [`Self::new`] with [`SplitKeyAxis::Horizontal`].
    pub fn horizontal(dir: DragDirection, fine: f32, coarse: f32, min: f32, max: f32) -> Self {
        Self::new(SplitKeyAxis::Horizontal, dir, fine, coarse, min, max)
    }
    /// Shorthand for [`Self::new`] with [`SplitKeyAxis::Vertical`].
    pub fn vertical(dir: DragDirection, fine: f32, coarse: f32, min: f32, max: f32) -> Self {
        Self::new(SplitKeyAxis::Vertical, dir, fine, coarse, min, max)
    }
    /// Creates a config accepting only `Shift+Arrow` (plain arrows, `Home`, and `End` unhandled).
    pub fn shift_only(
        axis: SplitKeyAxis,
        dir: DragDirection,
        coarse: f32,
        min: f32,
        max: f32,
    ) -> Self {
        Self {
            fine: None,
            ..Self::new(axis, dir, 0.0, coarse, min, max)
        }
    }
    /// Sets the target value jumped to on unshifted `Key::Home`.
    pub const fn home(mut self, value: f32) -> Self {
        self.home = Some(value);
        self
    }
    /// Sets the target value jumped to on unshifted `Key::End`.
    pub const fn end(mut self, value: f32) -> Self {
        self.end = Some(value);
        self
    }
    /// Sets [`Self::epsilon`]; non-finite or negative values become `0.0`.
    pub fn epsilon(mut self, epsilon: f32) -> Self {
        self.epsilon = sanitize_nonneg(epsilon);
        self
    }
}

/// Result returned by [`step_key`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SplitKeyOutcome {
    /// The key event is not handled by this divider.
    Unhandled,
    /// The key event was handled and produced a clamped value.
    Set { value: f32, changed: bool },
}

/// Evaluates axis arrow keys (`fine` / `Shift` `coarse`), `Home`, and `End` for a focused divider.
/// Returns [`SplitKeyOutcome::Unhandled`] when `cmd`, `ctrl`, `alt`, or `logo` modifiers are held.
pub fn step_key(current: f32, ev: &KeyEvent, config: &SplitKeyConfig) -> SplitKeyOutcome {
    if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo {
        return SplitKeyOutcome::Unhandled;
    }
    let Some((lo, hi)) = normalize_bounds(config.min, config.max) else {
        return SplitKeyOutcome::Unhandled;
    };
    let next = if let Some(arrow) = arrow_sign(config.axis, &ev.key) {
        let step_opt = if ev.mods.shift {
            config.coarse
        } else {
            config.fine
        };
        let Some(amount) = sanitize_positive(step_opt).filter(|_| current.is_finite()) else {
            return SplitKeyOutcome::Unhandled;
        };
        let raw = current + config.direction.apply(arrow * amount);
        if !raw.is_finite() {
            return SplitKeyOutcome::Unhandled;
        }
        raw.clamp(lo, hi)
    } else if !ev.mods.shift {
        let target = match &ev.key {
            Key::Home => config.home,
            Key::End => config.end,
            _ => None,
        };
        let Some(t) = target.filter(|v| v.is_finite()) else {
            return SplitKeyOutcome::Unhandled;
        };
        t.clamp(lo, hi)
    } else {
        return SplitKeyOutcome::Unhandled;
    };
    let changed = !current.is_finite()
        || value_changed(next, current, config.epsilon)
        || landed_on_bound(next, current, lo, hi);
    SplitKeyOutcome::Set {
        value: next,
        changed,
    }
}

fn arrow_sign(axis: SplitKeyAxis, key: &Key) -> Option<f32> {
    match (axis, key) {
        (SplitKeyAxis::Horizontal, Key::Right) | (SplitKeyAxis::Vertical, Key::Down) => Some(1.0),
        (SplitKeyAxis::Horizontal, Key::Left) | (SplitKeyAxis::Vertical, Key::Up) => Some(-1.0),
        _ => None,
    }
}

fn normalize_bounds(min: f32, max: f32) -> Option<(f32, f32)> {
    (min.is_finite() && max.is_finite()).then(|| (min, max.max(min)))
}

fn sanitize_nonneg(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

fn sanitize_positive(v: Option<f32>) -> Option<f32> {
    v.filter(|x| x.is_finite() && *x > 0.0)
}

fn crosses_threshold(raw_travel: f32, threshold: f32) -> bool {
    let t = sanitize_nonneg(threshold);
    let dist = raw_travel.abs();
    if t == 0.0 { dist > 0.0 } else { dist >= t }
}

fn value_changed(next: f32, prev: f32, epsilon: f32) -> bool {
    let eps = sanitize_nonneg(epsilon);
    if eps == 0.0 {
        next != prev
    } else {
        (next - prev).abs() > eps
    }
}

fn landed_on_bound(next: f32, prev: f32, min: f32, max: f32) -> bool {
    (next == min && prev != min) || (next == max && prev != max)
}

fn differs_from_initial(current: f32, initial: f32, min: f32, max: f32, epsilon: f32) -> bool {
    value_changed(current, initial, epsilon)
        || (current != initial && (current == min || current == max))
}

fn crossed_bucket(
    next: f32,
    baseline: f32,
    min: f32,
    max: f32,
    bucket_step: Option<f32>,
    epsilon: f32,
) -> bool {
    let Some(step) = sanitize_positive(bucket_step) else {
        return false;
    };
    if landed_on_bound(next, baseline, min, max) {
        return true;
    }
    if !value_changed(next, baseline, epsilon) {
        return false;
    }
    let (a, b) = (next / step, baseline / step);
    a.is_finite() && b.is_finite() && a.floor() != b.floor()
}
