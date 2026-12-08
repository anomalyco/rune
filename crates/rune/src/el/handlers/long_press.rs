//! First-class long-press gesture setters on [`El`]: [`El::on_long_press`],
//! [`El::on_long_press_handler`], [`El::long_press_delay`], [`El::on_long_press_drag`], and
//! [`El::on_long_press_drag_handler`].

use std::time::Duration;

use super::*;
use crate::el::handler_set::LongPressSpec;

impl El {
    /// Fires once when a primary pointer press (touch, mouse, or pen) stays held within movement
    /// slop on this element (or a descendant without its own long-press handler) for the element's
    /// hold threshold ([`El::long_press_delay`], defaulting to `Runtime::touch_long_press()`, 0.5 s).
    ///
    /// Decoupled from [`El::on_secondary_press`] and in-app payload drags: on hold, explicit
    /// `on_long_press` / `on_long_press_drag` wins over `on_secondary_press` (and over
    /// `drag_payload` declared on the same element), cancels any active [`El::on_drag`], and
    /// suppresses [`El::on_press`] / [`El::on_double_press`] when the pointer lifts. Use existing
    /// `press_fill` / `press_motion` for pre-threshold visual feedback.
    ///
    /// Replacing an existing handler overwrites it; use [`El::on_long_press_handler`] to attach a
    /// pre-erased [`PointerHandler`] without an extra `Rc`.
    pub fn on_long_press<S: 'static>(
        mut self,
        f: impl Fn(&mut S, PointerEvent, &mut Tx) + 'static,
    ) -> Self {
        self.handlers
            .long_press
            .get_or_insert_with(Default::default)
            .on_press = Some(Rc::new(move |s, p, tx| f(downcast::<S>(s), p, tx)));
        self
    }

    /// [`El::on_long_press`] accepting a pre-erased [`PointerHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_long_press_handler(mut self, handler: PointerHandler) -> Self {
        self.handlers
            .long_press
            .get_or_insert_with(Default::default)
            .on_press = Some(handler.0);
        self
    }

    /// Overrides the hold duration before [`El::on_long_press`] or [`El::on_long_press_drag`]
    /// fires on this element.
    ///
    /// Any positive finite duration overrides `Runtime::touch_long_press()` (0.5 s by default) for
    /// both touch and mouse/pen holds (and uses Rune's own hold timer on web instead of the
    /// browser's `contextmenu` timing). Passing [`Duration::ZERO`] clears the override so the
    /// runtime default applies.
    pub fn long_press_delay(mut self, delay: Duration) -> Self {
        let secs = delay.as_secs_f64();
        let sanitized = (secs.is_finite() && secs > 0.0).then_some(secs);
        if let Some(spec) = self.handlers.long_press.as_deref_mut() {
            spec.delay = sanitized;
        } else if sanitized.is_some() {
            self.handlers.long_press = Some(Box::new(LongPressSpec {
                on_press: None,
                on_drag: None,
                delay: sanitized,
            }));
        }
        self
    }

    /// Begins a drag stream once a primary pointer press (touch, mouse, or pen) stays held within
    /// movement slop for the element's hold threshold ([`El::long_press_delay`], defaulting to
    /// `Runtime::touch_long_press()`, 0.5 s).
    ///
    /// Delivers [`Phase::Down`] at the hold threshold (with `dx == 0.0`, `dy == 0.0`),
    /// [`Phase::Move`] as the pointer moves, and [`Phase::Up`] on release—or a cancelled
    /// [`Phase::Up`] (`Drag::cancelled()`, with `Drag::escaped()` on Escape) on unmount, inert,
    /// window focus loss, modal open, or `cancel_pointer`, matching [`El::on_drag`] and
    /// [`El::on_edge_drag`]. When combined with [`El::on_long_press`] on the same element,
    /// `on_long_press` fires first at the threshold, followed immediately by `Phase::Down`.
    pub fn on_long_press_drag<S: 'static>(
        mut self,
        f: impl Fn(&mut S, &mut Drag, &mut Tx) + 'static,
    ) -> Self {
        self.handlers
            .long_press
            .get_or_insert_with(Default::default)
            .on_drag = Some(Rc::new(move |s, d, tx| f(downcast::<S>(s), d, tx)));
        self
    }

    /// [`El::on_long_press_drag`] accepting a pre-erased [`DragHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_long_press_drag_handler(mut self, handler: DragHandler) -> Self {
        self.handlers
            .long_press
            .get_or_insert_with(Default::default)
            .on_drag = Some(handler.0);
        self
    }
}
