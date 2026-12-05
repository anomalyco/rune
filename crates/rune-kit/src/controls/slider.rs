//! Accessible range slider control (`role="slider"`) with pointer drag, track jump,
//! Escape/cancel restore, mixed multi-value state, keyboard stepping, and assistive
//! technology actions.

use std::cell::Cell;
use std::ops::RangeInclusive;
use std::rc::Rc;

use rune::{Direction, Drag, El, GridTrack, Phase, TextStyle, Tx, col, el, text};

use crate::controls::erased::{
    DragFn, Erased, SetFn, StepFn, StepLimitFn, TxFn, Typed, downcast_state,
};
use crate::{ControlSize, Kit, State};

pub(super) const DEFAULT_WIDTH: f32 = 180.0;
pub(super) const KNOB_GRAB_SLOP: f32 = 2.0;

pub(super) fn slider_metrics(size: ControlSize) -> (f32, f32, f32) {
    match size {
        ControlSize::Mini => (16.0, 12.0, 3.0),
        ControlSize::Small => (20.0, 14.0, 4.0),
        ControlSize::Regular => (24.0, 18.0, 4.0),
        ControlSize::Large => (28.0, 20.0, 5.0),
        ControlSize::ExtraLarge => (36.0, 24.0, 6.0),
    }
}

pub(super) fn normalize_range(range: RangeInclusive<f32>) -> (f32, f32) {
    let (raw_min, raw_max) = (*range.start(), *range.end());
    if !raw_min.is_finite() || !raw_max.is_finite() {
        (0.0, 1.0)
    } else if raw_min <= raw_max {
        (raw_min, raw_max)
    } else {
        (raw_min, raw_min)
    }
}

pub(super) fn knob_visual(key: &'static str, knob_d: f32, knob_y: f32, state: State, k: &Kit) -> El {
    let c = &k.c;
    let disabled = state == State::Disabled;
    let knob = el()
        .key(key)
        .size(knob_d, knob_d)
        .mt(knob_y)
        .radius(knob_d * 0.5)
        .border(1.0, c.border_base);
    let knob = k.surface_state(knob, state, c.knob, c.hover, c.pressed, !disabled);
    let knob = k.elevate(knob, &k.elevation.knob);
    k.focus_ring_state(knob, 2.0, 2.0, state == State::Focus).a11y_hidden()
}

pub(super) fn slider_label(label: String, disabled: bool, k: &Kit) -> El {
    let c = &k.c;
    text(label)
        .key("label")
        .font(TextStyle { line_height: 16.0, ..k.ty.small })
        .color(if disabled { c.text_muted } else { c.text_base })
        .a11y_hidden()
}

/// Normalized range, step and geometry values shared by the slider's input handlers.
#[derive(Clone, Copy, Debug)]
struct Binding {
    value: f32,
    min: f32,
    max: f32,
    explicit_step: Option<f64>,
    explicit_kbd_step: Option<f64>,
    kbd_step: f64,
    knob: f32,
    knobless: bool,
    mixed: bool,
}

impl Binding {
    fn new(
        value: f32,
        range: RangeInclusive<f32>,
        step: f32,
        keyboard_step: f32,
        knob: f32,
        knobless: bool,
        mixed: bool,
    ) -> Binding {
        let (min, max) = normalize_range(range);
        let span = f64::from(max) - f64::from(min);
        let current = if value.is_nan() { min } else { value.clamp(min, max) };
        let explicit_step = (step > 0.0 && step.is_finite()).then(|| f64::from(step));
        let explicit_kbd_step =
            (keyboard_step > 0.0 && keyboard_step.is_finite()).then(|| f64::from(keyboard_step));
        let kbd_step = explicit_kbd_step
            .or(explicit_step)
            .unwrap_or_else(|| if span > 0.0 { span / 20.0 } else { 0.0 });
        Binding {
            value: current,
            min,
            max,
            explicit_step,
            explicit_kbd_step,
            kbd_step,
            knob: if knobless { 0.0 } else { knob },
            knobless,
            mixed,
        }
    }

    fn min64(self) -> f64 {
        f64::from(self.min)
    }

    fn max64(self) -> f64 {
        f64::from(self.max)
    }

    fn span64(self) -> f64 {
        self.max64() - self.min64()
    }

