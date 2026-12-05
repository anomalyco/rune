//! Accessible two-handle range slider control following the WAI-ARIA multi-thumb slider pattern.
//!
//! Draws a shared track, an accent fill spanning between the low and high knob centres, and two
//! focusable `role("slider")` handles (`"{key}-low"` and `"{key}-high"`) inside a `role("group")`
//! container. Behavioural state, gap/step/snap math, drag/cancel restore (including
//! [`RangeSlider::on_cancel`] and [`RangeSlider::on_cancel_tx`]), RTL mirroring, and WAI-ARIA
//! wiring are delegated to [`crate::headless::RangeSlider`] as the single source of truth.

use std::ops::RangeInclusive;
use std::rc::Rc;

use rune::{El, GridTrack, StateAccess, Tx, TxHandler, col, el, row};

use super::slider::{DEFAULT_WIDTH, knob_visual, slider_label, slider_metrics};
pub use crate::headless::RangeHandle;
use crate::headless::slider::RangeSliderChangeHandler;
use crate::{ControlSize, Kit, State, headless};

/// An accessible two-handle range slider control following the WAI-ARIA multi-thumb slider pattern.
///
/// Shares [`crate::Slider`]'s track, fill colour, knob styling, and size metrics. The accent fill
/// spans from the low knob centre to the high knob centre, and each handle owns its half of the
/// rail up to the midpoint between the two knobs. Each handle is its own focusable
/// `role("slider")` keyed `"{key}-low"` and `"{key}-high"`, nested inside a `role("group")`
/// element keyed `"{key}"`.
///
/// ```
/// # use rune_kit::{ControlSize, Kit, RangeHandle, RangeSlider};
/// # struct App { low: f32, high: f32 }
/// # let s = App { low: 2.0, high: 98.0 };
/// # let k = &Kit::neutral(true);
/// let el = RangeSlider::new("clip", s.low, s.high)
///     .range(0.0..=100.0)
///     .step(0.1)
///     .min_gap(0.5)
///     .label("Clip")
///     .low_label("Low clip")
///     .high_label("High clip")
///     .low_value_text(format!("{:.1}%", s.low))
///     .high_value_text(format!("{:.1}%", s.high))
///     .control_size(ControlSize::Small)
///     .width(240.0)
///     .on_change(|app: &mut App, handle, value, done| {
///         match handle {
///             RangeHandle::Low => app.low = value,
///             RangeHandle::High => app.high = value,
///         }
///         let _ = done;
///     })
///     .build(k);
/// # let _ = el;
/// ```
pub struct RangeSlider {
    key: String,
    low: f32,
    high: f32,
    range: RangeInclusive<f32>,
    step: f32,
    min_gap: f32,
    label: Option<String>,
    hide_label: bool,
    low_label: Option<String>,
    high_label: Option<String>,
    low_value_text: Option<String>,
    high_value_text: Option<String>,
    size: ControlSize,
    width: f32,
    fill: bool,
    state: State,
    on_change: Option<RangeSliderChangeHandler>,
    on_cancel: Option<TxHandler>,
}

