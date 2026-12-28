//! First-class long-press gesture setters on [`El`]: [`El::on_long_press`],
//! [`El::on_long_press_handler`], [`El::long_press_delay`], [`El::long_press_pointer_kinds`],
//! [`El::on_long_press_drag`], and [`El::on_long_press_drag_handler`].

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
    /// Also fires from the keyboard or a TV remote when this focused non-input element is held with
    /// unmodified `Enter` (including Android `KEYCODE_DPAD_CENTER` and tvOS `Select`, when the
    /// element accepts Return) or `Space`: `on_press` waits for key-up, holding past the threshold
    /// fires `on_long_press` once at the element's centre with [`Tx::by_keys`] set to `true` and
    /// suppresses `on_press` on release, and moving focus, pressing another key, losing window
    /// focus, or pressing a pointer cancels the hold.
    ///
    /// Replacing an existing handler overwrites it; use [`El::on_long_press_handler`] to attach a
    /// pre-erased [`PointerHandler`] without an extra `Rc`.
    #[inline] pub fn on_long_press<S: 'static>(
        self,
        f: impl Fn(&mut S, PointerEvent, &mut Tx) + 'static,
    ) -> Self {
        let handler = <PointerFn as super::zst_cache::CachedHandler>::get_or_init::<
            OnLongPress, S, _,
        >(f, |f| -> PointerFn {
            Rc::new(move |s, p, tx| f(downcast::<S>(s), p, tx))
        });
        self.on_long_press_handler(PointerHandler(handler))
    }

    /// [`El::on_long_press`] accepting a pre-erased [`PointerHandler`] without an extra `Rc`.
    #[inline(never)]
    pub fn on_long_press_handler(mut self, handler: PointerHandler) -> Self {
        rune_core::render_used::mark_layer_isolation();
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
        let mut updated = false;
        if let Some(rare) = self
            .handlers
            .get_mut_if_some()
            .and_then(|h| h.rare_mut_if_some())
        {
            if let Some(spec) = rare.long_press.as_deref_mut() {
                spec.delay = sanitized;
                updated = true;
            }
            if updated && rare.long_press.as_deref().is_some_and(LongPressSpec::is_default_empty) {
                rare.long_press = None;
            }
        }
        if !updated && sanitized.is_some() {
            self.handlers.long_press = Some(Box::new(LongPressSpec {
                delay: sanitized,
                ..LongPressSpec::default()
            }));
        }
        self
    }

    /// Restricts which [`PointerKind`] inputs may arm [`El::on_long_press`] and
    /// [`El::on_long_press_drag`] on this element.
    ///
    /// Defaults to all pointer kinds (`[PointerKind::Mouse, PointerKind::Touch, PointerKind::Pen]`).
    /// Order-independent with [`El::on_long_press`], [`El::on_long_press_handler`],
    /// [`El::on_long_press_drag`], [`El::on_long_press_drag_handler`], and
    /// [`El::long_press_delay`]. Passing an empty iterator prevents any pointer kind from arming
    /// long press on this element.
    ///
    /// When a pointer press hits an enabled element with a long-press handler whose allowed kinds
    /// exclude that pointer's [`PointerKind`] (for example a `[PointerKind::Touch]` image link
    /// held with a mouse or pen), long-press resolution stops at that element without arming or
    /// bubbling to ancestor long-press handlers, keeping the press an ordinary click or drag.
    #[inline] pub fn long_press_pointer_kinds(self, kinds: impl IntoIterator<Item = PointerKind>) -> Self {
        self.long_press_pointer_kinds_inner(LongPressSpec::pointer_kinds_mask(kinds))
    }

    #[inline(never)]
    fn long_press_pointer_kinds_inner(mut self, mask: u8) -> Self {
        let mut updated = false;
        if let Some(rare) = self
            .handlers.get_mut_if_some()
            .and_then(|h| h.rare_mut_if_some())
        {
            if let Some(spec) = rare.long_press.as_deref_mut() {
                spec.pointer_kinds = mask;
                updated = true;
            }
            if updated && rare.long_press.as_deref().is_some_and(LongPressSpec::is_default_empty) {
                rare.long_press = None;
            }
        }
        if !updated && mask != LongPressSpec::ALL_POINTER_KINDS {
            self.handlers.long_press = Some(Box::new(LongPressSpec {
                pointer_kinds: mask,
                ..LongPressSpec::default()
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
    #[inline] pub fn on_long_press_drag<S: 'static>(
        self,
        f: impl Fn(&mut S, &mut Drag, &mut Tx) + 'static,
    ) -> Self {
        let handler = <DragFn as super::zst_cache::CachedHandler>::get_or_init::<
            OnLongPressDrag, S, _,
        >(f, |f| -> DragFn {
            Rc::new(move |s, d, tx| f(downcast::<S>(s), d, tx))
        });
        self.on_long_press_drag_handler(DragHandler(handler))
    }

    /// [`El::on_long_press_drag`] accepting a pre-erased [`DragHandler`] without an extra `Rc`.
    #[inline(never)]
    pub fn on_long_press_drag_handler(mut self, handler: DragHandler) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.handlers
            .long_press
            .get_or_insert_with(Default::default)
            .on_drag = Some(handler.0);
        self
    }
}

struct OnLongPress;
struct OnLongPressDrag;
