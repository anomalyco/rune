//! Minimal browser scheduling primitives: `requestAnimationFrame`, `setTimeout`, and
//! `queueMicrotask` with panic-safe [`DetachGuard`] cancellation.
//!
//! Timer and animation-frame handles stay opaque `JsValue`s paired with the receiver and cancel
//! function captured before scheduling so fake-clock IDs above `i32::MAX` are never truncated and
//! pre-`clock.install()` handles cancel against the original browser timer table.

use std::cell::Cell;
use std::rc::Rc;
use std::thread::LocalKey;

use js_sys::{Function, Reflect};
use wasm_bindgen::closure::{Closure, WasmClosure};
use wasm_bindgen::{JsCast, JsValue};
use web_sys::Window;

use super::detach::{DetachGuard, current_detach_epoch};

type TimeoutCallback = Rc<Cell<Option<Box<dyn FnOnce()>>>>;

thread_local! {
    static SET_TIMEOUT: JsValue = JsValue::from_str("setTimeout");
    static CLEAR_TIMEOUT: JsValue = JsValue::from_str("clearTimeout");
    static REQUEST_ANIMATION_FRAME: JsValue = JsValue::from_str("requestAnimationFrame");
    static CANCEL_ANIMATION_FRAME: JsValue = JsValue::from_str("cancelAnimationFrame");
}

fn get_fn(target: &JsValue, key: &'static LocalKey<JsValue>) -> Option<Function> {
    key.with(|name| Reflect::get(target, name).ok()?.dyn_into::<Function>().ok())
}

struct CancelHandle {
    target: JsValue,
    cancel_fn: Option<Function>,
    id: JsValue,
}

impl CancelHandle {
    fn cancel(self) -> bool {
        let Some(cancel_fn) = self.cancel_fn else {
            return false;
        };
        cancel_fn.call1(&self.target, &self.id).is_ok()
    }
}

struct CancelSlot {
    pending: Cell<Option<CancelHandle>>,
    uncancelled: Cell<bool>,
}

impl CancelSlot {
    const fn new() -> Self {
        Self {
            pending: Cell::new(None),
            uncancelled: Cell::new(false),
        }
    }

    fn is_armed(&self) -> bool {
        if let Some(handle) = self.pending.take() {
            self.pending.set(Some(handle));
            true
        } else {
            false
        }
    }

    fn set(&self, handle: CancelHandle) {
        self.pending.set(Some(handle));
    }

    fn clear_fired(&self) {
        let _ = self.pending.take();
    }

    fn cancel_handle(&self, handle: CancelHandle) {
        if !handle.cancel() {
            self.uncancelled.set(true);
        }
    }

    fn cancel(&self) {
        if let Some(handle) = self.pending.take() {
            self.cancel_handle(handle);
        }
    }

    fn can_drop_closure(&self) -> bool {
        !self.uncancelled.get()
    }
}

fn schedule_raf(window: &Window, callback: &JsValue) -> Option<CancelHandle> {
    let target: &JsValue = window.as_ref();
    let schedule_fn = get_fn(target, &REQUEST_ANIMATION_FRAME)?;
    let cancel_fn = get_fn(target, &CANCEL_ANIMATION_FRAME);
    let id = schedule_fn.call1(target, callback).ok()?;
    Some(CancelHandle {
        target: target.clone(),
        cancel_fn,
        id,
    })
}

fn schedule_timeout(window: &Window, callback: &JsValue, delay_ms: i32) -> Option<CancelHandle> {
    let target: &JsValue = window.as_ref();
    let schedule_fn = get_fn(target, &SET_TIMEOUT)?;
    let cancel_fn = get_fn(target, &CLEAR_TIMEOUT);
    let delay = JsValue::from_f64(f64::from(delay_ms.max(0)));
    let id = schedule_fn.call2(target, callback, &delay).ok()?;
    Some(CancelHandle {
        target: target.clone(),
        cancel_fn,
        id,
    })
}

fn drop_or_disarm<T: ?Sized + WasmClosure>(cancelled: bool, closure: Closure<T>) {
    if cancelled {
        drop(closure);
    } else {
        closure.forget();
    }
}

/// Coalesced `requestAnimationFrame` handle whose pending callback is cancelled on drop or
/// [`detach_all_web_listeners`](super::detach_all_web_listeners).
pub(crate) struct AnimationFrameRequest {
    window: Window,
    closure: Option<Closure<dyn FnMut()>>,
    slot: Rc<CancelSlot>,
    active: Rc<Cell<bool>>,
    fire_gen: Rc<Cell<u64>>,
    _detach: DetachGuard,
}