impl RangeSlider {
    /// Creates a range slider with element key `key` and current `(low, high)` values.
    ///
    /// Defaults to range `0.0..=1.0`, continuous drag (`step = 0.0`, 1/20th keyboard step),
    /// `min_gap = 0.0` (handles may meet), `ControlSize::Regular`, and width `180.0` points.
    pub fn new(key: impl Into<String>, low: f32, high: f32) -> RangeSlider {
        RangeSlider {
            key: key.into(),
            low,
            high,
            range: 0.0..=1.0,
            step: 0.0,
            min_gap: 0.0,
            label: None,
            hide_label: false,
            low_label: None,
            high_label: None,
            low_value_text: None,
            high_value_text: None,
            size: ControlSize::Regular,
            width: DEFAULT_WIDTH,
            fill: false,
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

    /// Sets the step increment. Values `<= 0.0` (the default) drag continuously and step by
    /// 1/20th of the range on keyboard and assistive increment/decrement.
    pub fn step(mut self, step: f32) -> Self {
        self.step = step;
        self
    }

    /// Sets the minimum separation kept between the low and high handles (default `0.0`, which
    /// lets the handles meet). Negative or non-finite values are treated as `0.0`; values larger
    /// than the range span clamp to the span.
    pub fn min_gap(mut self, gap: f32) -> Self {
        self.min_gap = gap;
        self
    }

    /// Sets the group's visible and accessible label.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Keeps [`Self::label`] on the outer `group` for assistive technology without drawing
    /// visible label text.
    pub fn hide_label(mut self) -> Self {
        self.hide_label = true;
        self
    }

    /// Sets the accessible name of the low handle (`"{key}-low"`). Defaults to `"Minimum"`.
    pub fn low_label(mut self, label: impl Into<String>) -> Self {
        self.low_label = Some(label.into());
        self
    }

    /// Sets the accessible name of the high handle (`"{key}-high"`). Defaults to `"Maximum"`.
    pub fn high_label(mut self, label: impl Into<String>) -> Self {
        self.high_label = Some(label.into());
        self
    }

    /// Sets the human-readable value text exposed to assistive technology (`aria-valuetext`)
    /// on the low handle.
    pub fn low_value_text(mut self, text: impl Into<String>) -> Self {
        self.low_value_text = Some(text.into());
        self
    }

    /// Sets the human-readable value text exposed to assistive technology (`aria-valuetext`)
    /// on the high handle.
    pub fn high_value_text(mut self, text: impl Into<String>) -> Self {
        self.high_value_text = Some(text.into());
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
    /// call order), shrinking inside a horizontal row beside a label down to the knob diameter.
    pub fn fill(mut self) -> Self {
        self.fill = true;
        self
    }

    crate::controls::state_setters!(
        state;
        /// Forces a visual state for galleries and stories (`State::Rest` uses live interaction).
        ;
        /// Disables both handles, dimming the slider and stripping all pointer, keyboard, and
        /// assistive handlers.
    );

    /// Called when either handle's value changes: `done` is `false` during live pointer drags
    /// and `true` on pointer release, cancelled-drag restore (when [`Self::on_cancel`] is unset),
    /// keyboard steps, and assistive `SetValue`/`Increment`/`Decrement` actions.
    pub fn on_change<S: 'static>(
        self,
        f: impl Fn(&mut S, RangeHandle, f32, bool) + 'static,
    ) -> Self {
        self.on_change_tx(move |s: &mut S, handle, value, done, _| f(s, handle, value, done))
    }

    /// [`Self::on_change`] with access to the commit transaction [`Tx`].
    pub fn on_change_tx<S: 'static>(
        mut self,
        f: impl Fn(&mut S, RangeHandle, f32, bool, &mut Tx) + 'static,
    ) -> Self {
        self.on_change = Some(Rc::new(
            move |s: StateAccess<'_>, handle, v, done, tx: &mut Tx| {
                f(s.downcast::<S>(), handle, v, done, tx);
            },
        ));
        self
    }

