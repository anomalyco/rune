//! Keyboard resizing for a focused divider: axis arrows, `Shift` coarse steps, `Home`, and `End`.

use rune::{Key, KeyEvent};

use super::{DragDirection, hit_bound, nonneg, normalize_bounds, pos, value_changed};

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
