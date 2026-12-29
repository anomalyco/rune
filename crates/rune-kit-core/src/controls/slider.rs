//! Accessible range slider control (`role="slider"`) with pointer drag, track jump,
//! Escape/cancel restore, mixed multi-value state, keyboard stepping, and assistive
//! technology actions.
//!
//! Range normalization, step/snap math, drag/cancel handling, RTL mirroring, and WAI-ARIA wiring
//! are delegated to [`crate::headless::Slider`] as the single source of truth.

use std::ops::RangeInclusive;

use rune::{El, GridTrack, TextStyle, Tx, col, el, text};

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

pub(super) fn slider_track(col_span: usize, bar_h: f32, track_y: f32, k: &Kit) -> El {
    el().key("track")
        .grid_place(0, col_span, 0, 1)
        .h(bar_h)
        .mt(track_y)
        .radius(bar_h * 0.5)
        .fill(k.c.layer_03)
        .a11y_hidden()
}

pub(super) fn knob_visual(key: &'static str, knob_d: f32, knob_y: f32, state: State, k: &Kit) -> El {
    let c = &k.c;
    let disabled = state == State::Disabled;
    let knob = el().key(key).size(knob_d, knob_d).mt(knob_y).radius(knob_d * 0.5).border(1.0, c.border_base);
    let knob = k.surface_state(knob, state, c.knob, c.hover, c.pressed, !disabled);
    let knob = k.elevate(knob, &k.elevation.knob);
    let fr = k.focus_ring_metrics();
    k.focus_ring_state(knob, fr.width, fr.offset, state == State::Focus).a11y_hidden()
}

pub(super) fn slider_label(label: String, disabled: bool, k: &Kit) -> El {
    let c = &k.c;
    text(label)
        .key("label")
        .font(TextStyle { line_height: k.text_size(16.0), ..k.ty.small })
        .color(if disabled { c.text_muted } else { c.text_base })
        .a11y_hidden()
}

/// Shared `Kit` presentation chrome for [`Slider`] and [`crate::RangeSlider`].
pub(super) struct SliderChrome {
    pub(super) label: Option<String>,
    pub(super) hide_label: bool,
    pub(super) size: ControlSize,
    pub(super) width: f32,
    pub(super) fill: bool,
    pub(super) state: State,
}

impl SliderChrome {
    pub(super) fn new() -> Self {
        Self {
            label: None,
            hide_label: false,
            size: ControlSize::Regular,
            width: DEFAULT_WIDTH,
            fill: false,
            state: State::Rest,
        }
    }

    pub(super) fn is_disabled(&self) -> bool {
        self.state == State::Disabled
    }

    pub(super) fn resolved_width(&self, knob_d: f32) -> f32 {
        if self.width.is_finite() { self.width.max(knob_d) } else { DEFAULT_WIDTH }
    }

    pub(super) fn size_and_dim(&self, visual: El, w: f32, k: &Kit) -> El {
        let visual = if self.fill { visual.w_full().shrink() } else { visual.w(w) };
        k.disabled_dim(visual, self.is_disabled())
    }

