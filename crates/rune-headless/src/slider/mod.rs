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

pub(super) fn positive_step(step: f32) -> Option<f64> {
    (step > 0.0 && step.is_finite()).then(|| f64::from(step))
}

pub(super) fn default_kbd_step(span: f64) -> f64 {
    if span > 0.0 { span / 20.0 } else { 0.0 }
}

pub(super) fn value_to_fraction(min: f32, max: f32, v: f32) -> f32 {
    let span = f64::from(max) - f64::from(min);
    if span > 0.0 && span.is_finite() && !v.is_nan() {
        ((f64::from(v) - f64::from(min)) / span).clamp(0.0, 1.0) as f32
    } else {
        0.0
    }
}

pub(super) fn pointer_frac(lx: f32, knob: f32, travel: f32) -> f32 {
    if lx.is_finite() && knob.is_finite() && travel.is_finite() && travel > 0.0 {
        let frac = (f64::from(lx) - f64::from(knob) * 0.5) / f64::from(travel);
        frac.clamp(0.0, 1.0) as f32
    } else {
        0.0
    }
}

pub(super) fn knob_grab_offset(lx: f32, frac: f32, knob: f32, travel: f32) -> Option<f32> {
    let delta = lx - (knob * 0.5 + frac * travel);
    (delta.abs() <= knob * 0.5 + KNOB_GRAB_SLOP).then_some(delta)
}