    /// Called when an active pointer drag on either handle is cancelled (Escape or lost pointer),
    /// replacing the cancelled-drag `on_change(handle, pre, true)` call.
    ///
    /// When unset, cancelled drags keep calling `on_change(handle, pre, true)` to restore the
    /// pre-drag value.
    pub fn on_cancel<S: 'static>(self, f: impl Fn(&mut S) + 'static) -> Self {
        self.on_cancel_tx(move |s: &mut S, _| f(s))
    }

    /// [`Self::on_cancel`] with access to the commit transaction [`Tx`].
    pub fn on_cancel_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_cancel = Some(TxHandler::new(f));
        self
    }

    /// Builds the range slider element using semantic tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let disabled = self.state == State::Disabled;
        let (hit_h, knob_d, bar_h) = slider_metrics(self.size);
        let half_knob = knob_d * 0.5;
        let w = if self.width.is_finite() { self.width.max(knob_d) } else { DEFAULT_WIDTH };

        let mut h = headless::RangeSlider::new(self.key.clone(), self.low, self.high)
            .range(self.range)
            .step(self.step)
            .min_gap(self.min_gap)
            .knob_size(knob_d)
            .fallback_width(w)
            .disabled(disabled);
        let b = h.spec();
        let fl = b.frac(b.low);
        let fh = b.frac(b.high);
        let mid = 0.5 * (fl + fh);
        let track_y = (hit_h - bar_h) * 0.5;
        let knob_y = (hit_h - knob_d) * 0.5;

        // Normalize fractional shares to sum to 2.0 (> 1.0) so CSS Grid always distributes 100%
        // of the flexible travel width even under f32 rounding or small `mid`.
        let (lo_before, lo_after) = if mid > 0.0 {
            ((fl / mid) * 2.0, ((mid - fl).max(0.0) / mid) * 2.0)
        } else {
            (0.0, 2.0)
        };
        let hi_rem = (1.0 - mid).max(0.0);
        let (hi_before, hi_after) = if hi_rem > 0.0 {
            (((fh - mid).max(0.0) / hi_rem) * 2.0, ((1.0 - fh).max(0.0) / hi_rem) * 2.0)
        } else {
            (2.0, 0.0)
        };

        let track = el()
            .key("track")
            .grid_place(0, 4, 0, 1)
            .h(bar_h)
            .mt(track_y)
            .radius(bar_h * 0.5)
            .fill(c.layer_03)
            .a11y_hidden();

        let fill_track = el()
            .key("fill-track")
            .grid_place(1, 2, 0, 1)
            .h(hit_h)
            .grid_columns(&[
                GridTrack::new(0.0, fl * 2.0),
                GridTrack::new(0.0, (fh - fl).max(0.0) * 2.0),
                GridTrack::new(0.0, (1.0 - fh).max(0.0) * 2.0),
            ])
            .a11y_hidden()
            .child(
                el()
                    .key("fill")
                    .grid_place(1, 1, 0, 1)
                    .h(bar_h)
                    .mt(track_y)
                    .radius(bar_h * 0.5)
                    .fill(c.bg_accent)
                    .a11y_hidden(),
            );

        let low_knob = knob_visual("low-knob", knob_d, knob_y, self.state, k);
        let high_knob = knob_visual("high-knob", knob_d, knob_y, self.state, k);

        let low_visual = el()
            .grid_place(0, 2, 0, 1)
            .grid_columns(&[
                GridTrack::new(0.0, lo_before),
                GridTrack::fixed(half_knob),
                GridTrack::new(0.0, lo_after),
            ])
            .h(hit_h)
            .child(
                row()
                    .key("low-anchor")
                    .grid_place(1, 1, 0, 1)
                    .h(hit_h)
                    .a11y_hidden()
                    .child(low_knob),
            );

        let high_visual = el()
            .grid_place(2, 2, 0, 1)
            .grid_columns(&[
                GridTrack::new(0.0, hi_before),
                GridTrack::fixed(half_knob),
                GridTrack::new(0.0, hi_after),
            ])
            .h(hit_h)
            .child(
                row()
                    .key("high-anchor")
                    .justify_end()
                    .grid_place(1, 1, 0, 1)
                    .h(hit_h)
                    .a11y_hidden()
                    .child(high_knob),
            );

        let mut container = el()
            .grid_columns(&[
                GridTrack::fixed(half_knob),
                GridTrack::new(0.0, mid * 2.0),
                GridTrack::new(0.0, (1.0 - mid).max(0.0) * 2.0),
                GridTrack::fixed(half_knob),
            ])
            .min_w(knob_d)
            .h(hit_h)
            .motion(k.motion.control)
            .child(track)
            .child(fill_track);
        container = if self.fill { container.w_full().shrink() } else { container.w(w) };
        container = k.disabled_dim(container, disabled);

        if let Some(l) = &self.label {
            h = h.label(l.clone());
        }
        if let Some(l) = self.low_label {
            h = h.low_label(l);
        }
        if let Some(l) = self.high_label {
            h = h.high_label(l);
        }
        if let Some(vt) = self.low_value_text {
            h = h.low_value_text(vt);
        }
        if let Some(vt) = self.high_value_text {
            h = h.high_value_text(vt);
        }
        if let Some(on_change) = self.on_change {
            h = h.on_change_handler(on_change);
        }
        if let Some(on_cancel) = self.on_cancel {
            h = h.on_cancel_handler(on_cancel);
        }
        let control = h.container(container).low_handle(low_visual).high_handle(high_visual).build();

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
#[path = "range_slider_tests.rs"]
mod tests;