    pub(super) fn wrap_labeled(self, key: &str, knob_d: f32, control: El, k: &Kit) -> El {
        let disabled = self.is_disabled();
        match (self.label, self.hide_label) {
            (Some(l), false) => {
                let mut field = col()
                    .key([key, "-field"].concat())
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

macro_rules! slider_common_setters {
    ($Range:ident, $Size:ident, $State:ident, $Tx:ident) => {
        /// Sets the inclusive minimum and maximum values (default `0.0..=1.0`).
        pub fn range(mut self, range: $Range<f32>) -> Self {
            self.inner = self.inner.range(range);
            self
        }

        /// Sets the quantization step increment. Values `<= 0.0` (the default) drag continuously
        /// and step by 1/20th of the range on keyboard and assistive increment/decrement.
        pub fn step(mut self, step: f32) -> Self {
            self.inner = self.inner.step(step);
            self
        }

        /// Sets the slider's visible and accessible label.
        pub fn label(mut self, label: impl Into<String>) -> Self {
            self.chrome.label = Some(label.into());
            self
        }

        /// Keeps [`Self::label`] for assistive technology without drawing visible label text.
        pub fn hide_label(mut self) -> Self {
            self.chrome.hide_label = true;
            self
        }

        /// Sets the slider's track and knob scale (default [`ControlSize::Regular`]).
        pub fn control_size(mut self, size: $Size) -> Self {
            self.chrome.size = size;
            self
        }

        /// Sets the slider track width in points (default `180.0`). Ignored when [`Self::fill`] is
        /// set.
        pub fn width(mut self, width: f32) -> Self {
            self.chrome.width = width;
            self
        }

        /// Fills the parent's width instead of using [`Self::width`] (taking precedence regardless
        /// of call order), shrinking inside a horizontal row beside a label.
        ///
        /// ```
        /// # use rune_kit_core::{Kit, Slider};
        /// # let k = &Kit::neutral(true);
        /// let el = Slider::new("volume", 0.5).label("Volume").fill().build(k);
        /// # let _ = el;
        /// ```
        pub fn fill(mut self) -> Self {
            self.chrome.fill = true;
            self
        }

        /// Forces a visual state for galleries and stories (`State::Rest` uses live interaction).
        pub fn state(mut self, state: $State) -> Self {
            self.chrome.state = state;
            self
        }

        /// Disables the slider, dimming it and stripping all pointer, keyboard, and assistive
        /// handlers.
        pub fn disabled(mut self, disabled: bool) -> Self {
            if disabled {
                self.chrome.state = $State::Disabled;
            }
            self
        }

        /// Called when an active pointer drag is cancelled (Escape or lost pointer), replacing the
        /// default cancelled-drag restore callback.
        pub fn on_cancel<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
            self.inner = self.inner.on_cancel(f);
            self
        }

        /// [`Self::on_cancel`] with access to the commit transaction [`Tx`].
        pub fn on_cancel_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut $Tx) + 'static) -> Self {
            self.inner = self.inner.on_cancel_tx(f);
            self
        }
    };
}
#[cfg(feature = "extra-widgets")]
pub(super) use slider_common_setters;

/// An accessible range slider control following the WAI-ARIA Slider pattern.
///
/// Supports track click jump, smooth knob drag with grab offset, knobless linear scrub-bar mode
/// ([`Self::knobless`]), Escape or cancelled-drag value restore (or [`Self::on_cancel`]), mixed
/// multi-value state ([`Self::mixed`]), keyboard stepping (Arrows by one step, PageUp/PageDown
/// by ten steps, Home/End to bounds, mirrored in `Direction::Rtl`, with optional independent
/// [`Self::keyboard_step`]), AccessKit `Increment`/`Decrement`/`SetValue`, and disabled state.
///
/// ```
/// # use rune_kit_core::{Kit, Slider};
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
    inner: headless::Slider,
    chrome: SliderChrome,
}

impl Slider {
    /// Creates a slider with element key `key` and current numeric `value`.
    ///
    /// Defaults to range `0.0..=1.0`, continuous drag (`step = 0.0`, 1/20th keyboard step),
    /// `ControlSize::Regular`, and width `180.0` points.
    pub fn new(key: impl Into<String>, value: f32) -> Slider {
        Slider { inner: headless::Slider::new(key, value), chrome: SliderChrome::new() }
    }

    slider_common_setters!(RangeInclusive, ControlSize, State, Tx);

    /// Sets the step increment used for keyboard stepping (Arrows by one step, PageUp/PageDown
    /// by ten steps) and assistive `Increment`/`Decrement` actions, without quantizing pointer
    /// drags or assistive `SetValue`.
    pub fn keyboard_step(mut self, step: f32) -> Self {
        self.inner = self.inner.keyboard_step(step);
        self
    }

    /// Sets the human-readable value text exposed to assistive technology (`aria-valuetext`),
    /// such as `"50%"`, `"1.00×"`, or `"Mixed"`.
    pub fn value_text(mut self, text: impl Into<String>) -> Self {
        self.inner = self.inner.value_text(text);
        self
    }

