//! Accessible range slider control (`role="slider"`) with pointer drag, track jump,
//! Escape/cancel restore, mixed multi-value state, keyboard stepping, and assistive
//! technology actions.
//!
//! Range normalization, step/snap math, drag/cancel handling, RTL mirroring, and WAI-ARIA wiring
//! are delegated to [`crate::headless::Slider`] as the single source of truth.

use std::ops::RangeInclusive;
use std::rc::Rc;

use rune::{El, GridTrack, StateAccess, TextStyle, Tx, TxHandler, col, el, text};

use crate::headless::slider::SliderChangeHandler;
use crate::{ControlSize, Kit, State, headless};

pub(super) const DEFAULT_WIDTH: f32 = 180.0;

pub(super) fn slider_metrics(size: ControlSize) -> (f32, f32, f32) {
    match size {
        ControlSize::Mini => (16.0, 12.0, 3.0),
        ControlSize::Small => (20.0, 14.0, 4.0),
        ControlSize::Regular => (24.0, 18.0, 4.0),
        ControlSize::Large => (28.0, 20.0, 5.0),
        ControlSize::ExtraLarge => (36.0, 24.0, 6.0),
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
        .font(TextStyle { line_height: k.text_size(16.0), ..k.ty.small })
        .color(if disabled { c.text_muted } else { c.text_base })
        .a11y_hidden()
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
    on_change: Option<SliderChangeHandler>,
    on_cancel: Option<TxHandler>,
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
    pub fn on_change_tx<S: 'static>(
        mut self,
        f: impl Fn(&mut S, f32, bool, &mut Tx) + 'static,
    ) -> Self {
        self.on_change = Some(Rc::new(move |s: StateAccess<'_>, v, done, tx: &mut Tx| {
            f(s.downcast::<S>(), v, done, tx);
        }));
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
        self.on_cancel = Some(TxHandler::new(f));
        self
    }

    /// Builds the slider element using semantic tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let disabled = self.state == State::Disabled;
        let (hit_h, raw_knob_d, bar_h) = slider_metrics(self.size);
        let knob_d = if self.knobless { 0.0 } else { raw_knob_d };
        let w = if self.width.is_finite() { self.width.max(knob_d) } else { DEFAULT_WIDTH };

        let mut h = headless::Slider::new(self.key.clone(), self.value)
            .range(self.range)
            .step(self.step)
            .keyboard_step(self.keyboard_step)
            .knob_size(knob_d)
            .knobless(self.knobless)
            .mixed(self.mixed)
            .disabled(disabled);
        let b = h.spec();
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

        let mut visual = el().min_w(knob_d).h(hit_h).motion(k.motion.control);
        visual = if self.knobless {
            visual.grid_columns(&[
                GridTrack::new(0.0, lead_share),
                GridTrack::new(0.0, trail_share),
            ])
        } else {
            visual.grid_columns(&[
                GridTrack::new(0.0, lead_share),
                GridTrack::fixed(knob_d),
                GridTrack::new(0.0, trail_share),
            ])
        };
        visual = visual.child(track);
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
            visual = visual.child(fill);
            if !self.knobless {
                let knob =
                    knob_visual("knob", knob_d, knob_y, self.state, k).grid_place(1, 1, 0, 1);
                visual = visual.child(knob);
            }
        }
        visual = if self.fill { visual.w_full().shrink() } else { visual.w(w) };
        visual = k.disabled_dim(visual, disabled);

        if let Some(l) = &self.label {
            h = h.label(l.clone());
        }
        if let Some(vt) = self.value_text {
            h = h.value_text(vt);
        }
        if let Some(on_change) = self.on_change {
            h = h.on_change_handler(on_change);
        }
        if let Some(on_cancel) = self.on_cancel {
            h = h.on_cancel_handler(on_cancel);
        }
        let control = h.content(visual).build();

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
