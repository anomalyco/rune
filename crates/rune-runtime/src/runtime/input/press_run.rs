//! Counting a run of presses, as AppKit's `clickCount` does: one rule for an element's
//! [`Drag::clicks`], a text field's and selectable text's word and line clicks, the titlebar's
//! double click and the first click an `on_double_press` pairs with.
use super::*;

/// `b` is within the multi-tap slop of `a`: `TOUCH_MULTI_TAP_SLOP` (Euclidean) for touch taps,
/// and `CLICK_SLOP` (per axis) for mouse/pen clicks.
#[doc(hidden)] pub fn within_slop(a: (f32, f32), b: (f32, f32), touch: bool) -> bool {
    if touch {
        (b.0 - a.0).hypot(b.1 - a.1) <= pointer::TOUCH_MULTI_TAP_SLOP
    } else {
        (b.0 - a.0).abs() <= CLICK_SLOP && (b.1 - a.1).abs() <= CLICK_SLOP
    }
}

/// `b` is within the single-press movement drift slop of `a`: `TOUCH_SLOP` (Euclidean) for a
/// held touch contact, and `CLICK_SLOP` (per axis) for mouse/pen.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn within_drag_slop(a: (f32, f32), b: (f32, f32), touch: bool) -> bool {
    within_drag_slop_of(a, b, touch, None)
}

/// `b` is within the single-press movement drift slop of `a`: `TOUCH_SLOP` (Euclidean) for a
/// held touch contact, and `click_slop` (falling back to `CLICK_SLOP`, per axis) for mouse/pen.
#[doc(hidden)] pub fn within_drag_slop_of(
    a: (f32, f32),
    b: (f32, f32),
    touch: bool,
    click_slop: Option<f32>,
) -> bool {
    if touch {
        (b.0 - a.0).hypot(b.1 - a.1) <= touch_machine::TOUCH_SLOP
    } else {
        let slop = click_slop.unwrap_or(CLICK_SLOP);
        (b.0 - a.0).abs() <= slop && (b.1 - a.1).abs() <= slop
    }
}

/// A press at `point` at `now` (clock seconds) carries on a run whose last press went down at
/// `then` at `was`: within `interval` of it and within the modality's multi-tap slop.
#[doc(hidden)] pub fn follows(
    then: f64,
    was: (f32, f32),
    now: f64,
    point: (f32, f32),
    interval: f64,
    touch: bool,
) -> bool {
    now - then <= interval && within_slop(was, point, touch)
}

/// The run's last press: its element, button, pointer modality, time (clock seconds), window point
/// and count.
struct Last {
    #[doc(hidden)] pub path: String,
    #[doc(hidden)] pub button: crate::PointerButton,
    #[doc(hidden)] pub touch: bool,
    at: f64,
    point: (f32, f32),
    count: u32,
}

#[derive(Default)]
#[doc(hidden)] pub struct PressRun {
    last: Option<Last>,
}

impl PressRun {
    /// Counts a primary press on `path` at `now`: one more than the last press when that was
    /// also primary with the same `touch` modality on the same element and the press [`follows`]
    /// it, else 1.
    #[doc(hidden)] pub fn press(
        &mut self,
        path: &str,
        now: f64,
        point: (f32, f32),
        interval: f64,
        touch: bool,
    ) -> u32 {
        self.press_button(path, crate::PointerButton::Primary, now, point, interval, touch)
    }

    /// Counts a press of `button` on `path` at `now`: one more than the last press when that was
    /// the same button and `touch` modality on the same element and the press [`follows`] it,
    /// else 1.
    #[doc(hidden)] pub fn press_button(
        &mut self,
        path: &str,
        button: crate::PointerButton,
        now: f64,
        point: (f32, f32),
        interval: f64,
        touch: bool,
    ) -> u32 {
        match &mut self.last {
            Some(last)
                if last.path == path
                    && last.button == button
                    && last.touch == touch
                    && follows(last.at, last.point, now, point, interval, touch) =>
            {
                (last.at, last.point) = (now, point);
                last.count += 1;
                last.count
            }
            _ => {
                self.last = Some(Last { path: path.to_owned(), button, touch, at: now, point, count: 1 });
                1
            }
        }
    }

    /// A press that dragged, another button's press, a press elsewhere or a reset ends the run.
    #[doc(hidden)] pub fn clear(&mut self) { self.last = None; }

    /// Ends the run unless its last press was on `path`.
    #[cfg_attr(not(any(feature = "text-selection", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn keep_on(&mut self, path: Option<&str>) {
        if self.last.as_ref().is_some_and(|l| Some(l.path.as_str()) != path) { self.last = None; }
    }
}

