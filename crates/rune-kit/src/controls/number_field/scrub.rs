//! Explicit state machine for pointer scrubbing on [`super::NumberField`].
//!
//! Pressing a scrub target enters [`ScrubState::Pending`] so clicks within the
//! [`SCRUB_DEAD_ZONE`] focus the inner editor instead of scrubbing. Once horizontal travel
//! exceeds the dead zone, the machine enters [`ScrubState::Active`], integrates incremental
//! pointer deltas so mid-drag Shift (`10×`) and Alt (`0.1×`) modifier changes never jump, and
//! tracks the drag with [`Grip`] so lost releases end cleanly with [`ScrubPhase::Ended`].

use rune::machine::Effects;

use super::spec::{Spec, decimal_places, round_to_decimals, step_precision};
use crate::grip::Grip;

/// Default horizontal pointer travel in window points required for one `step` while scrubbing.
pub(super) const DEFAULT_SCRUB_RATE: f32 = 4.0;

/// Click-versus-drag dead zone in window points.
pub(super) const SCRUB_DEAD_ZONE: f32 = 3.0;

/// Lifecycle phase reported by [`super::NumberField::on_scrub`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ScrubPhase {
    /// Scrubbing started after horizontal travel crossed the click dead zone.
    Began,
    /// The scrubbed value changed during an active drag.
    Changed,
    /// Scrubbing finished cleanly on pointer release or a lost release.
    Ended,
    /// Scrubbing was cancelled with Escape and the starting value was restored.
    Cancelled,
}

/// Explicit state of a [`super::NumberField`]'s scrub gesture.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) enum ScrubState {
    #[default]
    Idle,
    Pending {
        press: [f32; 2],
        grip: Grip<()>,
    },
    Active {
        last_x: f32,
        start_numeric: f64,
        restore_value: Option<f64>,
        restore_text: String,
        raw: f64,
        current: f64,
        precision: u8,
        grip: Grip<()>,
    },
}

/// Numeric constraints and live field snapshot passed into [`step`].
#[derive(Clone, Copy, Debug)]
pub(super) struct ScrubContext<'a> {
    pub spec: Spec,
    pub rate: f32,
    pub current_value: Option<f64>,
    pub current_text: &'a str,
}

/// Input events fed into [`step`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum ScrubEvent {
    /// Primary press went down on a scrub target at `point` (window points).
    Down { point: [f32; 2] },
    /// Drag moved to `point` (window points) with current Shift / Alt modifier state.
    Move { point: [f32; 2], shift: bool, alt: bool },
    /// Drag released or cancelled at `point` (window points).
    Up { point: [f32; 2], cancelled: bool, escaped: bool },
    /// Passive pointer motion observed over the field (`Grip` lost-release check).
    PointerMoved { point: [f32; 2] },
}

/// Side effects returned by [`step`] for the caller to apply.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum ScrubEffect {
    /// Scrubbing crossed the dead zone; emit `ScrubPhase::Began(start_numeric)`.
    Began(f64),
    /// Apply `value` to the field and emit `ScrubPhase::Changed` (or fallback `on_change`).
    Changed(f64),
    /// Finish scrubbing and emit `ScrubPhase::Ended` (or fallback `on_commit`).
    Ended(f64),
    /// Restore the pre-scrub state and emit `ScrubPhase::Cancelled` (or fallback `on_change` when
    /// the value reverted).
    Cancelled {
        start_numeric: f64,
        restore_value: Option<f64>,
        restore_text: String,
        changed: bool,
    },
    /// Press released within the dead zone without scrubbing: focus the inner editor.
    FocusInput,
}

pub(super) fn normalize_scrub_rate(rate: f32) -> f32 {
    if rate.is_finite() && rate > 0.0 { rate } else { DEFAULT_SCRUB_RATE }
}

fn modifier_scale(shift: bool, alt: bool) -> f64 {
    match (shift, alt) {
        (true, false) => 10.0,
        (false, true) => 0.1,
        _ => 1.0,
    }
}

