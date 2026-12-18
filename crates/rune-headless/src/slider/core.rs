//! Double-precision (`f64`) core math, rebuild-safe drag scratch packing, and phase-aware change
//! callbacks for [`super::Slider`].

use std::cell::Cell;
use std::ops::RangeInclusive;
use std::rc::Rc;

use rune::{Direction, Drag, Phase, StateAccess, Tx, TxHandler};

use super::{SliderChangeHandler, default_kbd_step, knob_grab_offset};

/// Type-erased `f64` change callback for a headless [`super::Slider`]: `(state, value, done, tx)`.
pub type SliderChangeHandler64 = Rc<dyn Fn(StateAccess<'_>, f64, bool, &mut Tx)>;

/// Lifecycle phase reported by [`super::Slider::on_change_phase`] and
/// [`super::Slider::on_change_phase_f64`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SliderChangePhase {
    /// Value updated during an active pointer drag.
    Live,
    /// Final value committed on pointer release, keyboard step, or assistive action.
    Commit,
    /// Active pointer drag was cancelled and the pre-drag value was restored.
    Cancel,
}

/// Type-erased phase-aware `f64` change callback for a headless [`super::Slider`]:
/// `(state, value, phase, tx)`.
pub type SliderChangePhaseHandler = Rc<dyn Fn(StateAccess<'_>, f64, SliderChangePhase, &mut Tx)>;

#[derive(Clone)]
pub(super) enum SliderSink {
    Done32(SliderChangeHandler),
    Done64(SliderChangeHandler64),
    Phase64(SliderChangePhaseHandler),
}

impl SliderSink {
    pub(super) fn call(
        &self,
        s: StateAccess<'_>,
        value: f64,
        phase: SliderChangePhase,
        tx: &mut Tx,
    ) {
        match self {
            Self::Done32(f) => f(s, value as f32, phase != SliderChangePhase::Live, tx),
            Self::Done64(f) => f(s, value, phase != SliderChangePhase::Live, tx),
            Self::Phase64(f) => f(s, value, phase, tx),
        }
    }
}

/// Packs all 64 bits of `v` into four exact `u16` integer limbs stored in [`Drag::data_rect`] so
/// pre-drag values survive mid-drag view rebuilds without `f32` truncation or NaN canonicalization.
#[inline]
pub(super) fn pack_f64(v: f64) -> [f32; 4] {
    let b = v.to_bits();
    [
        f32::from((b & 0xffff) as u16),
        f32::from(((b >> 16) & 0xffff) as u16),
        f32::from(((b >> 32) & 0xffff) as u16),
        f32::from((b >> 48) as u16),
    ]
}

#[inline]
pub(super) fn unpack_f64(r: [f32; 4]) -> f64 {
    let b = u64::from(r[0] as u16)
        | (u64::from(r[1] as u16) << 16)
        | (u64::from(r[2] as u16) << 32)
        | (u64::from(r[3] as u16) << 48);
    f64::from_bits(b)
}

fn normalize_range_f64(range: RangeInclusive<f64>) -> (f64, f64) {
    let (raw_min, raw_max) = (*range.start(), *range.end());
    if !raw_min.is_finite() || !raw_max.is_finite() {
        (0.0, 1.0)
    } else if raw_min > raw_max {
        (raw_min, raw_min)
    } else if !(raw_max - raw_min).is_finite() {
        (0.0, 1.0)
    } else {
        (raw_min, raw_max)
    }
}

fn positive_step_f64(step: f64) -> Option<f64> {
    (step > 0.0 && step.is_finite()).then_some(step)
}

fn pointer_frac_f64(lx: f32, knob: f32, travel: f32) -> f64 {
    if lx.is_finite() && knob.is_finite() && travel.is_finite() && travel > 0.0 {
        ((f64::from(lx) - f64::from(knob) * 0.5) / f64::from(travel)).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

#[derive(Clone, Copy)]
pub(super) struct SliderCore {
    pub(super) value: f64,
    pub(super) min: f64,
    pub(super) max: f64,
    pub(super) explicit_step: Option<f64>,
    pub(super) explicit_kbd_step: Option<f64>,
    pub(super) kbd_step: f64,
    pub(super) knob: f32,
    pub(super) knobless: bool,
    pub(super) mixed: bool,
    pub(super) round_f32: bool,
}

impl SliderCore {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        value: f64,
        range: RangeInclusive<f64>,
        step: f64,
        keyboard_step: f64,
        knob: f32,
        knobless: bool,
        mixed: bool,
        round_f32: bool,
    ) -> Self {
        let (min, max) = normalize_range_f64(range);
        let span = max - min;
        let current = if value.is_nan() {
            min
        } else {
            value.clamp(min, max)
        };
        let explicit_step = positive_step_f64(step);
        let explicit_kbd_step = positive_step_f64(keyboard_step);
        let kbd_step = explicit_kbd_step
            .or(explicit_step)
            .unwrap_or_else(|| default_kbd_step(span));
        let knob = if knobless || !knob.is_finite() || knob < 0.0 {
            0.0
        } else {
            knob
        };
        Self {
            value: if round_f32 {
                f64::from((current as f32).clamp(min as f32, max as f32))
            } else {
                current
            },
            min,
            max,
            explicit_step,
            explicit_kbd_step,
            kbd_step,
            knob,
            knobless,
            mixed,
            round_f32,
        }
    }

    #[inline]
    pub(super) fn span(self) -> f64 {
        self.max - self.min
    }

    #[inline]
    fn finish(self, v: f64) -> f64 {
        if self.round_f32 {
            f64::from((v as f32).clamp(self.min as f32, self.max as f32))
        } else {
            v.clamp(self.min, self.max)
        }
    }

    fn frac_f64(self, v: f64) -> f64 {
        let span = self.span();
        if span > 0.0 && span.is_finite() && !v.is_nan() {
            ((v - self.min) / span).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    pub(super) fn frac(self, v: f64) -> f32 {
        self.frac_f64(v) as f32
    }

    pub(super) fn snap(self, target: f64) -> f64 {
        let clamped = if target.is_nan() {
            self.min
        } else {
            target.clamp(self.min, self.max)
        };
        let snapped = match self.explicit_step {
            Some(step) if step.is_finite() && step > 0.0 => {
                let n = ((clamped - self.min) / step).round();
                if n.is_finite() {
                    (self.min + n * step).clamp(self.min, self.max)
                } else {
                    clamped
                }
            }
            _ => clamped,
        };
        self.finish(snapped)
    }

    pub(super) fn value_from_frac(self, frac: f64) -> f64 {
        let f = if frac.is_nan() {
            0.0
        } else {
            frac.clamp(0.0, 1.0)
        };
        self.snap(self.min + f * self.span())
    }

    pub(super) fn step_by(self, current: f64, delta: i32) -> f64 {
        if self.span() <= 0.0 || !self.kbd_step.is_finite() || self.kbd_step <= 0.0 {
            return self.min;
        }
        let base = if current.is_nan() { self.min } else { current };
        let target = base + f64::from(delta) * self.kbd_step;
        let next = if self.explicit_kbd_step.is_some() {
            self.finish(target.clamp(self.min, self.max))
        } else {
            self.snap(target)
        };
        let clamped_base = self.finish(base);
        if (delta > 0 && next < clamped_base) || (delta < 0 && next > clamped_base) {
            clamped_base
        } else {
            next
        }
    }

    pub(super) fn limit(self, to_max: bool) -> f64 {
        if to_max { self.max } else { self.min }
    }

    pub(super) fn value_from_a11y(self, current: f64, target: f64) -> f64 {
        if !target.is_finite() {
            return current;
        }
        self.snap(target)
    }

    pub(super) fn a11y_value(self) -> f64 {
        if self.mixed { f64::NAN } else { self.value }
    }
}

pub(super) fn emit_slider_action(
    b: SliderCore,
    live: &Cell<f64>,
    sink: &SliderSink,
    s: StateAccess<'_>,
    next: f64,
    tx: &mut Tx,
) {
    if b.span() > 0.0 && (b.mixed || next != live.get()) {
        live.set(next);
        sink.call(s, next, SliderChangePhase::Commit, tx);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handle_drag_f64(
    b: SliderCore,
    live: &Cell<f64>,
    s: StateAccess<'_>,
    d: &mut Drag,
    tx: &mut Tx,
    on_change: Option<&SliderSink>,
    on_cancel: Option<&TxHandler>,
) {
    if b.span() <= 0.0 {
        return;
    }
    let rtl = d.direction() == Direction::Rtl;
    let logical = |x: f32| if rtl { d.w - x } else { x };
    let travel = (d.w.max(b.knob) - b.knob).max(0.0);
    let (start_lx, cur_lx) = (logical(d.start_x), logical(d.x));
    let to_value = |lx: f32| b.value_from_frac(pointer_frac_f64(lx, b.knob, travel));
    let dragged_value = |pre: f64, grabbed: bool| {
        if !grabbed {
            to_value(cur_lx)
        } else if cur_lx == start_lx || travel <= 0.0 || !start_lx.is_finite() {
            pre
        } else {
            let delta = (f64::from(cur_lx) - f64::from(start_lx)) / f64::from(travel);
            b.value_from_frac(b.frac_f64(pre) + delta)
        }
    };
    match d.phase {
        Phase::Down => {
            let (pre, jump) = if b.mixed {
                (f64::NAN, true)
            } else {
                let pre = live.get();
                let outside =
                    b.knobless || knob_grab_offset(start_lx, b.frac(pre), b.knob, travel).is_none();
                (pre, outside)
            };
            d.data = pre as f32;
            d.set_data_rect(pack_f64(pre));
            d.set_data_xy([0.0, if jump { 0.0 } else { 1.0 }]);
            if jump && cur_lx.is_finite() {
                let next = to_value(cur_lx);
                if b.mixed || next != live.get() {
                    live.set(next);
                    d.set_data_xy([1.0, 0.0]);
                    if let Some(f) = on_change {
                        f.call(s, next, SliderChangePhase::Live, tx);
                    }
                }
            }
        }
        Phase::Move => {
            if !cur_lx.is_finite() {
                return;
            }
            let pre = unpack_f64(d.data_rect());
            let grabbed_f = d.data_xy()[1];
            let next = dragged_value(pre, grabbed_f != 0.0);
            if next != live.get() {
                live.set(next);
                d.set_data_xy([1.0, grabbed_f]);
                tx.instant();
                if let Some(f) = on_change {
                    f.call(s, next, SliderChangePhase::Live, tx);
                }
            }
        }
        Phase::Up => {
            let pre = unpack_f64(d.data_rect());
            let started_mixed = pre.is_nan();
            let [moved_f, grabbed_f] = d.data_xy();
            let moved = moved_f != 0.0;
            if d.cancelled() {
                live.set(if started_mixed { b.value } else { pre });
                if let Some(cancel) = on_cancel {
                    cancel.call(s, tx);
                } else if !started_mixed
                    && moved
                    && let Some(f) = on_change
                {
                    f.call(s, pre, SliderChangePhase::Cancel, tx);
                }
            } else if cur_lx.is_finite() {
                let next = dragged_value(pre, grabbed_f != 0.0);
                if started_mixed || moved || next != pre {
                    live.set(next);
                    if let Some(f) = on_change {
                        f.call(s, next, SliderChangePhase::Commit, tx);
                    }
                }
            }
        }
    }
}