/// Consecutive pointer click runs for down-time drags/clicks, lift-time touch taps (matching
/// `selection_down` and `input_tap_up`), and mouse secondary activations.
#[derive(Default)]
#[doc(hidden)] pub struct ClickRuns {
    #[doc(hidden)] pub press: PressRun,
    #[doc(hidden)] pub touch_tap: PressRun,
    #[doc(hidden)] pub secondary: PressRun,
}

impl ClickRuns {
    /// Counts a pointer-down press of `button` on `path` (for `Drag::clicks` and non-touch
    /// `Tx::press_clicks`). Non-touch presses reset any touch-tap run; non-secondary presses
    /// reset any secondary press run.
    #[doc(hidden)] pub fn press_button(
        &mut self,
        path: &str,
        button: crate::PointerButton,
        now: f64,
        point: (f32, f32),
        interval: f64,
        touch: bool,
    ) -> u32 {
        if !touch {
            self.touch_tap.clear();
        }
        if button != crate::PointerButton::Secondary {
            self.secondary.clear();
        }
        self.press.press_button(path, button, now, point, interval, touch)
    }

    /// Counts a touch tap at finger lift on `path`, matching `selection_down` and `input_tap_up`.
    #[doc(hidden)] pub fn touch_tap(
        &mut self,
        path: &str,
        button: crate::PointerButton,
        now: f64,
        point: (f32, f32),
        interval: f64,
    ) -> u32 {
        self.secondary.clear();
        self.touch_tap.press_button(path, button, now, point, interval, true)
    }

    /// Counts a mouse secondary-button activation on `path`. When `clear_primary` is true (no
    /// secondary drag owns `self.press`), clears `self.press` so an intervening secondary click
    /// breaks any primary or middle run.
    #[doc(hidden)] pub fn secondary_press(
        &mut self,
        path: &str,
        now: f64,
        point: (f32, f32),
        interval: f64,
        clear_primary: bool,
    ) -> u32 {
        self.touch_tap.clear();
        if clear_primary {
            self.press.clear();
        }
        self.secondary
            .press_button(path, crate::PointerButton::Secondary, now, point, interval, false)
    }

    /// Clears only the lift-time touch-tap run (for example when a touch lifts outside its target).
    #[doc(hidden)] pub fn clear_touch_tap(&mut self) {
        self.touch_tap.clear();
    }

    /// Clears every consecutive press run.
    #[doc(hidden)] pub fn clear(&mut self) {
        self.press.clear();
        self.touch_tap.clear();
        self.secondary.clear();
    }
}

impl RuntimeCore {
    /// Sets the double-click interval (seconds) used to count consecutive presses and reported by
    /// [`Cx::double_click_interval`] and [`Tx::double_click_interval`]. Non-finite values or values
    /// outside `0.05..=5.0` s fall back to `0.5` s. Returns whether the stored interval changed; a
    /// change marks the view dirty and invalidates memos and virtual rows.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn set_system_double_click_interval(&mut self, secs: f64) -> bool {
        let clean = crate::platform::preferences::sanitize_double_click_interval(secs);
        if clean.to_bits() == self.double_click_interval.to_bits() {
            return false;
        }
        self.double_click_interval = clean;
        self.host.languages_gen = self.host.languages_gen.wrapping_add(1);
        self.commit.dirty = true;
        true
    }
}