impl AnimationFrameRequest {
    /// Creates an unarmed animation-frame request invoking `on_frame` on each fired frame.
    pub(crate) fn new(window: Window, mut on_frame: impl FnMut() + 'static) -> Self {
        let slot = Rc::new(CancelSlot::new());
        let active = Rc::new(Cell::new(true));
        let fire_gen = Rc::new(Cell::new(0u64));
        let epoch = current_detach_epoch();
        let closure = Closure::new({
            let slot = Rc::clone(&slot);
            let active = Rc::clone(&active);
            let fire_gen = Rc::clone(&fire_gen);
            move || {
                fire_gen.set(fire_gen.get().wrapping_add(1));
                slot.clear_fired();
                if active.get() && current_detach_epoch() == epoch {
                    on_frame();
                }
            }
        });
        let detach_slot = Rc::clone(&slot);
        let detach_active = Rc::clone(&active);
        let _detach = DetachGuard::new(move || {
            detach_active.set(false);
            detach_slot.cancel();
        });
        Self {
            window,
            closure: Some(closure),
            slot,
            active,
            fire_gen,
            _detach,
        }
    }

    /// Requests a single browser animation frame if one is not already armed.
    pub(crate) fn request(&self) {
        if !self.active.get() || self.slot.is_armed() {
            return;
        }
        let before = self.fire_gen.get();
        if let Some(closure) = &self.closure
            && let Some(handle) = schedule_raf(&self.window, closure.as_ref())
            && self.fire_gen.get() == before
        {
            if !self.active.get() || self.slot.is_armed() {
                self.slot.cancel_handle(handle);
            } else {
                self.slot.set(handle);
            }
        }
    }

    /// Cancels any armed animation frame immediately.
    pub(crate) fn cancel(&self) {
        self.slot.cancel();
    }
}

impl Drop for AnimationFrameRequest {
    fn drop(&mut self) {
        self.active.set(false);
        self.slot.cancel();
        if let Some(closure) = self.closure.take() {
            drop_or_disarm(self.slot.can_drop_closure(), closure);
        }
    }
}

/// One-shot `window.setTimeout` handle cancelled automatically on drop or
/// [`detach_all_web_listeners`](super::detach_all_web_listeners).
pub(crate) struct TimeoutRequest {
    closure: Option<Closure<dyn FnMut()>>,
    slot: Rc<CancelSlot>,
    active: Rc<Cell<bool>>,
    cb: TimeoutCallback,
    _detach: DetachGuard,
}

impl TimeoutRequest {
    /// Schedules `on_timeout` after `delay_ms` milliseconds (clamped to `[0, i32::MAX]`).
    pub(crate) fn new(window: Window, delay_ms: i32, on_timeout: impl FnOnce() + 'static) -> Self {
        let slot = Rc::new(CancelSlot::new());
        let active = Rc::new(Cell::new(true));
        let fired = Rc::new(Cell::new(false));
        let cb: TimeoutCallback = Rc::new(Cell::new(Some(Box::new(on_timeout))));
        let epoch = current_detach_epoch();
        let closure = Closure::new({
            let slot = Rc::clone(&slot);
            let active = Rc::clone(&active);
            let fired = Rc::clone(&fired);
            let cb = Rc::clone(&cb);
            move || {
                fired.set(true);
                slot.clear_fired();
                let f = cb.take();
                if active.get()
                    && current_detach_epoch() == epoch
                    && let Some(f) = f
                {
                    f();
                }
            }
        });
        let detach_slot = Rc::clone(&slot);
        let detach_active = Rc::clone(&active);
        let detach_cb = Rc::clone(&cb);
        let _detach = DetachGuard::new(move || {
            detach_active.set(false);
            let _ = detach_cb.take();
            detach_slot.cancel();
        });
        if let Some(handle) = schedule_timeout(&window, closure.as_ref(), delay_ms) {
            if !fired.get() {
                if !active.get() {
                    slot.cancel_handle(handle);
                } else {
                    slot.set(handle);
                }
            }
        } else {
            let _ = cb.take();
        }
        Self {
            closure: Some(closure),
            slot,
            active,
            cb,
            _detach,
        }
    }
}

impl Drop for TimeoutRequest {
    fn drop(&mut self) {
        self.active.set(false);
        let _ = self.cb.take();
        self.slot.cancel();
        if let Some(closure) = self.closure.take() {
            drop_or_disarm(self.slot.can_drop_closure(), closure);
        }
    }
}

/// Schedules a one-shot microtask via `window.queueMicrotask`, automatically suppressed if
/// [`detach_all_web_listeners`](super::detach_all_web_listeners) runs before the microtask fires.
pub(crate) fn schedule_microtask(window: &Window, callback: impl FnOnce() + 'static) {
    let epoch = current_detach_epoch();
    let js_fn = Closure::once_into_js(move || {
        if current_detach_epoch() == epoch {
            callback();
        }
    });
    window.queue_microtask(js_fn.unchecked_ref());
}
