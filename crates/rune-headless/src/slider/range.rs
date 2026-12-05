//! Headless two-handle [`RangeSlider`] primitive following the WAI-ARIA multi-thumb slider
//! pattern.

use std::cell::Cell;
use std::ops::RangeInclusive;
use std::rc::Rc;

use rune::{
    BoolHandler, Direction, Drag, DragHandler, El, Live, Phase, StateAccess, StepHandler, Tx,
    TxHandler, ValueHandler, el,
};

use super::{KNOB_GRAB_SLOP, normalize_range};

/// Identifies which handle of a [`RangeSlider`] moved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RangeHandle {
    /// The lower (start) handle.
    Low,
    /// The upper (end) handle.
    High,
}

/// Type-erased change callback for a headless [`RangeSlider`]:
/// `(state, handle, value, done, tx)`.
pub type RangeSliderChangeHandler = Rc<dyn Fn(StateAccess<'_>, RangeHandle, f32, bool, &mut Tx)>;

/// Normalized range, gap, step, and geometry specification shared by [`RangeSlider`]'s layout and
/// input handlers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RangeSliderSpec {
    /// Clamped, gap-enforced lower handle value.
    pub low: f32,
    /// Clamped, gap-enforced upper handle value.
    pub high: f32,
    /// Normalized inclusive minimum bound.
    pub min: f32,
    /// Normalized inclusive maximum bound.
    pub max: f32,
    /// Effective minimum separation between `low` and `high` (clamped to the span).
    pub gap: f64,
    /// Positive finite quantization step, if set.
    pub explicit_step: Option<f64>,
    /// Effective increment for keyboard stepping and assistive `Increment`/`Decrement`.
    pub kbd_step: f64,
    /// Effective knob diameter in points (`0.0` if non-positive or non-finite).
    pub knob: f32,
    /// Fallback rail width used when a drag arrives before the first paint populates `rail_rect`.
    pub fallback_w: f32,
}

