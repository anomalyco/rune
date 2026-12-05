//! Composable headless [`Slider`] and [`RangeSlider`] primitives with WAI-ARIA `slider` / `group`
//! roles, normalized range/step/snap math, RTL-mirrored pointer drag, grab-offset tracking,
//! knobless linear scrub-bar mode, mixed multi-value mode, Escape/cancel restore, keyboard
//! stepping, and disabled-safe handler wiring via `rune`'s type-erased handler handles.

mod range;

use std::cell::Cell;
use std::ops::RangeInclusive;
use std::rc::Rc;

use rune::{
    BoolHandler, Direction, Drag, DragHandler, El, Phase, StateAccess, StepHandler, Tx, TxHandler,
    ValueHandler, el,
};

pub use self::range::{RangeHandle, RangeSlider, RangeSliderChangeHandler, RangeSliderSpec};

/// Extra pointer grab radius in points around a slider knob before a press is treated as a track
/// click jump.
pub const KNOB_GRAB_SLOP: f32 = 2.0;

/// Type-erased change callback for a headless [`Slider`]: `(state, value, done, tx)`.
pub type SliderChangeHandler = Rc<dyn Fn(StateAccess<'_>, f32, bool, &mut Tx)>;

/// Normalizes an inclusive slider range to finite, ordered `(min, max)` bounds.
///
/// Non-finite bounds fall back to `(0.0, 1.0)`; inverted ranges (`min > max`) collapse to
/// `(min, min)`.
pub fn normalize_range(range: RangeInclusive<f32>) -> (f32, f32) {
    let (raw_min, raw_max) = (*range.start(), *range.end());
    if !raw_min.is_finite() || !raw_max.is_finite() {
        (0.0, 1.0)
    } else if raw_min <= raw_max {
        (raw_min, raw_max)
    } else {
        (raw_min, raw_min)
    }
}

/// Normalized range, step, and geometry specification shared by [`Slider`]'s layout and input
/// handlers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SliderSpec {
    /// Current value clamped to `[min, max]` (`min` when the raw input was `NaN`).
    pub value: f32,
    /// Normalized inclusive minimum bound.
    pub min: f32,
    /// Normalized inclusive maximum bound.
    pub max: f32,
    /// Positive finite quantization step for pointer drags and assistive `SetValue`, if set.
    pub explicit_step: Option<f64>,
    /// Positive finite explicit step for keyboard and assistive increment/decrement, if set.
    pub explicit_kbd_step: Option<f64>,
    /// Effective increment for keyboard stepping and assistive `Increment`/`Decrement` (`0.0` for
    /// collapsed ranges).
    pub kbd_step: f64,
    /// Effective knob diameter in points (`0.0` when `knobless` is true or non-positive).
    pub knob: f32,
    /// Whether the slider maps pointer positions linearly across the full track width with zero
    /// grab offset.
    pub knobless: bool,
    /// Whether the slider is in a mixed / multi-value state (`aria-valuenow` omitted).
    pub mixed: bool,
}

impl SliderSpec {
    /// Normalizes a slider's value, bounds, step increments, and knob metadata.
    pub fn new(
        value: f32,
        range: RangeInclusive<f32>,
        step: f32,
        keyboard_step: f32,
        knob: f32,
        knobless: bool,
        mixed: bool,
    ) -> SliderSpec {
        let (min, max) = normalize_range(range);
        let span = f64::from(max) - f64::from(min);
        let current = if value.is_nan() { min } else { value.clamp(min, max) };
        let explicit_step = (step > 0.0 && step.is_finite()).then(|| f64::from(step));
        let explicit_kbd_step =
            (keyboard_step > 0.0 && keyboard_step.is_finite()).then(|| f64::from(keyboard_step));
        let kbd_step = explicit_kbd_step
            .or(explicit_step)
            .unwrap_or_else(|| if span > 0.0 { span / 20.0 } else { 0.0 });
        let knob = if knobless || !knob.is_finite() || knob < 0.0 { 0.0 } else { knob };
        SliderSpec {
            value: current,
            min,
            max,
            explicit_step,
            explicit_kbd_step,
            kbd_step,
            knob,
            knobless,
            mixed,
        }
    }

    /// Minimum bound widened to `f64`.
    pub fn min64(self) -> f64 {
        f64::from(self.min)
    }

    /// Maximum bound widened to `f64`.
    pub fn max64(self) -> f64 {
        f64::from(self.max)
    }

    /// Range span (`max - min`) widened to `f64`.
    pub fn span64(self) -> f64 {
        self.max64() - self.min64()
    }