/// Advances [`ScrubState`] on `event` and returns the ordered [`ScrubEffect`]s to perform.
pub(super) fn step(state: &mut ScrubState, event: ScrubEvent, ctx: ScrubContext<'_>) -> Effects<ScrubEffect> {
    let rate = normalize_scrub_rate(ctx.rate);
    match event {
        ScrubEvent::Down { point } => {
            let mut effects = Effects::none();
            if let ScrubState::Active { current, .. } = std::mem::take(state) {
                effects.push(ScrubEffect::Ended(current));
            }
            let mut grip = Grip::Idle;
            let _ = grip.press((), Some(point));
            *state = ScrubState::Pending { press: point, grip };
            effects
        }
        ScrubEvent::Move { point, shift, alt } => match state {
            ScrubState::Idle => Effects::none(),
            ScrubState::Pending { press, grip } => {
                let _ = grip.moved(point);
                let dx = point[0] - press[0];
                if !dx.is_finite() || dx.abs() <= SCRUB_DEAD_ZONE {
                    return Effects::none();
                }
                let start_numeric = ctx
                    .spec
                    .effective_number_raw(ctx.current_text, ctx.current_value)
                    .unwrap_or_else(|| ctx.spec.clamp(0.0));
                let restore_value = ctx.current_value;
                let restore_text = ctx.current_text.to_owned();
                let scale = modifier_scale(shift, alt);
                let eff_step = ctx.spec.step * scale;
                let precision = ctx
                    .spec
                    .decimals
                    .unwrap_or_else(|| step_precision(ctx.spec.step, start_numeric).max(decimal_places(eff_step)));
                let delta_steps = f64::from(dx) / f64::from(rate);
                let candidate = start_numeric + delta_steps * eff_step;
                let raw = if candidate.is_finite() { ctx.spec.clamp(candidate) } else { ctx.spec.clamp(start_numeric) };
                let next = ctx.spec.clamp(round_to_decimals(raw, precision));
                let grip = *grip;
                *state = ScrubState::Active {
                    last_x: point[0],
                    start_numeric,
                    restore_value,
                    restore_text,
                    raw,
                    current: next,
                    precision,
                    grip,
                };
                if next != start_numeric {
                    Effects::two(ScrubEffect::Began(start_numeric), ScrubEffect::Changed(next))
                } else {
                    Effects::one(ScrubEffect::Began(start_numeric))
                }
            }
            ScrubState::Active { last_x, raw, current, precision, grip, .. } => {
                let _ = grip.moved(point);
                let dx = point[0] - *last_x;
                *last_x = point[0];
                if dx == 0.0 || !dx.is_finite() {
                    return Effects::none();
                }
                let scale = modifier_scale(shift, alt);
                let eff_step = ctx.spec.step * scale;
                *precision = ctx.spec.decimals.unwrap_or_else(|| (*precision).max(decimal_places(eff_step)));
                let delta_steps = f64::from(dx) / f64::from(rate);
                let candidate = *raw + delta_steps * eff_step;
                if candidate.is_finite() {
                    *raw = ctx.spec.clamp(candidate);
                }
                let next = ctx.spec.clamp(round_to_decimals(*raw, *precision));
                if next != *current {
                    *current = next;
                    Effects::one(ScrubEffect::Changed(next))
                } else {
                    Effects::none()
                }
            }
        },
        ScrubEvent::Up { point, cancelled, escaped } => match std::mem::take(state) {
            ScrubState::Idle => Effects::none(),
            ScrubState::Pending { press, .. } => {
                if !cancelled && (point[0] - press[0]).hypot(point[1] - press[1]) <= SCRUB_DEAD_ZONE {
                    Effects::one(ScrubEffect::FocusInput)
                } else {
                    Effects::none()
                }
            }
            ScrubState::Active { start_numeric, restore_value, restore_text, current, .. } => {
                if escaped {
                    let changed = restore_value != Some(current);
                    Effects::one(ScrubEffect::Cancelled { start_numeric, restore_value, restore_text, changed })
                } else {
                    Effects::one(ScrubEffect::Ended(current))
                }
            }
        },
        ScrubEvent::PointerMoved { point } => match state {
            ScrubState::Idle => Effects::none(),
            ScrubState::Pending { grip, .. } => {
                if grip.pointer(point).is_some() {
                    *state = ScrubState::Idle;
                }
                Effects::none()
            }
            ScrubState::Active { current, grip, .. } => {
                if grip.pointer(point).is_some() {
                    let final_value = *current;
                    *state = ScrubState::Idle;
                    Effects::one(ScrubEffect::Ended(final_value))
                } else {
                    Effects::none()
                }
            }
        },
    }
}

#[cfg(test)]
#[path = "scrub_tests.rs"]
mod tests;