impl RangeSliderSpec {
    /// Normalizes a two-handle range slider's values, bounds, step, gap, and knob metadata.
    pub fn new(
        low: f32,
        high: f32,
        range: RangeInclusive<f32>,
        step: f32,
        min_gap: f32,
        knob: f32,
        fallback_w: f32,
    ) -> RangeSliderSpec {
        let (min, max) = normalize_range(range);
        let min64 = f64::from(min);
        let max64 = f64::from(max);
        let span = max64 - min64;
        let gap = if min_gap.is_finite() && min_gap > 0.0 {
            f64::from(min_gap).min(span)
        } else {
            0.0
        };
        let explicit_step = (step > 0.0 && step.is_finite()).then(|| f64::from(step));
        let kbd_step =
            explicit_step.unwrap_or_else(|| if span > 0.0 { span / 20.0 } else { 0.0 });
        let mut lo = if low.is_nan() { min } else { low.clamp(min, max) };
        let mut hi = if high.is_nan() { max } else { high.clamp(min, max) };
        if f64::from(hi) - f64::from(lo) < gap {
            hi = (f64::from(lo) + gap).min(max64) as f32;
            lo = (f64::from(hi) - gap).max(min64) as f32;
        }
        lo = lo.clamp(min, max);
        hi = hi.clamp(lo, max);
        let knob = if knob.is_finite() && knob > 0.0 { knob } else { 0.0 };
        let fallback_w = if fallback_w.is_finite() && fallback_w > 0.0 { fallback_w } else { 0.0 };
        RangeSliderSpec {
            low: lo,
            high: hi,
            min,
            max,
            gap,
            explicit_step,
            kbd_step,
            knob,
            fallback_w,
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

    /// Active `(min, max)` bounds for `handle` given current `(low, high)` and `gap`.
    pub fn bounds(self, handle: RangeHandle, low: f32, high: f32) -> (f64, f64) {
        let (min64, max64) = (self.min64(), self.max64());
        match handle {
            RangeHandle::Low => (min64, (f64::from(high) - self.gap).clamp(min64, max64)),
            RangeHandle::High => ((f64::from(low) + self.gap).clamp(min64, max64), max64),
        }
    }

    /// Clamps `target` into `[bound_min, bound_max]` and snaps to `explicit_step` without crossing
    /// either bound.
    pub fn snap_in(self, target: f64, bound_min: f64, bound_max: f64) -> f32 {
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

    /// Maps a normalized `0.0..=1.0` fraction onto a snapped value inside `[bound_min, bound_max]`.
    pub fn value_from_frac(self, frac: f32, bound_min: f64, bound_max: f64) -> f32 {
        let f = f64::from(frac.clamp(0.0, 1.0));
        self.snap_in(self.min64() + f * self.span64(), bound_min, bound_max)
    }

    /// Steps `handle` by `delta` keyboard increments while respecting `gap` and `step`.
    pub fn step_by(self, handle: RangeHandle, low: f32, high: f32, delta: i32) -> f32 {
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

    /// Resolves `Home` (`to_max = false`) or `End` (`to_max = true`) for `handle`.
    pub fn limit_for(self, handle: RangeHandle, low: f32, high: f32, to_max: bool) -> f32 {
        let (bound_min, bound_max) = self.bounds(handle, low, high);
        match (handle, to_max) {
            (RangeHandle::Low, false) => self.min,
            (RangeHandle::Low, true) => self.snap_in(bound_max, bound_min, bound_max),
            (RangeHandle::High, false) => self.snap_in(bound_min, bound_min, bound_max),
            (RangeHandle::High, true) => self.max,
        }
    }

    /// Resolves an assistive `SetValue` request for `handle`, ignoring non-finite targets.
    pub fn value_from_a11y(self, handle: RangeHandle, low: f32, high: f32, target: f64) -> f32 {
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

#[allow(clippy::too_many_arguments)]
fn handle_drag(
    b: RangeSliderSpec,
    handle: RangeHandle,
    rail_rect: &Live<[f32; 4]>,
    live_low: &Cell<f32>,
    live_high: &Cell<f32>,
    s: StateAccess<'_>,
    d: &mut Drag,
    tx: &mut Tx,
    on_change: Option<&RangeSliderChangeHandler>,
    on_cancel: Option<&TxHandler>,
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
                    cancel.call(s, tx);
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

/// Composable headless two-handle range slider primitive (`role="group"` containing two
/// `role="slider"` thumbs keyed `"{key}-low"` and `"{key}-high"`) with zero default visual chrome.
pub struct RangeSlider {
    key: String,
    low: f32,
    high: f32,
    range: RangeInclusive<f32>,
    step: f32,
    min_gap: f32,
    knob_size: f32,
    fallback_width: f32,
    label: Option<String>,
    low_label: Option<String>,
    high_label: Option<String>,
    low_value_text: Option<String>,
    high_value_text: Option<String>,
    disabled: bool,
    container: Option<El>,
    low_handle: Option<El>,
    high_handle: Option<El>,
    on_change: Option<RangeSliderChangeHandler>,
    on_cancel: Option<TxHandler>,
}

impl RangeSlider {
    /// Creates a headless range slider keyed `key` with current `(low, high)` values.
    pub fn new(key: impl Into<String>, low: f32, high: f32) -> RangeSlider {
        RangeSlider {
            key: key.into(),
            low,
            high,
            range: 0.0..=1.0,
            step: 0.0,
            min_gap: 0.0,
            knob_size: 0.0,
            fallback_width: 0.0,
            label: None,
            low_label: None,
            high_label: None,
            low_value_text: None,
            high_value_text: None,
            disabled: false,
            container: None,
            low_handle: None,
            high_handle: None,
            on_change: None,
            on_cancel: None,
        }
    }

    /// Sets the inclusive minimum and maximum values (default `0.0..=1.0`).
    pub fn range(mut self, range: RangeInclusive<f32>) -> Self {
        self.range = range;
        self
    }

    /// Sets the step increment (default `0.0`, continuous drag with 1/20th keyboard step).
    pub fn step(mut self, step: f32) -> Self {
        self.step = step;
        self
    }

    /// Sets the minimum separation enforced between the low and high handles (default `0.0`).
    pub fn min_gap(mut self, gap: f32) -> Self {
        self.min_gap = gap;
        self
    }

    /// Sets the knob diameter in points used for travel inset and grab-offset hit testing.
    pub fn knob_size(mut self, diameter: f32) -> Self {
        self.knob_size = diameter;
        self
    }

    /// Sets the fallback rail width in points used when a drag happens before the first paint.
    pub fn fallback_width(mut self, width: f32) -> Self {
        self.fallback_width = width;
        self
    }

    /// Sets the outer `group`'s accessible name (`aria-label`).
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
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

    /// Sets `aria-valuetext` on the low handle.
    pub fn low_value_text(mut self, text: impl Into<String>) -> Self {
        self.low_value_text = Some(text.into());
        self
    }

    /// Sets `aria-valuetext` on the high handle.
    pub fn high_value_text(mut self, text: impl Into<String>) -> Self {
        self.high_value_text = Some(text.into());
        self
    }

    /// Disables both handles, removing them from Tab order and stripping all input handlers.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Supplies a custom group container [`El`] (defaults to `el()`).
    pub fn container(mut self, container: El) -> Self {
        self.container = Some(container);
        self
    }

    /// Supplies a custom visual [`El`] for the low handle (defaults to `el()`).
    pub fn low_handle(mut self, handle: El) -> Self {
        self.low_handle = Some(handle);
        self
    }

    /// Supplies a custom visual [`El`] for the high handle (defaults to `el()`).
    pub fn high_handle(mut self, handle: El) -> Self {
        self.high_handle = Some(handle);
        self
    }

    /// Called when either handle's value changes.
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

    /// Installs a pre-erased [`RangeSliderChangeHandler`].
    pub fn on_change_handler(mut self, handler: RangeSliderChangeHandler) -> Self {
        self.on_change = Some(handler);
        self
    }

    /// Called when an active pointer drag on either handle is cancelled (Escape or lost pointer),
    /// replacing the cancelled-drag `on_change(handle, pre, true)` restore callback.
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

    /// Computes the normalized [`RangeSliderSpec`] for the builder's current configuration.
    pub fn spec(&self) -> RangeSliderSpec {
        RangeSliderSpec::new(
            self.low,
            self.high,
            self.range.clone(),
            self.step,
            self.min_gap,
            self.knob_size,
            self.fallback_width,
        )
    }

    /// Decorates and returns `(group_container, low_handle, high_handle)` separately so callers can
    /// arrange additional siblings inside `group_container`.
    pub fn build_parts(self) -> (El, El, El) {
        let b = self.spec();
        let (low_min, low_max) = b.bounds(RangeHandle::Low, b.low, b.high);
        let (high_min, high_max) = b.bounds(RangeHandle::High, b.low, b.high);
        let low_name = self.low_label.unwrap_or_else(|| "Minimum".to_owned());
        let high_name = self.high_label.unwrap_or_else(|| "Maximum".to_owned());

        let mut low_el = self.low_handle.unwrap_or_else(el);
        if low_el.key_ref().is_none() {
            low_el = low_el.key(format!("{}-low", self.key));
        }
        low_el = low_el
            .role("slider")
            .label(low_name)
            .range_value(f64::from(b.low), low_min, low_max);

        let mut high_el = self.high_handle.unwrap_or_else(el);
        if high_el.key_ref().is_none() {
            high_el = high_el.key(format!("{}-high", self.key));
        }
        high_el = high_el
            .role("slider")
            .label(high_name)
            .range_value(f64::from(b.high), high_min, high_max);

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

        let has_handlers = self.on_change.is_some() || self.on_cancel.is_some();
        let rail_rect = (!self.disabled && has_handlers).then(|| Live::new([0.0_f32; 4]));

        if self.disabled {
            low_el = low_el.focusable(false).disabled(true);
            high_el = high_el.focusable(false).disabled(true);
        } else {
            low_el = low_el.focusable(true).disabled(false);
            high_el = high_el.focusable(true).disabled(false);
            if let Some(rect) = rail_rect.as_ref() {
                let live_low = Rc::new(Cell::new(b.low));
                let live_high = Rc::new(Cell::new(b.high));
                let (change, cancel) = (self.on_change, self.on_cancel);
                let attach = |mut h_el: El, handle: RangeHandle| -> El {
                    let (change_drag, cancel_drag, rect_drag, lo_drag, hi_drag) = (
                        change.clone(),
                        cancel.clone(),
                        rect.clone(),
                        Rc::clone(&live_low),
                        Rc::clone(&live_high),
                    );
                    h_el = h_el.on_drag_handler(DragHandler::from_erased(move |s, d, tx| {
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
                    }));
                    if let Some(change) = change.as_ref() {
                        let (f_step, lo_step, hi_step) =
                            (Rc::clone(change), Rc::clone(&live_low), Rc::clone(&live_high));
                        h_el = h_el.on_step_handler(StepHandler::from_erased(
                            move |s, delta, tx| {
                                let next =
                                    b.step_by(handle, lo_step.get(), hi_step.get(), delta);
                                match handle {
                                    RangeHandle::Low => lo_step.set(next),
                                    RangeHandle::High => hi_step.set(next),
                                }
                                f_step(s, handle, next, true, tx);
                            },
                        ));
                        let (f_limit, lo_limit, hi_limit) =
                            (Rc::clone(change), Rc::clone(&live_low), Rc::clone(&live_high));
                        h_el = h_el.on_step_limit_handler(BoolHandler::from_erased(
                            move |s, to_max, tx| {
                                let next =
                                    b.limit_for(handle, lo_limit.get(), hi_limit.get(), to_max);
                                match handle {
                                    RangeHandle::Low => lo_limit.set(next),
                                    RangeHandle::High => hi_limit.set(next),
                                }
                                f_limit(s, handle, next, true, tx);
                            },
                        ));
                        let (f_set, lo_set, hi_set) =
                            (Rc::clone(change), Rc::clone(&live_low), Rc::clone(&live_high));
                        h_el = h_el.on_set_value_handler(ValueHandler::from_erased(
                            move |s, target, tx| {
                                let next =
                                    b.value_from_a11y(handle, lo_set.get(), hi_set.get(), target);
                                match handle {
                                    RangeHandle::Low => lo_set.set(next),
                                    RangeHandle::High => hi_set.set(next),
                                }
                                f_set(s, handle, next, true, tx);
                            },
                        ));
                    }
                    h_el
                };
                low_el = attach(low_el, RangeHandle::Low);
                high_el = attach(high_el, RangeHandle::High);
            }
        }

        let mut group = self.container.unwrap_or_else(el);
        if !self.key.is_empty() || group.key_ref().is_none() {
            group = group.key(self.key);
        }
        group = group.role("group").disabled(self.disabled);
        if let Some(rect) = &rail_rect {
            group = group.drawn_rect_into(rect);
        }
        if let Some(l) = self.label {
            group = group.label(l);
        }
        (group, low_el, high_el)
    }

    /// Builds the `role="group"` container with the decorated low and high handles appended.
    pub fn build(self) -> El {
        let (group, low, high) = self.build_parts();
        group.child(low).child(high)
    }
}