    /// Normalized position of `v` in `0.0..=1.0` (`0.0` for collapsed ranges or `NaN`).
    pub fn frac(self, v: f32) -> f32 {
        let span = self.span64();
        if span > 0.0 && span.is_finite() && !v.is_nan() {
            ((f64::from(v) - self.min64()) / span).clamp(0.0, 1.0) as f32
        } else {
            0.0
        }
    }

    /// Clamps `target` to `[min, max]` and snaps it to `explicit_step` when set.
    pub fn snap(self, target: f64) -> f32 {
        let (min64, max64) = (self.min64(), self.max64());
        let clamped = target.clamp(min64, max64);
        let snapped = match self.explicit_step {
            Some(step) if step > 0.0 => {
                let n = ((clamped - min64) / step).round();
                (min64 + n * step).clamp(min64, max64)
            }
            _ => clamped,
        };
        (snapped as f32).clamp(self.min, self.max)
    }

    /// Maps a normalized `0.0..=1.0` fraction onto the snapped value in `[min, max]`.
    pub fn value_from_frac(self, frac: f32) -> f32 {
        let f = f64::from(frac.clamp(0.0, 1.0));
        self.snap(self.min64() + f * self.span64())
    }

    /// Steps `current` by `delta` keyboard increments (`±1` for arrows, `±10` for PageUp/PageDown).
    pub fn step_by(self, current: f32, delta: i32) -> f32 {
        if self.span64() <= 0.0 || self.kbd_step <= 0.0 {
            return self.min;
        }
        let target = f64::from(current) + f64::from(delta) * self.kbd_step;
        if self.explicit_kbd_step.is_some() {
            // An explicit `keyboard_step` steps directly by that increment without re-snapping onto
            // `step`, so sub-step or non-multiple intervals (e.g. `step(1.0).keyboard_step(0.4)` or
            // `1.5`) never stall or round away from the requested keyboard step.
            (target.clamp(self.min64(), self.max64()) as f32).clamp(self.min, self.max)
        } else {
            self.snap(target)
        }
    }

    /// Returns `max` when `to_max` is `true`, otherwise `min`.
    pub fn limit(self, to_max: bool) -> f32 {
        if to_max { self.max } else { self.min }
    }

    /// Resolves an assistive `SetValue` request, ignoring non-finite values.
    pub fn value_from_a11y(self, current: f32, target: f64) -> f32 {
        if !target.is_finite() {
            return current;
        }
        self.snap(target)
    }

    /// Numeric value exposed to assistive technology (`NaN` when `mixed` is `true`).
    pub fn a11y_value(self) -> f64 {
        if self.mixed { f64::NAN } else { f64::from(self.value) }
    }
}

fn handle_drag(
    b: SliderSpec,
    live: &Cell<f32>,
    s: StateAccess<'_>,
    d: &mut Drag,
    tx: &mut Tx,
    on_change: Option<&SliderChangeHandler>,
    on_cancel: Option<&TxHandler>,
) {
    let rtl = d.direction() == Direction::Rtl;
    let logical = |x: f32| if rtl { d.w - x } else { x };
    let w = d.w.max(b.knob);
    let travel = (w - b.knob).max(0.0);
    let to_value = |lx: f32| {
        let frac = if travel > 0.0 { ((lx - b.knob * 0.5) / travel).clamp(0.0, 1.0) } else { 0.0 };
        b.value_from_frac(frac)
    };
    let grab_offset = |pre_value: f32| {
        if b.knobless || pre_value.is_nan() {
            return 0.0;
        }
        let knob_center = b.knob * 0.5 + b.frac(pre_value) * travel;
        let start_lx = logical(d.start_x);
        if (start_lx - knob_center).abs() <= b.knob * 0.5 + KNOB_GRAB_SLOP {
            start_lx - knob_center
        } else {
            0.0
        }
    };
    match d.phase {
        Phase::Down => {
            let lx = logical(d.x);
            if b.mixed {
                // No visible knob: jump directly to the pointer's value with no grab offset
                // and mark the gesture so subsequent Move/Up phases keep zero grab offset
                // even after the app rebuilds with `mixed(false)`.
                d.data = f32::NAN;
                let next = to_value(lx);
                live.set(next);
                if let Some(f) = on_change {
                    f(s, next, false, tx);
                }
            } else if b.knobless {
                // Linear bar with no knob: record pre-drag value for cancel restore and jump
                // directly to the pointer's linear track position with zero grab offset.
                d.data = live.get();
                let next = to_value(lx);
                live.set(next);
                if let Some(f) = on_change {
                    f(s, next, false, tx);
                }
            } else {
                let pre = live.get();
                d.data = pre;
                let knob_center = b.knob * 0.5 + b.frac(pre) * travel;
                if (lx - knob_center).abs() > b.knob * 0.5 + KNOB_GRAB_SLOP {
                    // Clicked the track: jump to the press point and let the knob spring there.
                    let next = to_value(lx);
                    live.set(next);
                    if let Some(f) = on_change {
                        f(s, next, false, tx);
                    }
                }
            }
        }
        Phase::Move => {
            let grab = grab_offset(d.data);
            let next = to_value(logical(d.x) - grab);
            live.set(next);
            tx.instant();
            if let Some(f) = on_change {
                f(s, next, false, tx);
            }
        }
        Phase::Up => {
            if d.cancelled() {
                let started_mixed = d.data.is_nan();
                live.set(if started_mixed { b.value } else { d.data });
                if let Some(cancel) = on_cancel {
                    cancel.call(s, tx);
                } else if !started_mixed
                    && let Some(f) = on_change
                {
                    f(s, d.data, true, tx);
                }
            } else {
                let grab = grab_offset(d.data);
                let next = to_value(logical(d.x) - grab);
                live.set(next);
                if let Some(f) = on_change {
                    f(s, next, true, tx);
                }
            }
        }
    }
}