    fn frac(self, v: f32) -> f32 {
        let span = self.span64();
        if span > 0.0 && span.is_finite() && !v.is_nan() {
            ((f64::from(v) - self.min64()) / span).clamp(0.0, 1.0) as f32
        } else {
            0.0
        }
    }

    fn snap(self, target: f64) -> f32 {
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

    fn value_from_frac(self, frac: f32) -> f32 {
        let f = f64::from(frac.clamp(0.0, 1.0));
        self.snap(self.min64() + f * self.span64())
    }

    fn step_by(self, current: f32, delta: i32) -> f32 {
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

    fn value_from_a11y(self, current: f32, target: f64) -> f32 {
        if !target.is_finite() {
            return current;
        }
        self.snap(target)
    }
}

type ChangeFn = Rc<dyn Fn(&mut Erased, f32, bool, &mut Tx)>;

const MIXED_STATE: &str = "Slider: on_change and on_cancel must take the same state type";

pub(super) trait SliderBind {
    fn drag(&self, e: El, f: DragFn) -> El;
    fn step(&self, e: El, f: StepFn) -> El;
    fn step_limit(&self, e: El, f: StepLimitFn) -> El;
    fn set_value(&self, e: El, f: SetFn) -> El;
}

impl<S: 'static> SliderBind for Typed<S> {
    fn drag(&self, e: El, f: DragFn) -> El { self.bind_drag(e, f) }
    fn step(&self, e: El, f: StepFn) -> El { self.bind_step(e, f) }
    fn step_limit(&self, e: El, f: StepLimitFn) -> El { self.bind_step_limit(e, f) }
    fn set_value(&self, e: El, f: SetFn) -> El { self.bind_set_value(e, f) }
}

fn handle_drag(
    b: Binding,
    live: &Cell<f32>,
    s: &mut Erased,
    d: &mut Drag,
    tx: &mut Tx,
    on_change: Option<&ChangeFn>,
    on_cancel: Option<&TxFn>,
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
                    cancel(s, tx);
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

/// An accessible range slider control following the WAI-ARIA Slider pattern.
///
/// Supports track click jump, smooth knob drag with grab offset, knobless linear scrub-bar mode
/// ([`Self::knobless`]), Escape or cancelled-drag value restore (or [`Self::on_cancel`]), mixed
/// multi-value state ([`Self::mixed`]), keyboard stepping (Arrows by one step, PageUp/PageDown
/// by ten steps, Home/End to bounds, mirrored in `Direction::Rtl`, with optional independent
/// [`Self::keyboard_step`]), AccessKit `Increment`/`Decrement`/`SetValue`, and disabled state.
///
/// ```
/// # use rune_kit::{Kit, Slider};
/// # struct App { size: f32 }
/// # let s = App { size: 240.0 };
/// # let k = &Kit::neutral(true);
/// let el = Slider::new("thumb-size", s.size)
///     .range(160.0..=420.0)
///     .step(20.0)
///     .label("Thumbnail size")
///     .value_text(format!("{:.0} px", s.size))
///     .on_change(|app: &mut App, value, done| {
///         app.size = value;
///         let _ = done;
///     })
///     .build(k);
/// # let _ = el;
/// ```
pub struct Slider {
    key: String,
    value: f32,
    range: RangeInclusive<f32>,
    step: f32,
    keyboard_step: f32,
    label: Option<String>,
    hide_label: bool,
    value_text: Option<String>,
    size: ControlSize,
    width: f32,
    fill: bool,
    knobless: bool,
    mixed: bool,
    state: State,
    on_change: Option<ChangeFn>,
    on_cancel: Option<TxFn>,
    bind: Option<Rc<dyn SliderBind>>,
}

impl Slider {
    /// Creates a slider with element key `key` and current numeric `value`.
    ///
    /// Defaults to range `0.0..=1.0`, continuous drag (`step = 0.0`, 1/20th keyboard step),
    /// `ControlSize::Regular`, and width `180.0` points.
    pub fn new(key: impl Into<String>, value: f32) -> Slider {
        Slider {
            key: key.into(),
            value,
            range: 0.0..=1.0,
            step: 0.0,
            keyboard_step: 0.0,
            label: None,
            hide_label: false,
            value_text: None,
            size: ControlSize::Regular,
            width: DEFAULT_WIDTH,
            fill: false,
            knobless: false,
            mixed: false,
            state: State::Rest,
            on_change: None,
            on_cancel: None,
            bind: None,
        }
    }

    /// Sets the inclusive minimum and maximum values (default `0.0..=1.0`).
    pub fn range(mut self, range: RangeInclusive<f32>) -> Self {
        self.range = range;
        self
    }

    /// Sets the quantization step increment for pointer drags and assistive `SetValue`, and the
    /// default step for keyboard stepping and assistive `Increment`/`Decrement` when
    /// [`Self::keyboard_step`] is unset. Values `<= 0.0` (the default) drag continuously and step
    /// by [`Self::keyboard_step`] (or 1/20th of the range when unset) on keyboard and assistive
    /// increment/decrement.
    pub fn step(mut self, step: f32) -> Self {
        self.step = step;
        self
    }

    /// Sets the step increment used for keyboard stepping (Arrows by one step, PageUp/PageDown
    /// by ten steps) and assistive `Increment`/`Decrement` actions, without quantizing pointer
    /// drags or assistive `SetValue`.
    ///
    /// Values `<= 0.0` or non-finite (the default) fall back to [`Self::step`] when positive, or
    /// 1/20th of the range otherwise. When explicitly set to a positive finite value, keyboard and
    /// assistive `Increment`/`Decrement` step directly by `keyboard_step` (clamped to the range)
    /// without re-snapping onto [`Self::step`], while pointer drags and assistive `SetValue` keep
    /// following [`Self::step`] (continuous when unset, quantized when positive).
    pub fn keyboard_step(mut self, step: f32) -> Self {
        self.keyboard_step = step;
        self
    }

    /// Sets the slider's visible and accessible label.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Keeps [`Self::label`] for assistive technology without drawing visible label text.
    pub fn hide_label(mut self) -> Self {
        self.hide_label = true;
        self
    }

    /// Sets the human-readable value text exposed to assistive technology (`aria-valuetext`),
    /// such as `"50%"`, `"1.00×"`, or `"Mixed"`.
    pub fn value_text(mut self, text: impl Into<String>) -> Self {
        self.value_text = Some(text.into());
        self
    }

    /// Sets the slider's track and knob scale (default [`ControlSize::Regular`]).
    pub fn control_size(mut self, size: ControlSize) -> Self {
        self.size = size;
        self
    }

    /// Sets the slider track width in points (default `180.0`). Ignored when [`Self::fill`] is set.
    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    /// Fills the parent's width instead of using [`Self::width`] (taking precedence regardless of
    /// call order), shrinking inside a horizontal row beside a label down to the knob diameter
    /// (or `0.0` when [`Self::knobless`] is set).
    ///
    /// ```
    /// # use rune_kit::{Kit, Slider};
    /// # let k = &Kit::neutral(true);
    /// let el = Slider::new("volume", 0.5).label("Volume").fill().build(k);
    /// # let _ = el;
    /// ```
    pub fn fill(mut self) -> Self {
        self.fill = true;
        self
    }

    /// Renders a knobless linear bar instead of a circular knob, mapping pointer coordinates
    /// linearly over the full `0..width` track with zero grab offset.
    ///
    /// When set:
    /// - The circular knob is omitted and the focus ring moves onto the track rail.
    /// - Clicking or dragging anywhere on the bar maps `x / width` linearly across the range
    ///   (mirrored in `Direction::Rtl`) with no grab offset; Escape / lost-pointer cancellation
    ///   still restores the pre-drag value (or calls [`Self::on_cancel`]).
    /// - The minimum width drops from the knob diameter to `0.0` so [`Self::fill`] bars can shrink
    ///   freely inside compact rows.
    ///
    /// ```
    /// # use rune_kit::{Kit, Slider};
    /// # let k = &Kit::neutral(true);
    /// let el = Slider::new("scrub", 30.0)
    ///     .range(0.0..=120.0)
    ///     .knobless()
    ///     .keyboard_step(5.0)
    ///     .fill()
    ///     .build(k);
    /// # let _ = el;
    /// ```
    pub fn knobless(mut self) -> Self {
        self.knobless = true;
        self
    }

    /// Shows the slider in a mixed / multi-value state (default `false`), such as an inspector
    /// row editing multiple items with different values.
    ///
    /// When `mixed` is `true`:
    /// - Only the rail is drawn (no knob or fill), and the focus ring moves onto the rail.
    /// - Pressing anywhere on the rail jumps straight to the pointer's value with no grab offset,
    ///   and keeps no grab offset for the rest of the drag even after rebuilding with
    ///   `mixed(false)`.
    /// - Assistive technology receives the slider's bounds, step, and [`Self::value_text`] (such
    ///   as `"Mixed"`) without a numeric value.
    /// - Keyboard stepping starts from the `value` passed to [`Self::new`]; `Home`, `End`, and
    ///   assistive `SetValue`/`Increment`/`Decrement` work as usual.
    /// - Wire [`Self::on_cancel`] or [`Self::on_cancel_tx`] to restore the mixed state if the
    ///   user cancels a drag with Escape or loses the pointer.
    pub fn mixed(mut self, mixed: bool) -> Self {
        self.mixed = mixed;
        self
    }

    crate::controls::state_setters!(
        state;
        /// Forces a visual state for galleries and stories (`State::Rest` uses live interaction).
        ;
        /// Disables the slider, dimming it and stripping all pointer, keyboard, and assistive
        /// handlers.
    );

    /// Called when the slider's value changes. The reported value is always finite; `done` is
    /// `false` during live pointer drags and `true` on pointer release, cancelled-drag restore
    /// (for non-mixed sliders when [`Self::on_cancel`] is unset), keyboard steps, and assistive
    /// `SetValue`/`Increment`/`Decrement` actions.
    pub fn on_change<S: 'static>(self, f: impl Fn(&mut S, f32, bool) + 'static) -> Self {
        self.on_change_tx(move |s: &mut S, value, done, _| f(s, value, done))
    }

    /// [`Self::on_change`] with access to the commit transaction [`Tx`].
    pub fn on_change_tx<S: 'static>(mut self, f: impl Fn(&mut S, f32, bool, &mut Tx) + 'static) -> Self {
        self.on_change = Some(Rc::new(move |s: &mut Erased, v, done, tx: &mut Tx| {
            f(downcast_state::<S>(s, MIXED_STATE), v, done, tx);
        }));
        self.bind = Some(Rc::new(Typed::<S>::new()));
        self
    }

