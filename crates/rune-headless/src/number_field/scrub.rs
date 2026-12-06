//! Explicit state machine for sideways pointer scrubbing on [`super::NumberField`].
//!
//! Pressing a scrub target enters [`ScrubState::Pending`] so clicks within [`SCRUB_DEAD_ZONE`]
//! focus the inner editor instead of scrubbing. Once horizontal travel exceeds the dead zone, the
//! machine enters [`ScrubState::Active`], integrates incremental pointer deltas so mid-drag Shift
//! (`10×`) and Alt (`0.1×`) modifier changes never jump, and tracks the drag with [`Grip`] so lost
//! releases end cleanly with [`ScrubPhase::Ended`].

use rune::machine::Effects;

use super::spec::{NumberFieldSpec, decimal_places, round_to_decimals, step_precision};
use crate::grip::Grip;

/// Default horizontal pointer travel in window points required for one `step` while scrubbing.
pub const DEFAULT_SCRUB_RATE: f32 = 4.0;

/// Click-versus-drag dead zone in window points.
pub const SCRUB_DEAD_ZONE: f32 = 3.0;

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
pub enum ScrubState {
    /// No scrub press is active.
    #[default]
    Idle,
    /// Pointer is pressed inside the dead zone waiting for click release or horizontal drag.
    Pending {
        /// Window-space point where the press started.
        press: [f32; 2],
        /// Lost-release detector for the press.
        grip: Grip<()>,
    },
    /// Active sideways scrub integrating incremental pointer deltas.
    Active {
        /// Last observed window-space `x` coordinate.
        last_x: f32,
        /// Numeric value when scrubbing began.
        start_numeric: f64,
        /// Accepted value to restore on Escape cancellation.
        restore_value: Option<f64>,
        /// Editor text to restore on Escape cancellation.
        restore_text: String,
        /// Clamped unrounded accumulator.
        raw: f64,
        /// Last emitted rounded value.
        current: f64,
        /// Decimal precision preserved for the active drag.
        precision: u8,
        /// Lost-release detector for the active drag.
        grip: Grip<()>,
    },
}

/// Numeric constraints and live field snapshot passed into [`step`] / [`ScrubState::step`].
#[derive(Clone, Copy, Debug)]
pub struct ScrubContext<'a> {
    /// Normalized numeric field constraints.
    pub spec: NumberFieldSpec,
    /// Horizontal window points per single `step`.
    pub rate: f32,
    /// Last accepted typed value.
    pub current_value: Option<f64>,
    /// Live text currently displayed in the editor.
    pub current_text: &'a str,
}

/// Input events fed into [`step`] / [`ScrubState::step`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScrubEvent {
    /// Primary press went down on a scrub target at `point` (window points).
    Down { point: [f32; 2] },
    /// Drag moved to `point` (window points) with current Shift / Alt modifier state.
    Move { point: [f32; 2], shift: bool, alt: bool },
    /// Drag released or cancelled at `point` (window points).
    Up { point: [f32; 2], cancelled: bool, escaped: bool },
    /// Passive pointer motion observed over the field (`Grip` lost-release check).
    PointerMoved { point: [f32; 2] },
}

/// Side effects returned by [`step`] / [`ScrubState::step`] for the caller to apply.
#[derive(Clone, Debug, PartialEq)]
pub enum ScrubEffect {
    /// Scrubbing crossed the dead zone; emit `ScrubPhase::Began(start_numeric)`.
    Began(f64),
    /// Apply `value` to the field and emit `ScrubPhase::Changed` (or fallback `on_change`).
    Changed(f64),
    /// Finish scrubbing and emit `ScrubPhase::Ended` (or fallback `on_commit`).
    Ended(f64),
    /// Restore the pre-scrub state and emit `ScrubPhase::Cancelled` (or fallback `on_change` when
    /// the value reverted).
    Cancelled {
        /// Numeric value when scrubbing started.
        start_numeric: f64,
        /// Pre-scrub accepted `Option<f64>` value to restore.
        restore_value: Option<f64>,
        /// Pre-scrub editor text to restore.
        restore_text: String,
        /// Whether the restored value differs from the last scrubbed value.
        changed: bool,
    },
    /// Press released within the dead zone without scrubbing: focus the inner editor.
    FocusInput,
}

