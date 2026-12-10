//! Headless two-handle [`RangeSlider`] primitive following the WAI-ARIA multi-thumb slider
//! pattern.

use std::cell::Cell;
use std::ops::RangeInclusive;
use std::rc::Rc;

use rune::{Direction, Drag, DragHandler, El, Live, StateAccess, Tx, TxHandler, el};

use super::{
    DragGeometry, default_kbd_step, normalize_range, pointer_frac, positive_step,
    slider_field_setters, slider_spec_range_methods, step_slider_drag, wire_slider_actions,
    wire_slider_semantics,
};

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
        let explicit_step = positive_step(step);
        let kbd_step = explicit_step.unwrap_or_else(|| default_kbd_step(span));
        let mut lo = if low.is_nan() {
            min
        } else {
            low.clamp(min, max)
        };
        let mut hi = if high.is_nan() {
            max
        } else {
            high.clamp(min, max)
        };
        if f64::from(hi) - f64::from(lo) < gap {
            hi = (f64::from(lo) + gap).min(max64) as f32;
            lo = (f64::from(hi) - gap).max(min64) as f32;
        }
        lo = lo.clamp(min, max);
        hi = hi.clamp(lo, max);
        let knob = if knob.is_finite() && knob > 0.0 {
            knob
        } else {
            0.0
        };
        let fallback_w = if fallback_w.is_finite() && fallback_w > 0.0 {
            fallback_w
        } else {
            0.0
        };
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

    slider_spec_range_methods!();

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
                        if down >= lo_f && down <= hi_f {
                            down
                        } else {
                            hi_f
                        }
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
        let current = match handle {
            RangeHandle::Low => low,
            RangeHandle::High => high,
        };
        if self.span64() <= 0.0 || self.kbd_step <= 0.0 {
            return current;
        }
        self.snap_in(
            f64::from(current) + f64::from(delta) * self.kbd_step,
            bound_min,
            bound_max,
        )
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
        let scale = if d.h > 0.0 && rh > 0.0 && rh.is_finite() {
            rh / d.h
        } else {
            1.0
        };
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
        let cur_lx = if rtl {
            start_lx - d.dx
        } else {
            start_lx + d.dx
        };
        (rail_w, start_lx, cur_lx)
    };
    let travel = (rail_w - b.knob).max(0.0);
    let (bound_min, bound_max) = b.bounds(handle, live_low.get(), live_high.get());
    let (live, fallback_value) = match handle {
        RangeHandle::Low => (live_low, b.low),
        RangeHandle::High => (live_high, b.high),
    };
    let g = DragGeometry {
        knob: b.knob,
        travel,
        start_lx,
        cur_lx,
        knobless: false,
        mixed: false,
        fallback_value,
    };
    step_slider_drag(
        g,
        live,
        s,
        d,
        tx,
        |v| b.frac(v),
        |lx| b.value_from_frac(pointer_frac(lx, b.knob, travel), bound_min, bound_max),
        |s, v, done, tx| {
            if let Some(f) = on_change {
                f(s, handle, v, done, tx);
            }
        },
        on_cancel,
    );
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
    #[inline]
    pub fn new(key: impl Into<String>, low: f32, high: f32) -> RangeSlider {
        Self::new_inner(key.into(), low, high)
    }

    fn new_inner(key: String, low: f32, high: f32) -> RangeSlider {
        RangeSlider {
            key,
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

    slider_field_setters!(@common);
    slider_field_setters!(@value
        /// Sets the minimum separation enforced between the low and high handles (default `0.0`).
        min_gap(gap: f32);
        /// Sets the fallback rail width in points used when a drag happens before the first paint.
        fallback_width(width: f32);
    );
    slider_field_setters!(@string
        /// Sets the accessible name of the low handle (`"{key}-low"`). Defaults to `"Minimum"`.
        low_label(label);
        /// Sets the accessible name of the high handle (`"{key}-high"`). Defaults to `"Maximum"`.
        high_label(label);
        /// Sets `aria-valuetext` on the low handle.
        low_value_text(text);
        /// Sets `aria-valuetext` on the high handle.
        high_value_text(text);
    );
    slider_field_setters!(@some
        /// Supplies a custom group container [`El`] (defaults to `el()`).
        container(container: El);
        /// Supplies a custom visual [`El`] for the low handle (defaults to `el()`).
        low_handle(handle: El);
        /// Supplies a custom visual [`El`] for the high handle (defaults to `el()`).
        high_handle(handle: El);
    );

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
        let disabled = self.disabled;
        let prep_handle = |handle: Option<El>,
                           suffix: &str,
                           value: f32,
                           min: f64,
                           max: f64,
                           label: Option<String>,
                           default_label: &str,
                           value_text: Option<String>| {
            let mut h_el = handle.unwrap_or_else(el);
            if h_el.key_ref().is_none() {
                h_el = h_el.key(format!("{}-{suffix}", self.key));
            }
            wire_slider_semantics(
                h_el,
                f64::from(value),
                min,
                max,
                b.kbd_step,
                Some(label.unwrap_or_else(|| default_label.to_owned())),
                value_text,
                disabled,
            )
        };
        let mut low_el = prep_handle(
            self.low_handle,
            "low",
            b.low,
            low_min,
            low_max,
            self.low_label,
            "Minimum",
            self.low_value_text,
        );
        let mut high_el = prep_handle(
            self.high_handle,
            "high",
            b.high,
            high_min,
            high_max,
            self.high_label,
            "Maximum",
            self.high_value_text,
        );

        let has_handlers = self.on_change.is_some() || self.on_cancel.is_some();
        let rail_rect = (!disabled && has_handlers).then(|| Live::new([0.0_f32; 4]));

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
                    let set_live = move |lo: &Cell<f32>, hi: &Cell<f32>, v: f32| match handle {
                        RangeHandle::Low => lo.set(v),
                        RangeHandle::High => hi.set(v),
                    };
                    let (f_step, lo_s, hi_s) = (
                        Rc::clone(change),
                        Rc::clone(&live_low),
                        Rc::clone(&live_high),
                    );
                    let (f_lim, lo_l, hi_l) = (
                        Rc::clone(change),
                        Rc::clone(&live_low),
                        Rc::clone(&live_high),
                    );
                    let (f_set, lo_v, hi_v) = (
                        Rc::clone(change),
                        Rc::clone(&live_low),
                        Rc::clone(&live_high),
                    );
                    h_el = wire_slider_actions(
                        h_el,
                        move |s, delta, tx| {
                            let next = b.step_by(handle, lo_s.get(), hi_s.get(), delta);
                            set_live(&lo_s, &hi_s, next);
                            f_step(s, handle, next, true, tx);
                        },
                        move |s, to_max, tx| {
                            let next = b.limit_for(handle, lo_l.get(), hi_l.get(), to_max);
                            set_live(&lo_l, &hi_l, next);
                            f_lim(s, handle, next, true, tx);
                        },
                        move |s, target, tx| {
                            let next = b.value_from_a11y(handle, lo_v.get(), hi_v.get(), target);
                            set_live(&lo_v, &hi_v, next);
                            f_set(s, handle, next, true, tx);
                        },
                    );
                }
                h_el
            };
            low_el = attach(low_el, RangeHandle::Low);
            high_el = attach(high_el, RangeHandle::High);
        }

        let mut group = self.container.unwrap_or_else(el);
        if !self.key.is_empty() || group.key_ref().is_none() {
            group = group.key(self.key);
        }
        group = group.role("group").disabled(disabled);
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
