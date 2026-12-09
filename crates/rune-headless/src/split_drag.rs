//! Explicit, zero-allocation state machine for clamped 1-D splitter and resize-handle drags.
//!
//! Supports point-sized panes (`scale = 1.0`) and normalized ratio splits (`scale = available`
//! with [`ratio_bounds`] / [`clamp_ratio`]).

use rune::{Key, KeyEvent};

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
        Self::Press {
            origin,
            value,
            min,
            max,
            clicks: 1,
        }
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

/// Clamps finite `value` into `[min, max.max(min)]` (`max` may be `+inf`).
pub fn clamp_value(value: f32, min: f32, max: f32) -> Option<f32> {
    let (lo, hi) = normalize_bounds(min, max)?;
    value.is_finite().then(|| value.clamp(lo, hi))
}

/// Inclusive ratio bounds `(min, max)` in `0.0..=1.0` for `available` points and per-side minima.
pub fn ratio_bounds(available: f32, min_first: f32, min_second: f32) -> (f32, f32) {
    if !available.is_finite() || available <= 0.0 {
        return (0.0, 1.0);
    }
    let (mf, ms) = (nonneg(min_first), nonneg(min_second));
    let sum = mf + ms;
    if sum >= available {
        let mid = if !sum.is_finite() {
            (f64::from(mf) / (f64::from(mf) + f64::from(ms))) as f32
        } else if sum > 0.0 {
            (mf / sum).clamp(0.0, 1.0)
        } else {
            0.5
        };
        return (mid, mid);
    }
    let lo = (mf / available).clamp(0.0, 1.0);
    (lo, (1.0 - ms / available).clamp(lo, 1.0))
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
            origin: o,
            value: v,
            min,
            max,
            clicks,
        } => {
            let ok = !(config.ignore_multi_click && !is_primary_click(clicks))
                && o.is_finite()
                && v.is_finite();
            let Some((min, max)) = ok.then(|| normalize_bounds(min, max)).flatten() else {
                return SplitDragEffects::EMPTY;
            };
            *state = St::Pressed {
                origin: o,
                base_value: v,
                initial_value: v,
                min,
                max,
                reanchored: false,
            };
            SplitDragEffects::EMPTY
        }
        Ev::Reanchor {
            origin,
            base_value,
            min,
            max,
        } => {
            let ok = origin.is_finite() && base_value.is_finite();
            let Some((min, max)) = ok.then(|| normalize_bounds(min, max)).flatten() else {
                return SplitDragEffects::EMPTY;
            };
            match state {
                St::Idle => {}
                St::Pressed {
                    origin: o,
                    base_value: b,
                    min: l,
                    max: h,
                    reanchored: r,
                    ..
                } => {
                    (*o, *b, *l, *h, *r) = (origin, base_value, min, max, true);
                }
                St::Dragging {
                    origin: o,
                    base_value: b,
                    min: l,
                    max: h,
                    anchor: a,
                    ..
                } => {
                    (*o, *b, *l, *h, *a) =
                        (origin, base_value, min, max, DragAnchor::ReanchoredPending);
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

fn finish_drag(st: &mut SplitDragState, cancel: bool, eps: f32) -> SplitDragEffects {
    let (Some(i), Some(c), Some((lo, hi))) = (st.initial_value(), st.current_value(), st.bounds())
    else {
        return SplitDragEffects::EMPTY;
    };
    let changed = match *st {
        SplitDragState::Idle => false,
        SplitDragState::Pressed { reanchored, .. } => reanchored,
        SplitDragState::Dragging {
            bucket_baseline: k,
            anchor,
            ..
        } => {
            anchor != DragAnchor::Initial
                || k != i
                || value_changed(c, i, eps)
                || (c != i && (c == lo || c == hi || i <= lo || i >= hi))
        }
    };
    *st = SplitDragState::Idle;
    SplitDragEffects::only(if cancel {
        SplitDragEffect::Cancel {
            restore: i,
            changed,
        }
    } else {
        SplitDragEffect::Commit { value: c, changed }
    })
}

fn apply_move(st: &mut SplitDragState, p: f32, cfg: &SplitDragConfig) -> SplitDragEffects {
    if !p.is_finite() || !cfg.scale.is_finite() || cfg.scale <= 0.0 {
        return SplitDragEffects::EMPTY;
    }
    let (o, b, init, pc, pk, min, max, from_pressed, was_re) = match *st {
        SplitDragState::Idle => return SplitDragEffects::EMPTY,
        SplitDragState::Pressed {
            origin: o,
            base_value: b,
            initial_value: i,
            min,
            max,
            reanchored,
        } => (o, b, i, i, i, min, max, true, reanchored),
        SplitDragState::Dragging {
            origin: o,
            base_value: b,
            initial_value: i,
            current: c,
            bucket_baseline: k,
            min,
            max,
            anchor,
        } => (
            o,
            b,
            i,
            c,
            k,
            min,
            max,
            false,
            anchor != DragAnchor::Initial,
        ),
    };
    let travel = p - o;
    let thresh = nonneg(cfg.threshold);
    let over = if thresh == 0.0 {
        travel.abs() > 0.0
    } else {
        travel.abs() >= thresh
    };
    if !travel.is_finite() || (from_pressed && !over) {
        return SplitDragEffects::EMPTY;
    }
    let raw = b + cfg.direction.apply(travel) / cfg.scale;
    if !raw.is_finite() {
        return SplitDragEffects::EMPTY;
    }
    let next = raw.clamp(min, max);
    let crossed = crossed_bucket(next, pk, min, max, cfg.bucket_step, cfg.epsilon);
    let emit = value_changed(next, pc, cfg.epsilon)
        || hit_bound(next, pc, min, max)
        || pc < min
        || pc > max
        || (crossed && next != pc);
    let anchor = if was_re {
        DragAnchor::Reanchored
    } else {
        DragAnchor::Initial
    };
    *st = SplitDragState::Dragging {
        origin: o,
        base_value: b,
        initial_value: init,
        current: if emit { next } else { pc },
        bucket_baseline: if crossed { next } else { pk },
        min,
        max,
        anchor,
    };
    SplitDragEffects {
        effect: emit.then_some(SplitDragEffect::UpdateLive(next)),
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
    /// Plain arrow step size, or `None` to leave plain arrows unhandled.
    pub fine: Option<f32>,
    /// `Shift+Arrow` step size, or `None` to leave shifted arrows unhandled.
    pub coarse: Option<f32>,
    /// Inclusive minimum bound (must be finite).
    pub min: f32,
    /// Inclusive maximum bound (`max >= min`; may be `f32::INFINITY`).
    pub max: f32,
    /// Target for unshifted `Key::Home`, or `None` to leave unhandled.
    pub home: Option<f32>,
    /// Target for unshifted `Key::End`, or `None` to leave unhandled.
    pub end: Option<f32>,
    /// Minimum delta used for [`SplitKeyOutcome::Set::changed`] (default `f32::EPSILON`).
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
            fine: pos(Some(fine)),
            coarse: pos(Some(coarse)),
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
        self.epsilon = nonneg(epsilon);
        self
    }
}

/// Result returned by [`step_key`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SplitKeyOutcome {
    /// The key event is not handled by this divider.
    Unhandled,
    /// The key event was handled and produced a clamped finite value.
    Set { value: f32, changed: bool },
}

/// Evaluates axis arrow keys (`fine` / `Shift` `coarse`), `Home`, and `End` for a focused divider.
/// Returns [`SplitKeyOutcome::Unhandled`] when `cmd`, `ctrl`, `alt`, or `logo` modifiers are held.
/// When `max` and `end` are `f32::INFINITY`, `Key::End` clamps finite `current` without emitting `inf`.
pub fn step_key(current: f32, ev: &KeyEvent, cfg: &SplitKeyConfig) -> SplitKeyOutcome {
    if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo {
        return SplitKeyOutcome::Unhandled;
    }
    let Some((lo, hi)) = normalize_bounds(cfg.min, cfg.max) else {
        return SplitKeyOutcome::Unhandled;
    };
    let arrow = match (cfg.axis, &ev.key) {
        (SplitKeyAxis::Horizontal, Key::Right) | (SplitKeyAxis::Vertical, Key::Down) => Some(1.0),
        (SplitKeyAxis::Horizontal, Key::Left) | (SplitKeyAxis::Vertical, Key::Up) => Some(-1.0),
        _ => None,
    };
    let next = if let Some(dir) = arrow {
        let amt = pos(if ev.mods.shift { cfg.coarse } else { cfg.fine });
        let Some(amt) = amt.filter(|_| current.is_finite()) else {
            return SplitKeyOutcome::Unhandled;
        };
        let raw = current + cfg.direction.apply(dir * amt);
        if !raw.is_finite() {
            return SplitKeyOutcome::Unhandled;
        }
        raw.clamp(lo, hi)
    } else if !ev.mods.shift {
        match (&ev.key, cfg.home, cfg.end) {
            (Key::Home, Some(t), _) | (Key::End, _, Some(t)) if t.is_finite() => t.clamp(lo, hi),
            (Key::End, _, Some(t)) if t == f32::INFINITY && hi.is_finite() => hi,
            (Key::End, _, Some(t)) if t == f32::INFINITY && current.is_finite() => {
                current.clamp(lo, hi)
            }
            _ => return SplitKeyOutcome::Unhandled,
        }
    } else {
        return SplitKeyOutcome::Unhandled;
    };
    let changed = !current.is_finite()
        || value_changed(next, current, cfg.epsilon)
        || hit_bound(next, current, lo, hi);
    SplitKeyOutcome::Set {
        value: next,
        changed,
    }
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
fn crossed_bucket(next: f32, base: f32, min: f32, max: f32, step: Option<f32>, eps: f32) -> bool {
    let Some(s) = pos(step) else { return false };
    if hit_bound(next, base, min, max) {
        return true;
    }
    if !value_changed(next, base, eps) {
        return false;
    }
    let (a, b) = (next / s, base / s);
    a.is_finite() && b.is_finite() && a.floor() != b.floor()
}
