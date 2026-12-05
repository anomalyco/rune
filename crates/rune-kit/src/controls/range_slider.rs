//! Accessible two-handle range slider control following the WAI-ARIA multi-thumb slider pattern.
//!
//! Draws a shared track, an accent fill spanning between the low and high knob centres, and two
//! focusable `role("slider")` handles (`"{key}-low"` and `"{key}-high"`) inside a `role("group")`
//! container. Supports midpoint-split pointer targeting, grab-offset knob drags, track-click jump,
//! minimum handle gap enforcement, Escape/cancel restore (or [`RangeSlider::on_cancel`]),
//! keyboard stepping (mirrored in RTL), AccessKit `Increment`/`Decrement`/`SetValue`,
//! responsive `.fill()` layout, and disabled state.

use std::cell::Cell;
use std::ops::RangeInclusive;
use std::rc::Rc;

use rune::{Direction, Drag, El, GridTrack, Live, Phase, Tx, col, el, row};

use super::slider::{
    DEFAULT_WIDTH, KNOB_GRAB_SLOP, SliderBind, knob_visual, normalize_range, slider_label,
    slider_metrics,
};
use crate::controls::erased::{Erased, TxFn, Typed, downcast_state};
use crate::{ControlSize, Kit, State};

/// Identifies which handle of a [`RangeSlider`] moved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RangeHandle {
    /// The lower (start) handle.
    Low,
    /// The upper (end) handle.
    High,
}

/// Normalized range, gap, step and geometry values shared by the range slider's input handlers.
#[derive(Clone, Copy, Debug)]
struct RangeBinding {
    low: f32,
    high: f32,
    min: f32,
    max: f32,
    gap: f64,
    explicit_step: Option<f64>,
    kbd_step: f64,
    knob: f32,
    fallback_w: f32,
}

