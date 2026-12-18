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

impl RangeHandle {
    /// Returns `low` for [`Self::Low`] and `high` for [`Self::High`].
    const fn pick(self, low: f32, high: f32) -> f32 {
        match self {
            Self::Low => low,
            Self::High => high,
        }
    }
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
        let mut lo = if low.is_nan() { min } else { low }.clamp(min, max);
        let mut hi = if high.is_nan() { max } else { high }.clamp(min, max);
        if f64::from(hi) - f64::from(lo) < gap {
            hi = (f64::from(lo) + gap).min(max64) as f32;
            lo = (f64::from(hi) - gap).max(min64) as f32;
        }
        lo = lo.clamp(min, max);
        hi = hi.clamp(lo, max);
        let positive = |v: f32| if v.is_finite() && v > 0.0 { v } else { 0.0 };
        RangeSliderSpec {
            low: lo,
            high: hi,
            min,
            max,
            gap,
            explicit_step,
            kbd_step,
            knob: positive(knob),
            fallback_w: positive(fallback_w),
        }
    }

    slider_spec_range_methods!();

    /// Active `(min, max)` bounds for `handle` given current `(low, high)` and `gap`.
    pub fn bounds(self, handle: RangeHandle, low: f32, high: f32) -> (f64, f64) {
        let (min, max) = self.ordered_bounds();
        let (min64, max64) = (f64::from(min), f64::from(max));
        let gap = if self.gap.is_finite() && self.gap > 0.0 {
            self.gap.min(max64 - min64)
        } else {
            0.0
        };
        match handle {
            RangeHandle::Low => {
                let hi = if high.is_nan() { max64 } else { f64::from(high) };
                (min64, (hi - gap).clamp(min64, max64))
            }
            RangeHandle::High => {
                let lo = if low.is_nan() { min64 } else { f64::from(low) };
                ((lo + gap).clamp(min64, max64), max64)
            }
        }
    }

    /// Clamps `target` into `[bound_min, bound_max]` and snaps to `explicit_step` without crossing
    /// either bound.
    pub fn snap_in(self, target: f64, bound_min: f64, bound_max: f64) -> f32 {
        let (min, max) = self.ordered_bounds();
        let (min64, max64) = (f64::from(min), f64::from(max));
        let b_lo = if bound_min.is_nan() { min64 } else { bound_min };
        let b_hi = if bound_max.is_nan() { max64 } else { bound_max };
        let lo = b_lo.min(b_hi).clamp(min64, max64);
        let hi = b_hi.max(b_lo).clamp(lo, max64);
        let lo_f = (lo as f32).clamp(min, max);
        let hi_f = (hi as f32).clamp(lo_f, max);
        let clamped = if target.is_nan() { lo } else { target.clamp(lo, hi) };
        let snapped = match self.explicit_step {
            Some(step) if step.is_finite() && step > 0.0 => {
                let n = ((clamped - min64) / step).round();
                if !n.is_finite() {
                    (clamped as f32).clamp(lo_f, hi_f)
                } else {
                    let cand = (min64 + n * step).clamp(min64, max64) as f32;
                    if cand > hi_f {
                        let dn = (min64 + (n - 1.0) * step).clamp(min64, max64) as f32;
                        if dn >= lo_f && dn <= hi_f { dn } else { hi_f }
                    } else if cand < lo_f {
                        let up = (min64 + (n + 1.0) * step).clamp(min64, max64) as f32;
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
        let f = if frac.is_nan() { 0.0 } else { f64::from(frac.clamp(0.0, 1.0)) };
        let (min, max) = self.ordered_bounds();
        let (min64, max64) = (f64::from(min), f64::from(max));
        self.snap_in(min64 + f * (max64 - min64), bound_min, bound_max)
    }

    /// Steps `handle` by `delta` keyboard increments while respecting `gap` and `step`.
    pub fn step_by(self, handle: RangeHandle, low: f32, high: f32, delta: i32) -> f32 {
        let (bound_min, bound_max) = self.bounds(handle, low, high);
        let current = handle.pick(low, high);
        let (min, max) = self.ordered_bounds();
        let (min64, max64) = (f64::from(min), f64::from(max));
        if max64 - min64 <= 0.0 || !self.kbd_step.is_finite() || self.kbd_step <= 0.0 {
            return if current.is_finite() { current.clamp(min, max) } else { min };
        }
        let base = if current.is_nan() {
            match handle {
                RangeHandle::Low => bound_min,
                RangeHandle::High => bound_max,
            }
        } else {
            f64::from(current)
        };
        let target = base + f64::from(delta) * self.kbd_step;
        let next = self.snap_in(target, bound_min, bound_max);
        let clamped_base = (base.clamp(bound_min, bound_max) as f32).clamp(min, max);
        if (delta > 0 && next < clamped_base) || (delta < 0 && next > clamped_base) {
            clamped_base
        } else {
            next
        }
    }

    /// Resolves `Home` (`to_max = false`) or `End` (`to_max = true`) for `handle`.
    pub fn limit_for(self, handle: RangeHandle, low: f32, high: f32, to_max: bool) -> f32 {
        let (min, max) = self.ordered_bounds();
        let (bound_min, bound_max) = self.bounds(handle, low, high);
        match (handle, to_max) {
            (RangeHandle::Low, false) => min,
            (RangeHandle::Low, true) => self.snap_in(bound_max, bound_min, bound_max),
            (RangeHandle::High, false) => self.snap_in(bound_min, bound_min, bound_max),
            (RangeHandle::High, true) => max,
        }
    }

    /// Resolves an assistive `SetValue` request for `handle`, ignoring non-finite targets.
    pub fn value_from_a11y(self, handle: RangeHandle, low: f32, high: f32, target: f64) -> f32 {
        if !target.is_finite() {
            return handle.pick(low, high);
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
    rail_layout_w: &Live<f32>,
    live_low: &Cell<f32>,
    live_high: &Cell<f32>,
    s: StateAccess<'_>,
    d: &mut Drag,
    tx: &mut Tx,
    on_change: Option<&RangeSliderChangeHandler>,
    on_cancel: Option<&TxHandler>,
) {
    if b.span64() <= 0.0 {
        return;
    }
    let rtl = d.direction() == Direction::Rtl;
    let [rx, _, rw, _] = rail_rect.get();
    let (rail_w, start_lx, cur_lx) = if rx.is_finite() && rw > 0.0 && rw.is_finite() {
        // `drawn_rect` (`rx`, `rw`), `d.window_point()`, and `d.dx` are all in logical window
        // points (already divided by display DPI). Dividing `rw` by the rail's own pre-scale
        // local layout width recovers any ancestor `El::scale` without depending on handle height.
        let lw = rail_layout_w.get();
        let raw_scale = if lw > 0.0 && lw.is_finite() { rw / lw } else { 1.0 };
        let scale = if raw_scale > 0.0 && raw_scale.is_finite() { raw_scale } else { 1.0 };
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
        let cur_lx = start_lx + if rtl { -d.dx } else { d.dx };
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
        let disabled = self.disabled;
        let prep = |h_el: Option<El>, kind: RangeHandle, label: Option<String>, text| {
            let (suffix, default_label) = match kind {
                RangeHandle::Low => ("low", "Minimum"),
                RangeHandle::High => ("high", "Maximum"),
            };
            let (min, max) = b.bounds(kind, b.low, b.high);
            let mut h_el = h_el.unwrap_or_else(el);
            if h_el.key_ref().is_none() {
                h_el = h_el.key(format!("{}-{suffix}", self.key));
            }
            wire_slider_semantics(
                h_el,
                f64::from(kind.pick(b.low, b.high)),
                min,
                max,
                b.kbd_step,
                Some(label.unwrap_or_else(|| default_label.to_owned())),
                text,
                disabled,
            )
        };
        let (lo_text, hi_text) = (self.low_value_text, self.high_value_text);
        let mut low_el = prep(self.low_handle, RangeHandle::Low, self.low_label, lo_text);
        let mut high_el = prep(
            self.high_handle,
            RangeHandle::High,
            self.high_label,
            hi_text,
        );

        let has_handlers = self.on_change.is_some() || self.on_cancel.is_some();
        let rail_rect = (!disabled && has_handlers).then(|| Live::new([0.0_f32; 4]));
        let rail_layout_w = (!disabled && has_handlers).then(|| Live::new(0.0_f32));

        if let (Some(rect), Some(layout_w)) = (rail_rect.as_ref(), rail_layout_w.as_ref()) {
            let live_low = Rc::new(Cell::new(b.low));
            let live_high = Rc::new(Cell::new(b.high));
            let (change, cancel) = (self.on_change, self.on_cancel);
            let attach = |mut h_el: El, handle: RangeHandle| -> El {
                let (change_drag, cancel_drag, rect_drag, lw_drag, lo_drag, hi_drag) = (
                    change.clone(),
                    cancel.clone(),
                    rect.clone(),
                    layout_w.clone(),
                    Rc::clone(&live_low),
                    Rc::clone(&live_high),
                );
                h_el = h_el.on_drag_handler(DragHandler::from_erased(move |s, d, tx| {
                    handle_drag(
                        b,
                        handle,
                        &rect_drag,
                        &lw_drag,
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
                    let rcs = || (Rc::clone(change), live_low.clone(), live_high.clone());
                    let ((f_step, lo_s, hi_s), (f_lim, lo_l, hi_l)) = (rcs(), rcs());
                    let (f_set, lo_v, hi_v) = rcs();
                    h_el = wire_slider_actions(
                        h_el,
                        move |s, delta, tx| {
                            let (lo, hi) = (lo_s.get(), hi_s.get());
                            let next = b.step_by(handle, lo, hi, delta);
                            if b.span64() > 0.0 && next != handle.pick(lo, hi) {
                                set_live(&lo_s, &hi_s, next);
                                f_step(s, handle, next, true, tx);
                            }
                        },
                        move |s, to_max, tx| {
                            let (lo, hi) = (lo_l.get(), hi_l.get());
                            let next = b.limit_for(handle, lo, hi, to_max);
                            if b.span64() > 0.0 && next != handle.pick(lo, hi) {
                                set_live(&lo_l, &hi_l, next);
                                f_lim(s, handle, next, true, tx);
                            }
                        },
                        move |s, target, tx| {
                            let (lo, hi) = (lo_v.get(), hi_v.get());
                            let next = b.value_from_a11y(handle, lo, hi, target);
                            if b.span64() > 0.0 && next != handle.pick(lo, hi) {
                                set_live(&lo_v, &hi_v, next);
                                f_set(s, handle, next, true, tx);
                            }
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
        if let (Some(rect), Some(layout_w)) = (&rail_rect, &rail_layout_w) {
            group = group.drawn_rect_and_layout_width_into(rect, layout_w);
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