/// Sanitizes `rate`, falling back to [`DEFAULT_SCRUB_RATE`] for non-positive or non-finite values.
pub fn normalize_scrub_rate(rate: f32) -> f32 {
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
pub fn step(
    state: &mut ScrubState,
    event: ScrubEvent,
    ctx: ScrubContext<'_>,
) -> Effects<ScrubEffect> {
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
                let precision = ctx.spec.decimals.unwrap_or_else(|| {
                    step_precision(ctx.spec.step, start_numeric).max(decimal_places(eff_step))
                });
                let delta_steps = f64::from(dx) / f64::from(rate);
                let candidate = start_numeric + delta_steps * eff_step;
                let raw = if candidate.is_finite() {
                    ctx.spec.clamp(candidate)
                } else {
                    ctx.spec.clamp(start_numeric)
                };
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
                *precision =
                    ctx.spec.decimals.unwrap_or_else(|| (*precision).max(decimal_places(eff_step)));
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
                if !cancelled
                    && (point[0] - press[0]).hypot(point[1] - press[1]) <= SCRUB_DEAD_ZONE
                {
                    Effects::one(ScrubEffect::FocusInput)
                } else {
                    Effects::none()
                }
            }
            ScrubState::Active { start_numeric, restore_value, restore_text, current, .. } => {
                if escaped {
                    let changed = restore_value != Some(current);
                    Effects::one(ScrubEffect::Cancelled {
                        start_numeric,
                        restore_value,
                        restore_text,
                        changed,
                    })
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

impl ScrubState {
    /// Advances this scrub state machine on `event`.
    pub fn step(&mut self, event: ScrubEvent, ctx: ScrubContext<'_>) -> Effects<ScrubEffect> {
        step(self, event, ctx)
    }
}

/// Explicit state of a codec-backed discrete pointer-scrub gesture on [`super::NumberField`].
///
/// Accumulates signed fractional pointer travel into whole integer step counts passed to
/// [`super::NumberFieldCodec::step`]: `Alt` slows pointer travel (`10×` points per step), `Shift`
/// multiplies emitted step counts (`10×`), and clamping at a bound resets the remainder so
/// reversing direction never hits a dead zone.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum CodecScrubState {
    /// No scrub press is active.
    #[default]
    Idle,
    /// Pointer is pressed inside the dead zone waiting for click release or horizontal drag.
    Pending {
        /// Window-space point where the press started.
        press: [f32; 2],
        /// Lost-release detector for the press.
        grip: Grip<()>,
    },
    /// Active sideways scrub accumulating weighted horizontal travel into discrete steps.
    Active {
        /// Last observed window-space `x` coordinate.
        last_x: f32,
        /// Captured pre-scrub authoritative committed text restored verbatim on Escape cancel.
        restore_committed: Option<String>,
        /// Captured pre-scrub lossy `f64` projection restored on Escape cancel.
        restore_value: Option<f64>,
        /// Signed fractional travel stored in tenths of a window point (`threshold = rate * 10`)
        /// so `Alt` (`1×` per pt) and normal (`10×` per pt) accumulate without binary `0.1` drift.
        remainder_tenths: f64,
        /// Last emitted canonical text.
        current: Option<String>,
        /// Lost-release detector for the active drag.
        grip: Grip<()>,
    },
}

/// Codec and live field snapshot passed into [`step_codec`] / [`CodecScrubState::step`].
#[derive(Clone, Copy)]
pub struct CodecScrubContext<'a> {
    /// Active value codec owning stepping and bounds checks.
    pub codec: &'a dyn super::codec::NumberFieldCodec,
    /// Horizontal window points per single discrete step.
    pub rate: f32,
    /// Authoritative committed canonical text before the event.
    pub committed_text: Option<&'a str>,
    /// Last lossy `f64` projection before the event.
    pub current_value: Option<f64>,
    /// Live text currently displayed in the editor.
    pub current_text: &'a str,
}

/// Side effects returned by [`step_codec`] / [`CodecScrubState::step`].
#[derive(Clone, Debug, PartialEq)]
pub enum CodecScrubEffect {
    /// Scrubbing crossed the dead zone with starting canonical text.
    Began(Option<String>),
    /// Apply canonical `text` to the field and emit `ScrubPhase::Changed` (or fallback `on_change`).
    Changed(Option<String>),
    /// Finish scrubbing and emit `ScrubPhase::Ended` (or fallback `on_commit`).
    Ended(Option<String>),
    /// Restore the captured pre-scrub committed text verbatim and emit `ScrubPhase::Cancelled`
    /// (or fallback `on_change` when the committed text reverted).
    Cancelled {
        /// Captured pre-scrub authoritative committed text to restore verbatim.
        restore_committed: Option<String>,
        /// Captured pre-scrub lossy `f64` projection to restore.
        restore_value: Option<f64>,
        /// Whether the restored committed text differs from the last scrubbed text.
        changed: bool,
    },
    /// Press released within the dead zone without scrubbing: focus the inner editor.
    FocusInput,
}

fn advance_discrete_scrub(
    codec: &dyn super::codec::NumberFieldCodec,
    current: Option<&str>,
    remainder_tenths: f64,
    dx: f32,
    rate: f32,
    shift: bool,
    alt: bool,
) -> (Option<String>, f64, bool) {
    if dx == 0.0 || !dx.is_finite() {
        return (current.map(str::to_owned), remainder_tenths, false);
    }
    let (weight, step_mult): (f64, i64) = match (shift, alt) {
        (true, false) => (10.0, 10),
        (false, true) => (1.0, 1),
        _ => (10.0, 1),
    };
    let threshold = f64::from(rate) * 10.0;
    let delta_tenths = f64::from(dx) * weight;
    if !threshold.is_finite() || threshold <= 0.0 || !delta_tenths.is_finite() {
        return (current.map(str::to_owned), remainder_tenths, false);
    }
    if (delta_tenths > 0.0 && codec.at_max(current))
        || (delta_tenths < 0.0 && codec.at_min(current))
    {
        return (current.map(str::to_owned), 0.0, false);
    }
    let acc = remainder_tenths + delta_tenths;
    let whole_f = (acc / threshold).trunc();
    let whole = if whole_f >= i64::MAX as f64 {
        i64::MAX
    } else if whole_f <= i64::MIN as f64 {
        i64::MIN
    } else {
        whole_f as i64
    };
    if whole == 0 {
        return (current.map(str::to_owned), acc, false);
    }
    let mut next_rem = acc - whole_f * threshold;
    let steps = whole.saturating_mul(step_mult);
    let next = codec.step(current, steps);
    let clamped = next.is_none()
        || next.as_deref() == current
        || (steps > 0 && codec.at_max(next.as_deref()))
        || (steps < 0 && codec.at_min(next.as_deref()));
    if clamped {
        next_rem = 0.0;
    }
    match next {
        Some(text) => {
            let changed = current != Some(text.as_str());
            (Some(text), next_rem, changed)
        }
        None => (current.map(str::to_owned), 0.0, false),
    }
}

/// Advances [`CodecScrubState`] on `event` and returns the ordered [`CodecScrubEffect`]s to
/// perform.
pub fn step_codec(
    state: &mut CodecScrubState,
    event: ScrubEvent,
    ctx: CodecScrubContext<'_>,
) -> Effects<CodecScrubEffect> {
    let rate = normalize_scrub_rate(ctx.rate);
    match event {
        ScrubEvent::Down { point } => {
            let mut effects = Effects::none();
            if let CodecScrubState::Active { current, .. } = std::mem::take(state) {
                effects.push(CodecScrubEffect::Ended(current));
            }
            let mut grip = Grip::Idle;
            grip.press((), Some(point));
            *state = CodecScrubState::Pending { press: point, grip };
            effects
        }
        ScrubEvent::Move { point, shift, alt } => match state {
            CodecScrubState::Idle => Effects::none(),
            CodecScrubState::Pending { press, grip } => {
                grip.moved(point);
                let dx = point[0] - press[0];
                if !dx.is_finite() || dx.abs() <= SCRUB_DEAD_ZONE {
                    return Effects::none();
                }
                let start_text = super::codec::effective_codec_text_raw(
                    ctx.codec,
                    ctx.current_text,
                    ctx.committed_text,
                );
                let restore_committed = ctx.committed_text.map(str::to_owned);
                let restore_value = ctx.current_value;
                let (next, remainder_tenths, changed) = advance_discrete_scrub(
                    ctx.codec,
                    start_text.as_deref(),
                    0.0,
                    dx,
                    rate,
                    shift,
                    alt,
                );
                let grip = *grip;
                let emitted = next.clone();
                *state = CodecScrubState::Active {
                    last_x: point[0],
                    restore_committed,
                    restore_value,
                    remainder_tenths,
                    current: next,
                    grip,
                };
                let began = start_text;
                if changed {
                    Effects::two(CodecScrubEffect::Began(began), CodecScrubEffect::Changed(emitted))
                } else {
                    Effects::one(CodecScrubEffect::Began(began))
                }
            }
            CodecScrubState::Active { last_x, remainder_tenths, current, grip, .. } => {
                grip.moved(point);
                let dx = point[0] - *last_x;
                *last_x = point[0];
                let (next, next_rem, changed) = advance_discrete_scrub(
                    ctx.codec,
                    current.as_deref(),
                    *remainder_tenths,
                    dx,
                    rate,
                    shift,
                    alt,
                );
                *remainder_tenths = next_rem;
                if changed {
                    *current = next.clone();
                    Effects::one(CodecScrubEffect::Changed(next))
                } else {
                    Effects::none()
                }
            }
        },
        ScrubEvent::Up { point, cancelled, escaped } => match std::mem::take(state) {
            CodecScrubState::Idle => Effects::none(),
            CodecScrubState::Pending { press, .. } => {
                if !cancelled
                    && (point[0] - press[0]).hypot(point[1] - press[1]) <= SCRUB_DEAD_ZONE
                {
                    Effects::one(CodecScrubEffect::FocusInput)
                } else {
                    Effects::none()
                }
            }
            CodecScrubState::Active { restore_committed, restore_value, current, .. } => {
                if escaped {
                    let changed = restore_committed != current;
                    Effects::one(CodecScrubEffect::Cancelled {
                        restore_committed,
                        restore_value,
                        changed,
                    })
                } else {
                    Effects::one(CodecScrubEffect::Ended(current))
                }
            }
        },
        ScrubEvent::PointerMoved { point } => match state {
            CodecScrubState::Idle => Effects::none(),
            CodecScrubState::Pending { grip, .. } => {
                if grip.pointer(point).is_some() {
                    *state = CodecScrubState::Idle;
                }
                Effects::none()
            }
            CodecScrubState::Active { current, grip, .. } => {
                if grip.pointer(point).is_some() {
                    let final_text = current.clone();
                    *state = CodecScrubState::Idle;
                    Effects::one(CodecScrubEffect::Ended(final_text))
                } else {
                    Effects::none()
                }
            }
        },
    }
}

impl CodecScrubState {
    /// Advances this codec scrub state machine on `event`.
    pub fn step(
        &mut self,
        event: ScrubEvent,
        ctx: CodecScrubContext<'_>,
    ) -> Effects<CodecScrubEffect> {
        step_codec(self, event, ctx)
    }
}
