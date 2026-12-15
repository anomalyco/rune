//! Minimal browser scheduling primitives: `requestAnimationFrame`, `setTimeout`, and
//! `queueMicrotask` with panic-safe [`DetachGuard`] cancellation.

use std::cell::Cell;
use std::rc::Rc;

use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::Window;

use super::detach::{DetachGuard, current_detach_epoch};

/// Coalesced `requestAnimationFrame` handle whose pending callback is cancelled on drop or
/// [`detach_all_web_listeners`](super::detach_all_web_listeners).
pub(crate) struct AnimationFrameRequest {
    window: Window,
    closure: Closure<dyn FnMut()>,
    handle: Rc<Cell<Option<i32>>>,
    _detach: DetachGuard,
}

impl AnimationFrameRequest {
    /// Creates an unarmed animation-frame request invoking `on_frame` on each fired frame.
    pub(crate) fn new(window: Window, mut on_frame: impl FnMut() + 'static) -> Self {
        let handle = Rc::new(Cell::new(None));
        let epoch = current_detach_epoch();
        let closure = Closure::new({
            let handle = Rc::clone(&handle);
            move || {
                handle.set(None);
                if current_detach_epoch() == epoch {
                    on_frame();
                }
            }
        });
        let detach_window = window.clone();
        let detach_handle = Rc::clone(&handle);
        let _detach = DetachGuard::new(move || {
            if let Some(id) = detach_handle.take() {
                detach_window.cancel_animation_frame(id).ok();
            }
        });
        Self { window, closure, handle, _detach }
    }

    /// Requests a single browser animation frame if one is not already armed.
    pub(crate) fn request(&self) {
        if self.handle.get().is_none()
            && let Ok(id) = self.window.request_animation_frame(self.closure.as_ref().unchecked_ref())
        {
            self.handle.set(Some(id));
        }
    }

    /// Cancels any armed animation frame immediately.
    pub(crate) fn cancel(&self) {
        if let Some(id) = self.handle.take() {
            self.window.cancel_animation_frame(id).ok();
        }
    }
}

impl Drop for AnimationFrameRequest {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// One-shot `window.setTimeout` handle cancelled automatically on drop or
/// [`detach_all_web_listeners`](super::detach_all_web_listeners).
pub(crate) struct TimeoutRequest {
    window: Window,
    _closure: Closure<dyn FnMut()>,
    handle: Rc<Cell<Option<i32>>>,
    _detach: DetachGuard,
}

impl TimeoutRequest {
    /// Schedules `on_timeout` after `delay_ms` milliseconds (clamped to `[0, i32::MAX]`).
    pub(crate) fn new(window: Window, delay_ms: i32, on_timeout: impl FnOnce() + 'static) -> Self {
        let handle = Rc::new(Cell::new(None));
        let epoch = current_detach_epoch();
        let mut cb = Some(on_timeout);
        let closure = Closure::new({
            let handle = Rc::clone(&handle);
            move || {
                handle.set(None);
                if current_detach_epoch() == epoch
                    && let Some(f) = cb.take()
                {
                    f();
                }
            }
        });
        let id = window
            .set_timeout_with_callback_and_timeout_and_arguments_0(
                closure.as_ref().unchecked_ref(),
                delay_ms.max(0),
            )
            .ok();
        handle.set(id);
        let detach_window = window.clone();
        let detach_handle = Rc::clone(&handle);
        let _detach = DetachGuard::new(move || {
            if let Some(id) = detach_handle.take() {
                detach_window.clear_timeout_with_handle(id);
            }
        });
        Self { window, _closure: closure, handle, _detach }
    }
}

impl Drop for TimeoutRequest {
    fn drop(&mut self) {
        if let Some(id) = self.handle.take() {
            self.window.clear_timeout_with_handle(id);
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