/// Composable headless slider primitive (`role="slider"`) wrapping a caller-supplied visual [`El`]
/// with zero default visual chrome.
pub struct Slider {
    key: String,
    value: f32,
    range: RangeInclusive<f32>,
    step: f32,
    keyboard_step: f32,
    knob_size: f32,
    knobless: bool,
    mixed: bool,
    label: Option<String>,
    value_text: Option<String>,
    disabled: bool,
    content: Option<El>,
    on_change: Option<SliderChangeHandler>,
    on_cancel: Option<TxHandler>,
}

impl Slider {
    /// Creates a headless slider keyed `key` with current numeric `value`.
    ///
    /// Defaults to range `0.0..=1.0`, continuous drag (`step = 0.0`, 1/20th keyboard step),
    /// `knob_size = 0.0`, and enabled state.
    pub fn new(key: impl Into<String>, value: f32) -> Slider {
        Slider {
            key: key.into(),
            value,
            range: 0.0..=1.0,
            step: 0.0,
            keyboard_step: 0.0,
            knob_size: 0.0,
            knobless: false,
            mixed: false,
            label: None,
            value_text: None,
            disabled: false,
            content: None,
            on_change: None,
            on_cancel: None,
        }
    }

    /// Sets the inclusive minimum and maximum values (default `0.0..=1.0`).
    pub fn range(mut self, range: RangeInclusive<f32>) -> Self {
        self.range = range;
        self
    }

    /// Sets the quantization step increment for pointer drags and assistive `SetValue`.
    pub fn step(mut self, step: f32) -> Self {
        self.step = step;
        self
    }

    /// Sets an independent step increment for keyboard stepping and assistive
    /// `Increment`/`Decrement` without quantizing pointer drags or assistive `SetValue`.
    pub fn keyboard_step(mut self, step: f32) -> Self {
        self.keyboard_step = step;
        self
    }

    /// Sets the knob diameter in points used for travel inset and grab-offset hit testing
    /// (default `0.0`). Ignored when [`Self::knobless`] is `true`.
    pub fn knob_size(mut self, diameter: f32) -> Self {
        self.knob_size = diameter;
        self
    }

    /// Enables or disables knobless linear scrub-bar drag mapping (zero grab offset, full track
    /// travel).
    pub fn knobless(mut self, knobless: bool) -> Self {
        self.knobless = knobless;
        self
    }

    /// Marks the slider as representing mixed / multiple values (`aria-valuenow` omitted; drag
    /// jumps immediately with zero grab offset).
    pub fn mixed(mut self, mixed: bool) -> Self {
        self.mixed = mixed;
        self
    }

    /// Sets the accessible label (`aria-label`).
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Sets the human-readable value text exposed to assistive technology (`aria-valuetext`).
    pub fn value_text(mut self, text: impl Into<String>) -> Self {
        self.value_text = Some(text.into());
        self
    }

    /// Disables the slider, removing it from Tab order and stripping all input handlers.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Supplies the custom visual [`El`] decorated by [`Self::build`].
    pub fn content(mut self, content: El) -> Self {
        self.content = Some(content);
        self
    }