    /// Called when an active pointer drag is cancelled (Escape or lost pointer), replacing the
    /// cancelled-drag `on_change(pre, true)` call for both mixed and non-mixed sliders.
    ///
    /// When unset, non-mixed sliders keep calling `on_change(pre, true)` on cancel and mixed
    /// sliders do not emit a fallback value to `on_change`.
    pub fn on_cancel<S: 'static>(self, f: impl Fn(&mut S) + 'static) -> Self {
        self.on_cancel_tx(move |s: &mut S, _| f(s))
    }

    /// [`Self::on_cancel`] with access to the commit transaction [`Tx`].
    pub fn on_cancel_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_cancel = Some(Rc::new(move |s: &mut Erased, tx: &mut Tx| {
            f(downcast_state::<S>(s, MIXED_STATE), tx);
        }));
        self.bind = Some(Rc::new(Typed::<S>::new()));
        self
    }

    /// Builds the slider element using semantic tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let disabled = self.state == State::Disabled;
        let (hit_h, raw_knob_d, bar_h) = slider_metrics(self.size);
        let knob_d = if self.knobless { 0.0 } else { raw_knob_d };
        let w = if self.width.is_finite() { self.width.max(knob_d) } else { DEFAULT_WIDTH };
        let b = Binding::new(
            self.value,
            self.range,
            self.step,
            self.keyboard_step,
            knob_d,
            self.knobless,
            self.mixed,
        );
        let frac = b.frac(b.value);
        // Scale fractional shares above 1.0 so CSS Grid always distributes 100% of the
        // travel width even under f32 rounding of `frac + (1.0 - frac)`.
        let lead_share = frac * 2.0;
        let trail_share = (1.0 - frac).max(0.0) * 2.0;
        let track_y = (hit_h - bar_h) * 0.5;
        let knob_y = (hit_h - knob_d) * 0.5;

        let track_span = if self.knobless { 2 } else { 3 };
        let mut track = el()
            .key("track")
            .grid_place(0, track_span, 0, 1)
            .h(bar_h)
            .mt(track_y)
            .radius(bar_h * 0.5)
            .fill(c.layer_03)
            .a11y_hidden();
        if self.mixed || self.knobless {
            track = k.focus_ring_state(track, 2.0, 2.0, self.state == State::Focus);
        }

        let a11y_value = if self.mixed { f64::NAN } else { f64::from(b.value) };
        let mut control = el()
            .key(self.key.clone())
            .role("slider")
            .range_value(a11y_value, b.min64(), b.max64())
            .min_w(knob_d)
            .h(hit_h)
            .motion(k.motion.control);
        control = if self.knobless {
            control.grid_columns(&[
                GridTrack::new(0.0, lead_share),
                GridTrack::new(0.0, trail_share),
            ])
        } else {
            control.grid_columns(&[
                GridTrack::new(0.0, lead_share),
                GridTrack::fixed(knob_d),
                GridTrack::new(0.0, trail_share),
            ])
        };
        control = control.child(track);
        if !self.mixed {
            let mut fill = el()
                .key("fill")
                .grid_place(0, if self.knobless { 1 } else { 2 }, 0, 1)
                .h(bar_h)
                .mt(track_y)
                .radius(bar_h * 0.5)
                .fill(c.bg_accent)
                .a11y_hidden();
            if !self.knobless {
                fill = fill.mr(knob_d * 0.5);
            }
            control = control.child(fill);
            if !self.knobless {
                let knob =
                    knob_visual("knob", knob_d, knob_y, self.state, k).grid_place(1, 1, 0, 1);
                control = control.child(knob);
            }
        }
        control = if self.fill { control.w_full().shrink() } else { control.w(w) };
        if b.kbd_step > 0.0 {
            control = control.range_step(b.kbd_step);
        }
        if let Some(l) = &self.label {
            control = control.label(l.clone());
        }
        if let Some(vt) = self.value_text {
            control = control.a11y_value(vt);
        }
        control = k.disabled_dim(control, disabled);
        if disabled {
            control = control.focusable(false).disabled(true);
        } else {
            control = control.focusable(true).disabled(false);
            if let Some(bind) = self.bind {
                let live = Rc::new(Cell::new(b.value));
                let (change, cancel) = (self.on_change, self.on_cancel);
                if change.is_some() || cancel.is_some() {
                    let (change_drag, cancel_drag, live_drag) =
                        (change.clone(), cancel, Rc::clone(&live));
                    control = bind.drag(
                        control,
                        Rc::new(move |s: &mut Erased, d: &mut Drag, tx: &mut Tx| {
                            handle_drag(
                                b,
                                &live_drag,
                                s,
                                d,
                                tx,
                                change_drag.as_ref(),
                                cancel_drag.as_ref(),
                            );
                        }),
                    );
                }
                if let Some(change) = change {
                    let (f_step, live_step) = (Rc::clone(&change), Rc::clone(&live));
                    control = bind.step(
                        control,
                        Rc::new(move |s: &mut Erased, delta: i32, tx: &mut Tx| {
                            let next = b.step_by(live_step.get(), delta);
                            live_step.set(next);
                            f_step(s, next, true, tx);
                        }),
                    );
                    let (f_limit, live_limit) = (Rc::clone(&change), Rc::clone(&live));
                    control = bind.step_limit(
                        control,
                        Rc::new(move |s: &mut Erased, to_max: bool, tx: &mut Tx| {
                            let next = if to_max { b.max } else { b.min };
                            live_limit.set(next);
                            f_limit(s, next, true, tx);
                        }),
                    );
                    let (f_set, live_set) = (change, live);
                    control = bind.set_value(
                        control,
                        Rc::new(move |s: &mut Erased, target: f64, tx: &mut Tx| {
                            let next = b.value_from_a11y(live_set.get(), target);
                            live_set.set(next);
                            f_set(s, next, true, tx);
                        }),
                    );
                }
            }
        }

        match (self.label, self.hide_label) {
            (Some(l), false) => {
                let mut field = col()
                    .key(format!("{}-field", self.key))
                    .gap(4.0)
                    .items_start()
                    .child(slider_label(l, disabled, k))
                    .child(control);
                if self.fill {
                    field = field.w_full().min_w(knob_d).shrink();
                }
                field
            }
            _ => control,
        }
    }
}

#[cfg(test)]
#[path = "slider_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "slider_mixed_tests.rs"]
mod mixed_tests;

#[cfg(test)]
#[path = "slider_scrub_tests.rs"]
mod scrub_tests;