pub(super) struct DragGeometry {
    pub(super) knob: f32,
    pub(super) travel: f32,
    pub(super) start_lx: f32,
    pub(super) cur_lx: f32,
    pub(super) knobless: bool,
    pub(super) mixed: bool,
    pub(super) fallback_value: f32,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn step_slider_drag(
    g: DragGeometry,
    live: &Cell<f32>,
    s: StateAccess<'_>,
    d: &mut Drag,
    tx: &mut Tx,
    frac_of: impl Fn(f32) -> f32,
    to_value: impl Fn(f32) -> f32,
    emit_change: impl Fn(StateAccess<'_>, f32, bool, &mut Tx),
    on_cancel: Option<&TxHandler>,
) {
    let grab_offset = |pre_value: f32| {
        if g.knobless || pre_value.is_nan() {
            return 0.0;
        }
        knob_grab_offset(g.start_lx, frac_of(pre_value), g.knob, g.travel).unwrap_or(0.0)
    };
    match d.phase {
        Phase::Down => {
            let jump = if g.mixed {
                // No visible knob: jump directly to the pointer's value with no grab offset
                // and mark the gesture so subsequent Move/Up phases keep zero grab offset
                // even after the app rebuilds with `mixed(false)`.
                d.data = f32::NAN;
                true
            } else {
                let pre = live.get();
                d.data = pre;
                g.knobless || knob_grab_offset(g.start_lx, frac_of(pre), g.knob, g.travel).is_none()
            };
            if jump && g.cur_lx.is_finite() {
                let next = to_value(g.cur_lx);
                live.set(next);
                emit_change(s, next, false, tx);
            }
        }
        Phase::Move => {
            if !g.cur_lx.is_finite() {
                return;
            }
            let next = to_value(g.cur_lx - grab_offset(d.data));
            live.set(next);
            tx.instant();
            emit_change(s, next, false, tx);
        }
        Phase::Up => {
            if d.cancelled() {
                let started_mixed = d.data.is_nan();
                live.set(if started_mixed {
                    g.fallback_value
                } else {
                    d.data
                });
                if let Some(cancel) = on_cancel {
                    cancel.call(s, tx);
                } else if !started_mixed {
                    emit_change(s, d.data, true, tx);
                }
            } else if g.cur_lx.is_finite() {
                let next = to_value(g.cur_lx - grab_offset(d.data));
                live.set(next);
                emit_change(s, next, true, tx);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn wire_slider_semantics(
    mut control: El,
    value: f64,
    min: f64,
    max: f64,
    kbd_step: f64,
    label: Option<String>,
    value_text: Option<String>,
    disabled: bool,
) -> El {
    control = control.role("slider").range_value(value, min, max);
    if kbd_step > 0.0 {
        control = control.range_step(kbd_step);
    }
    if let Some(l) = label {
        control = control.label(l);
    }
    if let Some(vt) = value_text {
        control = control.a11y_value(vt);
    }
    control.focusable(!disabled).disabled(disabled)
}

pub(super) fn wire_slider_actions(
    el: El,
    on_step: impl Fn(StateAccess<'_>, i32, &mut Tx) + 'static,
    on_limit: impl Fn(StateAccess<'_>, bool, &mut Tx) + 'static,
    on_set: impl Fn(StateAccess<'_>, f64, &mut Tx) + 'static,
) -> El {
    el.on_step_handler(StepHandler::from_erased(on_step))
        .on_step_limit_handler(BoolHandler::from_erased(on_limit))
        .on_set_value_handler(ValueHandler::from_erased(on_set))
}

macro_rules! slider_spec_range_methods {
    () => {
        fn ordered_bounds(self) -> (f32, f32) {
            crate::slider::normalize_range(self.min..=self.max)
        }
        /// Minimum bound widened to `f64`.
        pub fn min64(self) -> f64 {
            f64::from(self.ordered_bounds().0)
        }
        /// Maximum bound widened to `f64`.
        pub fn max64(self) -> f64 {
            f64::from(self.ordered_bounds().1)
        }
        /// Range span (`max - min`) widened to `f64`.
        pub fn span64(self) -> f64 {
            let (min, max) = self.ordered_bounds();
            f64::from(max) - f64::from(min)
        }
        /// Normalized position of `v` in `0.0..=1.0` (`0.0` for collapsed ranges or `NaN`).
        pub fn frac(self, v: f32) -> f32 {
            let (min, max) = self.ordered_bounds();
            crate::slider::value_to_fraction(min, max, v)
        }
    };
}
pub(super) use slider_spec_range_methods;

macro_rules! slider_field_setters {
    (@value $($(#[$doc:meta])* $name:ident($arg:ident: $ty:ty);)*) => { $(
        $(#[$doc])*
        pub fn $name(mut self, $arg: $ty) -> Self {
            self.$name = $arg;
            self
        }
    )* };
    (@some $($(#[$doc:meta])* $name:ident($arg:ident: $ty:ty);)*) => { $(
        $(#[$doc])*
        pub fn $name(mut self, $arg: $ty) -> Self {
            self.$name = Some($arg);
            self
        }
    )* };
    (@string $($(#[$doc:meta])* $name:ident($arg:ident);)*) => { $(
        $(#[$doc])*
        pub fn $name(mut self, $arg: impl Into<String>) -> Self {
            self.$name = Some($arg.into());
            self
        }
    )* };
    (@common) => {
        /// Returns the element key configured on this slider builder.
        pub fn key(&self) -> &str {
            &self.key
        }
        slider_field_setters!(@value
            /// Sets the inclusive minimum and maximum values (default `0.0..=1.0`).
            range(range: std::ops::RangeInclusive<f32>);
            /// Sets the quantization step increment for pointer drags and assistive `SetValue`.
            step(step: f32);
            /// Sets the knob diameter in points used for travel inset and grab-offset hit testing.
            knob_size(diameter: f32);
            /// Disables the slider, removing it from Tab order and stripping all input handlers.
            disabled(disabled: bool);
        );
        slider_field_setters!(@string
            /// Sets the accessible label (`aria-label`).
            label(label);
        );
        /// Called when an active pointer drag is cancelled (Escape or lost pointer), replacing the
        /// default cancelled-drag restore callback.
        pub fn on_cancel<S: 'static>(self, f: impl Fn(&mut S) + 'static) -> Self {
            self.on_cancel_tx(move |s: &mut S, _| f(s))
        }
        /// [`Self::on_cancel`] with access to the commit transaction [`Tx`].
        pub fn on_cancel_tx<S: 'static>(
            mut self,
            f: impl Fn(&mut S, &mut rune::Tx) + 'static,
        ) -> Self {
            self.on_cancel = Some(rune::TxHandler::new(f));
            self
        }
        /// Installs a pre-erased [`TxHandler`] for drag cancellation.
        pub fn on_cancel_handler(mut self, handler: rune::TxHandler) -> Self {
            self.on_cancel = Some(handler);
            self
        }
    };
}
pub(super) use slider_field_setters;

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
        let current = if value.is_nan() {
            min
        } else {
            value.clamp(min, max)
        };
        let explicit_step = positive_step(step);
        let explicit_kbd_step = positive_step(keyboard_step);
        let kbd_step = explicit_kbd_step
            .or(explicit_step)
            .unwrap_or_else(|| default_kbd_step(span));
        let knob = if knobless || !knob.is_finite() || knob < 0.0 {
            0.0
        } else {
            knob
        };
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

    slider_spec_range_methods!();

    /// Clamps `target` to `[min, max]` and snaps it to `explicit_step` when set.
    pub fn snap(self, target: f64) -> f32 {
        let (min, max) = self.ordered_bounds();
        let (min64, max64) = (f64::from(min), f64::from(max));
        let clamped = if target.is_nan() { min64 } else { target.clamp(min64, max64) };
        let snapped = match self.explicit_step {
            Some(step) if step.is_finite() && step > 0.0 => {
                let n = ((clamped - min64) / step).round();
                if n.is_finite() { (min64 + n * step).clamp(min64, max64) } else { clamped }
            }
            _ => clamped,
        };
        (snapped as f32).clamp(min, max)
    }

    /// Maps a normalized `0.0..=1.0` fraction onto the snapped value in `[min, max]`.
    pub fn value_from_frac(self, frac: f32) -> f32 {
        let f = if frac.is_nan() { 0.0 } else { f64::from(frac.clamp(0.0, 1.0)) };
        let (min, max) = self.ordered_bounds();
        let (min64, max64) = (f64::from(min), f64::from(max));
        self.snap(min64 + f * (max64 - min64))
    }

    /// Steps `current` by `delta` keyboard increments (`±1` for arrows, `±10` for PageUp/PageDown).
    pub fn step_by(self, current: f32, delta: i32) -> f32 {
        let (min, max) = self.ordered_bounds();
        let (min64, max64) = (f64::from(min), f64::from(max));
        if max64 - min64 <= 0.0 || !self.kbd_step.is_finite() || self.kbd_step <= 0.0 {
            return min;
        }
        let base = if current.is_nan() { min64 } else { f64::from(current) };
        let target = base + f64::from(delta) * self.kbd_step;
        if self.explicit_kbd_step.is_some() {
            // An explicit `keyboard_step` steps directly by that increment without re-snapping onto
            // `step`, so sub-step or non-multiple intervals (e.g. `step(1.0).keyboard_step(0.4)` or
            // `1.5`) never stall or round away from the requested keyboard step.
            (target.clamp(min64, max64) as f32).clamp(min, max)
        } else {
            self.snap(target)
        }
    }

    /// Returns `max` when `to_max` is `true`, otherwise `min`.
    pub fn limit(self, to_max: bool) -> f32 {
        let (min, max) = self.ordered_bounds();
        if to_max { max } else { min }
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
        if self.mixed {
            f64::NAN
        } else {
            f64::from(self.value)
        }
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
    let travel = (d.w.max(b.knob) - b.knob).max(0.0);
    let g = DragGeometry {
        knob: b.knob,
        travel,
        start_lx: logical(d.start_x),
        cur_lx: logical(d.x),
        knobless: b.knobless,
        mixed: b.mixed,
        fallback_value: b.value,
    };
    step_slider_drag(
        g,
        live,
        s,
        d,
        tx,
        |v| b.frac(v),
        |lx| b.value_from_frac(pointer_frac(lx, b.knob, travel)),
        |s, v, done, tx| {
            if let Some(f) = on_change {
                f(s, v, done, tx);
            }
        },
        on_cancel,
    );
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
    #[inline]
    pub fn new(key: impl Into<String>, value: f32) -> Slider {
        Slider::new_inner(key.into(), value)
    }

    fn new_inner(key: String, value: f32) -> Slider {
        Slider {
            key,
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

    slider_field_setters!(@common);

    /// Returns whether knobless linear scrub-bar mode is enabled.
    pub fn is_knobless(&self) -> bool {
        self.knobless
    }

    /// Returns whether mixed / multi-value mode is enabled.
    pub fn is_mixed(&self) -> bool {
        self.mixed
    }

    slider_field_setters!(@value
        /// Sets an independent step increment for keyboard stepping and assistive
        /// `Increment`/`Decrement` without quantizing pointer drags or assistive `SetValue`.
        keyboard_step(step: f32);
        /// Enables or disables knobless linear scrub-bar drag mapping (zero grab offset, full track
        /// travel).
        knobless(knobless: bool);
        /// Marks the slider as representing mixed / multiple values (`aria-valuenow` omitted; drag
        /// jumps immediately with zero grab offset).
        mixed(mixed: bool);
    );
    slider_field_setters!(@string
        /// Sets the human-readable value text exposed to assistive technology (`aria-valuetext`).
        value_text(text);
    );
    slider_field_setters!(@some
        /// Supplies the custom visual [`El`] decorated by [`Self::build`].
        content(content: El);
    );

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
        control = wire_slider_semantics(
            control,
            b.a11y_value(),
            b.min64(),
            b.max64(),
            b.kbd_step,
            self.label,
            self.value_text,
            self.disabled,
        );
        if self.disabled {
            return control;
        }
        let live = Rc::new(Cell::new(b.value));
        let (change, cancel) = (self.on_change, self.on_cancel);
        if change.is_some() || cancel.is_some() {
            let (change_drag, cancel_drag, live_drag) = (change.clone(), cancel, Rc::clone(&live));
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
            let (f_limit, live_limit) = (Rc::clone(&change), Rc::clone(&live));
            control = wire_slider_actions(
                control,
                move |s, delta, tx| {
                    let next = b.step_by(live_step.get(), delta);
                    live_step.set(next);
                    f_step(s, next, true, tx);
                },
                move |s, to_max, tx| {
                    let next = b.limit(to_max);
                    live_limit.set(next);
                    f_limit(s, next, true, tx);
                },
                move |s, target, tx| {
                    let next = b.value_from_a11y(live.get(), target);
                    live.set(next);
                    change(s, next, true, tx);
                },
            );
        }
        control
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