    /// Renders a knobless linear bar instead of a circular knob, mapping pointer coordinates
    /// linearly over the full `0..width` track with zero grab offset.
    ///
    /// ```
    /// # use rune_kit_core::{Kit, Slider};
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
        self.inner = self.inner.knobless(true);
        self
    }

    /// Shows the slider in a mixed / multi-value state (default `false`), such as an inspector
    /// row editing multiple items with different values.
    pub fn mixed(mut self, mixed: bool) -> Self {
        self.inner = self.inner.mixed(mixed);
        self
    }

    /// Called when the slider's value changes. The reported value is always finite; `done` is
    /// `false` during live pointer drags and `true` on pointer release, cancelled-drag restore
    /// (for non-mixed sliders when [`Self::on_cancel`] is unset), keyboard steps, and assistive
    /// `SetValue`/`Increment`/`Decrement` actions.
    pub fn on_change<S: 'static>(mut self, f: impl Fn(&mut S, f32, bool) + 'static) -> Self {
        self.inner = self.inner.on_change(f);
        self
    }

    /// [`Self::on_change`] with access to the commit transaction [`Tx`].
    pub fn on_change_tx<S: 'static>(mut self, f: impl Fn(&mut S, f32, bool, &mut Tx) + 'static) -> Self {
        self.inner = self.inner.on_change_tx(f);
        self
    }

    /// Builds the slider element using semantic tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        let disabled = self.chrome.is_disabled();
        let knobless = self.inner.is_knobless();
        let mixed = self.inner.is_mixed();
        let (hit_h, raw_knob_d, bar_h) = slider_metrics(self.chrome.size);
        let knob_d = if knobless { 0.0 } else { raw_knob_d };
        let w = self.chrome.resolved_width(knob_d);
        let key = self.inner.key().to_owned();

        let mut h = self.inner.knob_size(knob_d).disabled(disabled);
        let b = h.spec();
        let frac = b.frac(b.value);
        // Scale fractional shares above 1.0 so CSS Grid always distributes 100% of the
        // travel width even under f32 rounding of `frac + (1.0 - frac)`.
        let lead_share = frac * 2.0;
        let trail_share = (1.0 - frac).max(0.0) * 2.0;
        let track_y = (hit_h - bar_h) * 0.5;
        let knob_y = (hit_h - knob_d) * 0.5;

        let mut track = slider_track(if knobless { 2 } else { 3 }, bar_h, track_y, k);
        if mixed || knobless {
            let fr = k.focus_ring_metrics();
            track = k.focus_ring_state(track, fr.width, fr.offset, self.chrome.state == State::Focus);
        }

        let mut visual = el().min_w(knob_d).h(hit_h).motion(k.motion.control);
        visual = if knobless {
            visual.grid_columns(&[GridTrack::new(0.0, lead_share), GridTrack::new(0.0, trail_share)])
        } else {
            visual.grid_columns(&[
                GridTrack::new(0.0, lead_share),
                GridTrack::fixed(knob_d),
                GridTrack::new(0.0, trail_share),
            ])
        };
        visual = visual.child(track);
        if !mixed {
            let mut fill = el()
                .key("fill")
                .grid_place(0, if knobless { 1 } else { 2 }, 0, 1)
                .h(bar_h)
                .mt(track_y)
                .radius(bar_h * 0.5)
                .fill(k.c.bg_accent)
                .a11y_hidden();
            if !knobless {
                fill = fill.mr(knob_d * 0.5);
            }
            visual = visual.child(fill);
            if !knobless {
                let knob = knob_visual("knob", knob_d, knob_y, self.chrome.state, k).grid_place(1, 1, 0, 1);
                visual = visual.child(knob);
            }
        }
        visual = self.chrome.size_and_dim(visual, w, k);

        if let Some(l) = &self.chrome.label {
            h = h.label(l.clone());
        }
        let control = h.content(visual).build();
        self.chrome.wrap_labeled(&key, knob_d, control, k)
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