impl RangeBinding {
    fn new(
        low: f32,
        high: f32,
        range: RangeInclusive<f32>,
        step: f32,
        min_gap: f32,
        knob: f32,
        fallback_w: f32,
    ) -> RangeBinding {
        let (min, max) = normalize_range(range);
        let min64 = f64::from(min);
        let max64 = f64::from(max);
        let span = max64 - min64;
        let gap = if min_gap.is_finite() && min_gap > 0.0 { f64::from(min_gap).min(span) } else { 0.0 };
        let explicit_step = (step > 0.0 && step.is_finite()).then(|| f64::from(step));
        let kbd_step = explicit_step.unwrap_or_else(|| if span > 0.0 { span / 20.0 } else { 0.0 });
        let mut lo = if low.is_nan() { min } else { low.clamp(min, max) };
        let mut hi = if high.is_nan() { max } else { high.clamp(min, max) };
        if f64::from(hi) - f64::from(lo) < gap {
            hi = (f64::from(lo) + gap).min(max64) as f32;
            lo = (f64::from(hi) - gap).max(min64) as f32;
        }
        lo = lo.clamp(min, max);
        hi = hi.clamp(lo, max);
        RangeBinding { low: lo, high: hi, min, max, gap, explicit_step, kbd_step, knob, fallback_w }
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

    fn bounds(self, handle: RangeHandle, low: f32, high: f32) -> (f64, f64) {
        let (min64, max64) = (self.min64(), self.max64());
        match handle {
            RangeHandle::Low => (min64, (f64::from(high) - self.gap).clamp(min64, max64)),
            RangeHandle::High => ((f64::from(low) + self.gap).clamp(min64, max64), max64),
        }
    }

    fn snap_in(self, target: f64, bound_min: f64, bound_max: f64) -> f32 {
        let lo = bound_min.min(bound_max);
        let hi = bound_max.max(bound_min);
        let lo_f = (lo as f32).clamp(self.min, self.max);
        let hi_f = (hi as f32).clamp(lo_f, self.max);
        let clamped = target.clamp(lo, hi);
        let snapped = match self.explicit_step {
            Some(step) if step > 0.0 => {
                let min64 = self.min64();
                let n = ((clamped - min64) / step).round();
                if !n.is_finite() {
                    (clamped as f32).clamp(lo_f, hi_f)
                } else {
                    let cand = (min64 + n * step).clamp(min64, self.max64()) as f32;
                    if cand > hi_f {
                        let down = (min64 + (n - 1.0) * step).clamp(min64, self.max64()) as f32;
                        if down >= lo_f && down <= hi_f { down } else { hi_f }
                    } else if cand < lo_f {
                        let up = (min64 + (n + 1.0) * step).clamp(min64, self.max64()) as f32;
                        if up >= lo_f && up <= hi_f { up } else { lo_f }
                    } else {
                        cand
                    }
                }
            }
            _ => (clamped as f32).clamp(lo_f, hi_f),
        };
        snapped.clamp(lo_f, hi_f)
    }

    fn value_from_frac(self, frac: f32, bound_min: f64, bound_max: f64) -> f32 {
        let f = f64::from(frac.clamp(0.0, 1.0));
        self.snap_in(self.min64() + f * self.span64(), bound_min, bound_max)
    }

    fn step_by(self, handle: RangeHandle, low: f32, high: f32, delta: i32) -> f32 {
        let (bound_min, bound_max) = self.bounds(handle, low, high);
        if self.span64() <= 0.0 || self.kbd_step <= 0.0 {
            return match handle {
                RangeHandle::Low => low,
                RangeHandle::High => high,
            };
        }
        let current = match handle {
            RangeHandle::Low => low,
            RangeHandle::High => high,
        };
        self.snap_in(f64::from(current) + f64::from(delta) * self.kbd_step, bound_min, bound_max)
    }

    fn limit_for(self, handle: RangeHandle, low: f32, high: f32, to_max: bool) -> f32 {
        let (bound_min, bound_max) = self.bounds(handle, low, high);
        match (handle, to_max) {
            (RangeHandle::Low, false) => self.min,
            (RangeHandle::Low, true) => self.snap_in(bound_max, bound_min, bound_max),
            (RangeHandle::High, false) => self.snap_in(bound_min, bound_min, bound_max),
            (RangeHandle::High, true) => self.max,
        }
    }

    fn value_from_a11y(self, handle: RangeHandle, low: f32, high: f32, target: f64) -> f32 {
        let current = match handle {
            RangeHandle::Low => low,
            RangeHandle::High => high,
        };
        if !target.is_finite() {
            return current;
        }
        let (bound_min, bound_max) = self.bounds(handle, low, high);
        self.snap_in(target, bound_min, bound_max)
    }
}

type ChangeFn = Rc<dyn Fn(&mut Erased, RangeHandle, f32, bool, &mut Tx)>;

const MIXED_STATE: &str = "RangeSlider: on_change and on_cancel must take the same state type";

#[allow(clippy::too_many_arguments)]
fn handle_drag(
    b: RangeBinding,
    handle: RangeHandle,
    rail_rect: &Live<[f32; 4]>,
    live_low: &Cell<f32>,
    live_high: &Cell<f32>,
    s: &mut Erased,
    d: &mut Drag,
    tx: &mut Tx,
    on_change: Option<&ChangeFn>,
    on_cancel: Option<&TxFn>,
) {
    let rtl = d.direction() == Direction::Rtl;
    let [rx, _, rw, rh] = rail_rect.get();
    let (rail_w, start_lx, cur_lx) = if rw > 0.0 && rw.is_finite() {
        let scale = if d.h > 0.0 && rh > 0.0 && rh.is_finite() { rh / d.h } else { 1.0 };
        let rail_w = (rw / scale).max(b.knob);
        let wx = d.window_point()[0];
        let start_phys = (wx - d.dx - rx) / scale;
        let cur_phys = (wx - rx) / scale;
        let start_lx = if rtl { rail_w - start_phys } else { start_phys };
        let cur_lx = if rtl { rail_w - cur_phys } else { cur_phys };
        (rail_w, start_lx, cur_lx)
    } else {
        // Fallback when dragged before the first paint populates `rail_rect`.
        // `d.w` holds the side's width at press time so a side resizing mid-drag never shifts
        // subsequent move samples.
        let rail_w = b.fallback_w.max(d.w).max(b.knob);
        let start_lx = match (handle, rtl) {
            (RangeHandle::Low, false) => d.start_x,
            (RangeHandle::High, false) => (rail_w - d.w) + d.start_x,
            (RangeHandle::Low, true) => d.w - d.start_x,
            (RangeHandle::High, true) => rail_w - d.start_x,
        };
        let cur_lx = if rtl { start_lx - d.dx } else { start_lx + d.dx };
        (rail_w, start_lx, cur_lx)
    };
    let travel = (rail_w - b.knob).max(0.0);
    let (bound_min, bound_max) = b.bounds(handle, live_low.get(), live_high.get());
    let to_value = |lx: f32| {
        let frac = if travel > 0.0 { ((lx - b.knob * 0.5) / travel).clamp(0.0, 1.0) } else { 0.0 };
        b.value_from_frac(frac, bound_min, bound_max)
    };
    let grab_offset = |pre_value: f32| {
        let knob_center = b.knob * 0.5 + b.frac(pre_value) * travel;
        if (start_lx - knob_center).abs() <= b.knob * 0.5 + KNOB_GRAB_SLOP {
            start_lx - knob_center
        } else {
            0.0
        }
    };
    let (live, pre) = match handle {
        RangeHandle::Low => (live_low, live_low.get()),
        RangeHandle::High => (live_high, live_high.get()),
    };
    match d.phase {
        Phase::Down => {
            d.data = pre;
            let knob_center = b.knob * 0.5 + b.frac(pre) * travel;
            if (start_lx - knob_center).abs() > b.knob * 0.5 + KNOB_GRAB_SLOP {
                let next = to_value(cur_lx);
                live.set(next);
                if let Some(f) = on_change {
                    f(s, handle, next, false, tx);
                }
            }
        }
        Phase::Move => {
            let grab = grab_offset(d.data);
            let next = to_value(cur_lx - grab);
            live.set(next);
            tx.instant();
            if let Some(f) = on_change {
                f(s, handle, next, false, tx);
            }
        }
        Phase::Up => {
            if d.cancelled() {
                live.set(d.data);
                if let Some(cancel) = on_cancel {
                    cancel(s, tx);
                } else if let Some(f) = on_change {
                    f(s, handle, d.data, true, tx);
                }
            } else {
                let grab = grab_offset(d.data);
                let next = to_value(cur_lx - grab);
                live.set(next);
                if let Some(f) = on_change {
                    f(s, handle, next, true, tx);
                }
            }
        }
    }
}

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
    on_change: Option<ChangeFn>,
    on_cancel: Option<TxFn>,
    bind: Option<Rc<dyn SliderBind>>,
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
            bind: None,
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
    /// and `true` on pointer release, cancelled-drag restore (when [`Self::on_cancel`] is
    /// unset), keyboard steps, and assistive `SetValue`/`Increment`/`Decrement` actions.
    pub fn on_change<S: 'static>(self, f: impl Fn(&mut S, RangeHandle, f32, bool) + 'static) -> Self {
        self.on_change_tx(move |s: &mut S, handle, value, done, _| f(s, handle, value, done))
    }

    /// [`Self::on_change`] with access to the commit transaction [`Tx`].
    pub fn on_change_tx<S: 'static>(
        mut self,
        f: impl Fn(&mut S, RangeHandle, f32, bool, &mut Tx) + 'static,
    ) -> Self {
        self.on_change = Some(Rc::new(move |s: &mut Erased, handle, v, done, tx: &mut Tx| {
            f(downcast_state::<S>(s, MIXED_STATE), handle, v, done, tx);
        }));
        self.bind = Some(Rc::new(Typed::<S>::new()));
        self
    }

    /// Called when an active pointer drag on either handle is cancelled (Escape, lost pointer, or
    /// cancelled touch), replacing the cancelled-drag `on_change(handle, pre, true)` call.
    ///
    /// When unset, cancelled drags continue calling `on_change(handle, pre, true)`.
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

    /// Builds the range slider element using semantic tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let disabled = self.state == State::Disabled;
        let (hit_h, knob_d, bar_h) = slider_metrics(self.size);
        let half_knob = knob_d * 0.5;
        let w = if self.width.is_finite() { self.width.max(knob_d) } else { DEFAULT_WIDTH };
        let b = RangeBinding::new(self.low, self.high, self.range, self.step, self.min_gap, knob_d, w);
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

        let (low_min, low_max) = b.bounds(RangeHandle::Low, b.low, b.high);
        let (high_min, high_max) = b.bounds(RangeHandle::High, b.low, b.high);
        let low_name = self.low_label.unwrap_or_else(|| "Minimum".to_owned());
        let high_name = self.high_label.unwrap_or_else(|| "Maximum".to_owned());

        let mut low_el = el()
            .key(format!("{}-low", self.key))
            .role("slider")
            .label(low_name)
            .range_value(f64::from(b.low), low_min, low_max)
            .grid_place(0, 2, 0, 1)
            .grid_columns(&[
                GridTrack::new(0.0, lo_before),
                GridTrack::fixed(half_knob),
                GridTrack::new(0.0, lo_after),
            ])
            .h(hit_h)
            .child(row().key("low-anchor").grid_place(1, 1, 0, 1).h(hit_h).a11y_hidden().child(low_knob));

        let mut high_el = el()
            .key(format!("{}-high", self.key))
            .role("slider")
            .label(high_name)
            .range_value(f64::from(b.high), high_min, high_max)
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

        if b.kbd_step > 0.0 {
            low_el = low_el.range_step(b.kbd_step);
            high_el = high_el.range_step(b.kbd_step);
        }
        if let Some(vt) = self.low_value_text {
            low_el = low_el.a11y_value(vt);
        }
        if let Some(vt) = self.high_value_text {
            high_el = high_el.a11y_value(vt);
        }

        let rail_rect = (!disabled && self.bind.is_some()).then(|| Live::new([0.0_f32; 4]));
        if disabled {
            low_el = low_el.focusable(false).disabled(true);
            high_el = high_el.focusable(false).disabled(true);
        } else {
            low_el = low_el.focusable(true).disabled(false);
            high_el = high_el.focusable(true).disabled(false);
            if let (Some(bind), Some(rect)) = (self.bind, rail_rect.as_ref()) {
                let live_low = Rc::new(Cell::new(b.low));
                let live_high = Rc::new(Cell::new(b.high));
                let (change, cancel) = (self.on_change, self.on_cancel);
                let attach = |mut el: El, handle: RangeHandle| -> El {
                    if change.is_some() || cancel.is_some() {
                        let (change_drag, cancel_drag, rect_drag, lo_drag, hi_drag) = (
                            change.clone(),
                            cancel.clone(),
                            rect.clone(),
                            Rc::clone(&live_low),
                            Rc::clone(&live_high),
                        );
                        el = bind.drag(
                            el,
                            Rc::new(move |s: &mut Erased, d: &mut Drag, tx: &mut Tx| {
                                handle_drag(
                                    b,
                                    handle,
                                    &rect_drag,
                                    &lo_drag,
                                    &hi_drag,
                                    s,
                                    d,
                                    tx,
                                    change_drag.as_ref(),
                                    cancel_drag.as_ref(),
                                );
                            }),
                        );
                    }
                    if let Some(change) = &change {
                        let (f_step, lo_step, hi_step) =
                            (Rc::clone(change), Rc::clone(&live_low), Rc::clone(&live_high));
                        el = bind.step(
                            el,
                            Rc::new(move |s: &mut Erased, delta: i32, tx: &mut Tx| {
                                let next = b.step_by(handle, lo_step.get(), hi_step.get(), delta);
                                match handle {
                                    RangeHandle::Low => lo_step.set(next),
                                    RangeHandle::High => hi_step.set(next),
                                }
                                f_step(s, handle, next, true, tx);
                            }),
                        );
                        let (f_limit, lo_limit, hi_limit) =
                            (Rc::clone(change), Rc::clone(&live_low), Rc::clone(&live_high));
                        el = bind.step_limit(
                            el,
                            Rc::new(move |s: &mut Erased, to_max: bool, tx: &mut Tx| {
                                let next =
                                    b.limit_for(handle, lo_limit.get(), hi_limit.get(), to_max);
                                match handle {
                                    RangeHandle::Low => lo_limit.set(next),
                                    RangeHandle::High => hi_limit.set(next),
                                }
                                f_limit(s, handle, next, true, tx);
                            }),
                        );
                        let (f_set, lo_set, hi_set) =
                            (Rc::clone(change), Rc::clone(&live_low), Rc::clone(&live_high));
                        el = bind.set_value(
                            el,
                            Rc::new(move |s: &mut Erased, target: f64, tx: &mut Tx| {
                                let next =
                                    b.value_from_a11y(handle, lo_set.get(), hi_set.get(), target);
                                match handle {
                                    RangeHandle::Low => lo_set.set(next),
                                    RangeHandle::High => hi_set.set(next),
                                }
                                f_set(s, handle, next, true, tx);
                            }),
                        );
                    }
                    el
                };
                (low_el, high_el) =
                    (attach(low_el, RangeHandle::Low), attach(high_el, RangeHandle::High));
            }
        }

        let mut control = el()
            .key(self.key.clone())
            .role("group")
            .grid_columns(&[
                GridTrack::fixed(half_knob),
                GridTrack::new(0.0, mid * 2.0),
                GridTrack::new(0.0, (1.0 - mid).max(0.0) * 2.0),
                GridTrack::fixed(half_knob),
            ])
            .min_w(knob_d)
            .h(hit_h)
            .motion(k.motion.control)
            .disabled(disabled)
            .child(track)
            .child(fill_track)
            .child(low_el)
            .child(high_el);
        control = if self.fill { control.w_full().shrink() } else { control.w(w) };
        if let Some(rect) = &rail_rect {
            control = control.drawn_rect_into(rect);
        }
        if let Some(l) = &self.label {
            control = control.label(l.clone());
        }
        control = k.disabled_dim(control, disabled);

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

#[cfg(test)]
#[path = "range_slider_cancel_tests.rs"]
mod cancel_tests;