    /// Called when the slider's value changes (`done` is `false` during live pointer drags and
    /// `true` on release, cancel restore without `on_cancel`, keyboard step, or a11y action).
    pub fn on_change<S: 'static>(self, f: impl Fn(&mut S, f32, bool) + 'static) -> Self {
        self.on_change_tx(move |s: &mut S, value, done, _| f(s, value, done))
    }

    /// [`Self::on_change`] with access to the commit transaction [`Tx`].
    pub fn on_change_tx<S: 'static>(
        mut self,
        f: impl Fn(&mut S, f32, bool, &mut Tx) + 'static,
    ) -> Self {
        self.on_change = Some(Rc::new(move |s: StateAccess<'_>, v, done, tx: &mut Tx| {
            f(s.downcast::<S>(), v, done, tx);
        }));
        self
    }

    /// Installs a pre-erased [`SliderChangeHandler`].
    pub fn on_change_handler(mut self, handler: SliderChangeHandler) -> Self {
        self.on_change = Some(handler);
        self
    }

    /// Called when an active pointer drag is cancelled (Escape or lost pointer), replacing the
    /// default cancelled-drag `on_change(pre, true)` restore callback.
    pub fn on_cancel<S: 'static>(self, f: impl Fn(&mut S) + 'static) -> Self {
        self.on_cancel_tx(move |s: &mut S, _| f(s))
    }

    /// [`Self::on_cancel`] with access to the commit transaction [`Tx`].
    pub fn on_cancel_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_cancel = Some(TxHandler::new(f));
        self
    }

    /// Installs a pre-erased [`TxHandler`] for drag cancellation.
    pub fn on_cancel_handler(mut self, handler: TxHandler) -> Self {
        self.on_cancel = Some(handler);
        self
    }

    /// Computes the normalized [`SliderSpec`] for the builder's current configuration.
    pub fn spec(&self) -> SliderSpec {
        SliderSpec::new(
            self.value,
            self.range.clone(),
            self.step,
            self.keyboard_step,
            self.knob_size,
            self.knobless,
            self.mixed,
        )
    }

    /// Returns the caller's [`El`] (or an empty `el()`) decorated with `role="slider"`, ARIA range
    /// attributes, focusability, and disabled-safe drag/keyboard/assistive handlers.
    pub fn build(self) -> El {
        let b = self.spec();
        let mut control = self.content.unwrap_or_else(el);
        if !self.key.is_empty() || control.key_ref().is_none() {
            control = control.key(self.key);
        }
        control = control
            .role("slider")
            .range_value(b.a11y_value(), b.min64(), b.max64());
        if b.kbd_step > 0.0 {
            control = control.range_step(b.kbd_step);
        }
        if let Some(l) = self.label {
            control = control.label(l);
        }
        if let Some(vt) = self.value_text {
            control = control.a11y_value(vt);
        }
        if self.disabled {
            return control.focusable(false).disabled(true);
        }
        control = control.focusable(true).disabled(false);
        let live = Rc::new(Cell::new(b.value));
        let (change, cancel) = (self.on_change, self.on_cancel);
        if change.is_some() || cancel.is_some() {
            let (change_drag, cancel_drag, live_drag) =
                (change.clone(), cancel, Rc::clone(&live));
            control = control.on_drag_handler(DragHandler::from_erased(move |s, d, tx| {
                handle_drag(
                    b,
                    &live_drag,
                    s,
                    d,
                    tx,
                    change_drag.as_ref(),
                    cancel_drag.as_ref(),
                );
            }));
        }
        if let Some(change) = change {
            let (f_step, live_step) = (Rc::clone(&change), Rc::clone(&live));
            control = control.on_step_handler(StepHandler::from_erased(move |s, delta, tx| {
                let next = b.step_by(live_step.get(), delta);
                live_step.set(next);
                f_step(s, next, true, tx);
            }));
            let (f_limit, live_limit) = (Rc::clone(&change), Rc::clone(&live));
            control = control.on_step_limit_handler(BoolHandler::from_erased(
                move |s, to_max, tx| {
                    let next = b.limit(to_max);
                    live_limit.set(next);
                    f_limit(s, next, true, tx);
                },
            ));
            let (f_set, live_set) = (change, live);
            control = control.on_set_value_handler(ValueHandler::from_erased(
                move |s, target, tx| {
                    let next = b.value_from_a11y(live_set.get(), target);
                    live_set.set(next);
                    f_set(s, next, true, tx);
                },
            ));
        }
        control
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
