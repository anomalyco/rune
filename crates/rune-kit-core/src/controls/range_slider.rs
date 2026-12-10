//! Accessible two-handle range slider control following the WAI-ARIA multi-thumb slider pattern.
//!
//! Draws a shared track, an accent fill spanning between the low and high knob centres, and two
//! focusable `role("slider")` handles (`"{key}-low"` and `"{key}-high"`) inside a `role("group")`
//! container. Behavioural state, gap/step/snap math, drag/cancel restore (including
//! [`RangeSlider::on_cancel`] and [`RangeSlider::on_cancel_tx`]), RTL mirroring, and WAI-ARIA
//! wiring are delegated to [`crate::headless::RangeSlider`] as the single source of truth.

use std::ops::RangeInclusive;

use rune::{El, GridTrack, Tx, el, row};

use super::slider::{SliderChrome, knob_visual, slider_common_setters, slider_metrics, slider_track};
pub use crate::headless::RangeHandle;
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
/// # use rune_kit_core::{ControlSize, Kit, RangeHandle, RangeSlider};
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
    inner: headless::RangeSlider,
    chrome: SliderChrome,
}

impl RangeSlider {
    /// Creates a range slider with element key `key` and current `(low, high)` values.
    ///
    /// Defaults to range `0.0..=1.0`, continuous drag (`step = 0.0`, 1/20th keyboard step),
    /// `min_gap = 0.0` (handles may meet), `ControlSize::Regular`, and width `180.0` points.
    pub fn new(key: impl Into<String>, low: f32, high: f32) -> RangeSlider {
        RangeSlider { inner: headless::RangeSlider::new(key, low, high), chrome: SliderChrome::new() }
    }

    slider_common_setters!(RangeInclusive, ControlSize, State, Tx);

    /// Sets the minimum separation kept between the low and high handles (default `0.0`, which
    /// lets the handles meet). Negative or non-finite values are treated as `0.0`; values larger
    /// than the range span clamp to the span.
    pub fn min_gap(mut self, gap: f32) -> Self {
        self.inner = self.inner.min_gap(gap);
        self
    }

    /// Sets the accessible name of the low handle (`"{key}-low"`). Defaults to `"Minimum"`.
    pub fn low_label(mut self, label: impl Into<String>) -> Self {
        self.inner = self.inner.low_label(label);
        self
    }

    /// Sets the accessible name of the high handle (`"{key}-high"`). Defaults to `"Maximum"`.
    pub fn high_label(mut self, label: impl Into<String>) -> Self {
        self.inner = self.inner.high_label(label);
        self
    }

    /// Sets the human-readable value text exposed to assistive technology (`aria-valuetext`)
    /// on the low handle.
    pub fn low_value_text(mut self, text: impl Into<String>) -> Self {
        self.inner = self.inner.low_value_text(text);
        self
    }

    /// Sets the human-readable value text exposed to assistive technology (`aria-valuetext`)
    /// on the high handle.
    pub fn high_value_text(mut self, text: impl Into<String>) -> Self {
        self.inner = self.inner.high_value_text(text);
        self
    }

    /// Called when either handle's value changes: `done` is `false` during live pointer drags
    /// and `true` on pointer release, cancelled-drag restore (when [`Self::on_cancel`] is unset),
    /// keyboard steps, and assistive `SetValue`/`Increment`/`Decrement` actions.
    pub fn on_change<S: 'static>(mut self, f: impl Fn(&mut S, RangeHandle, f32, bool) + 'static) -> Self {
        self.inner = self.inner.on_change(f);
        self
    }

    /// [`Self::on_change`] with access to the commit transaction [`Tx`].
    pub fn on_change_tx<S: 'static>(mut self, f: impl Fn(&mut S, RangeHandle, f32, bool, &mut Tx) + 'static) -> Self {
        self.inner = self.inner.on_change_tx(f);
        self
    }

    /// Builds the range slider element using semantic tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        let disabled = self.chrome.is_disabled();
        let (hit_h, knob_d, bar_h) = slider_metrics(self.chrome.size);
        let half_knob = knob_d * 0.5;
        let w = self.chrome.resolved_width(knob_d);
        let key = self.inner.key().to_owned();

        let mut h = self.inner.knob_size(knob_d).fallback_width(w).disabled(disabled);
        let b = h.spec();
        let fl = b.frac(b.low);
        let fh = b.frac(b.high);
        let mid = 0.5 * (fl + fh);
        let track_y = (hit_h - bar_h) * 0.5;
        let knob_y = (hit_h - knob_d) * 0.5;

        // Normalize fractional shares to sum to 2.0 (> 1.0) so CSS Grid always distributes 100%
        // of the flexible travel width even under f32 rounding or small `mid`.
        let (lo_before, lo_after) =
            if mid > 0.0 { ((fl / mid) * 2.0, ((mid - fl).max(0.0) / mid) * 2.0) } else { (0.0, 2.0) };
        let hi_rem = (1.0 - mid).max(0.0);
        let (hi_before, hi_after) = if hi_rem > 0.0 {
            (((fh - mid).max(0.0) / hi_rem) * 2.0, ((1.0 - fh).max(0.0) / hi_rem) * 2.0)
        } else {
            (2.0, 0.0)
        };

        let track = slider_track(4, bar_h, track_y, k);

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
                el().key("fill")
                    .grid_place(1, 1, 0, 1)
                    .h(bar_h)
                    .mt(track_y)
                    .radius(bar_h * 0.5)
                    .fill(k.c.bg_accent)
                    .a11y_hidden(),
            );

        let handle_visual = |col: usize,
                             before: f32,
                             after: f32,
                             anchor_key: &'static str,
                             knob_key: &'static str,
                             justify_end: bool| {
            let mut anchor = row().key(anchor_key).grid_place(1, 1, 0, 1).h(hit_h).a11y_hidden().child(knob_visual(
                knob_key,
                knob_d,
                knob_y,
                self.chrome.state,
                k,
            ));
            if justify_end {
                anchor = anchor.justify_end();
            }
            el().grid_place(col, 2, 0, 1)
                .grid_columns(&[GridTrack::new(0.0, before), GridTrack::fixed(half_knob), GridTrack::new(0.0, after)])
                .h(hit_h)
                .child(anchor)
        };
        let low_visual = handle_visual(0, lo_before, lo_after, "low-anchor", "low-knob", false);
        let high_visual = handle_visual(2, hi_before, hi_after, "high-anchor", "high-knob", true);

        let container = self.chrome.size_and_dim(
            el().grid_columns(&[
                GridTrack::fixed(half_knob),
                GridTrack::new(0.0, mid * 2.0),
                GridTrack::new(0.0, (1.0 - mid).max(0.0) * 2.0),
                GridTrack::fixed(half_knob),
            ])
            .min_w(knob_d)
            .h(hit_h)
            .motion(k.motion.control)
            .child(track)
            .child(fill_track),
            w,
            k,
        );

        if let Some(l) = &self.chrome.label {
            h = h.label(l.clone());
        }
        let control = h.container(container).low_handle(low_visual).high_handle(high_visual).build();
        self.chrome.wrap_labeled(&key, knob_d, control, k)
    }
}

#[cfg(test)]
#[path = "range_slider_tests.rs"]
mod tests;
