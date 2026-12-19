//! Opaque browser timer, animation-frame, and idle-callback handles paired with registration-time
//! cancel functions.
//!
//! `web-sys` timer wrappers type JS timer IDs as `i32`, which truncates fake-clock IDs above
//! `i32::MAX` (such as Playwright's `1_000_000_000_000+`) via `| 0` and causes `clearTimeout` /
//! `cancelAnimationFrame` to miss. Calling `window.clearTimeout` at drop time also misses when a
//! harness swaps global timer functions (e.g. `page.clock.install()`) between scheduling and
//! cancellation.
//!
//! Every helper here reads both the schedule and cancel functions from `target` via
//! `js_sys::Reflect` before calling the scheduler, keeps the returned ID as an opaque `JsValue`,
//! and avoids `inline_js` so split `wasm32` main-only chunks emit no extra JS snippets.

#![forbid(unsafe_code)]

use std::cell::Cell;
use std::panic::AssertUnwindSafe;
use std::rc::Rc;

use js_sys::{Function, Reflect};
use wasm_bindgen::closure::{Closure, WasmClosure};
use wasm_bindgen::{JsCast, JsValue};

crate::tls::thread_local! {
    static SET_TIMEOUT: JsValue = JsValue::from_str("setTimeout");
    static CLEAR_TIMEOUT: JsValue = JsValue::from_str("clearTimeout");
    static SET_INTERVAL: JsValue = JsValue::from_str("setInterval");
    static CLEAR_INTERVAL: JsValue = JsValue::from_str("clearInterval");
    static REQUEST_ANIMATION_FRAME: JsValue = JsValue::from_str("requestAnimationFrame");
    static CANCEL_ANIMATION_FRAME: JsValue = JsValue::from_str("cancelAnimationFrame");
    static REQUEST_IDLE_CALLBACK: JsValue = JsValue::from_str("requestIdleCallback");
    static CANCEL_IDLE_CALLBACK: JsValue = JsValue::from_str("cancelIdleCallback");
}

fn get_fn(target: &JsValue, key: &'static crate::tls::LocalKey<JsValue>) -> Option<Function> {
    key.with(|name| Reflect::get(target, name).ok()?.dyn_into::<Function>().ok())
}

/// Opaque JS timer/frame/idle handle paired with the receiver and cancel function captured when
/// the callback was registered.
#[derive(Clone, Debug)]
pub struct WebTimerCancel {
    target: JsValue,
    cancel_fn: Option<Function>,
    id: JsValue,
}

impl WebTimerCancel {
    /// Cancels the scheduled callback against the captured receiver and cancel function.
    ///
    /// Returns `true` when the cancel function existed at registration time and returned without
    /// throwing.
    pub fn cancel(&self) -> bool {
        let Some(cancel_fn) = &self.cancel_fn else {
            return false;
        };
        cancel_fn.call1(&self.target, &self.id).is_ok()
    }
}

fn schedule_with_delay(
    target: &JsValue,
    schedule_key: &'static crate::tls::LocalKey<JsValue>,
    cancel_key: &'static crate::tls::LocalKey<JsValue>,
    callback: &JsValue,
    delay_ms: i32,
) -> Option<WebTimerCancel> {
    let schedule_fn = get_fn(target, schedule_key)?;
    let cancel_fn = get_fn(target, cancel_key);
    let delay = JsValue::from_f64(f64::from(delay_ms.max(0)));
    let id = schedule_fn.call2(target, callback, &delay).ok()?;
    Some(WebTimerCancel {
        target: target.clone(),
        cancel_fn,
        id,
    })
}

/// Schedules a one-shot `setTimeout` on `target` (clamping negative `delay_ms` to `0`).
pub fn set_timeout(target: &JsValue, callback: &JsValue, delay_ms: i32) -> Option<WebTimerCancel> {
    schedule_with_delay(target, &SET_TIMEOUT, &CLEAR_TIMEOUT, callback, delay_ms)
}

/// Schedules a repeating `setInterval` on `target` (clamping negative `interval_ms` to `0`).
pub fn set_interval(
    target: &JsValue,
    callback: &JsValue,
    interval_ms: i32,
) -> Option<WebTimerCancel> {
    schedule_with_delay(
        target,
        &SET_INTERVAL,
        &CLEAR_INTERVAL,
        callback,
        interval_ms,
    )
}

/// Schedules a `requestAnimationFrame` callback on `target`.
pub fn request_animation_frame(target: &JsValue, callback: &JsValue) -> Option<WebTimerCancel> {
    let schedule_fn = get_fn(target, &REQUEST_ANIMATION_FRAME)?;
    let cancel_fn = get_fn(target, &CANCEL_ANIMATION_FRAME);
    let id = schedule_fn.call1(target, callback).ok()?;
    Some(WebTimerCancel {
        target: target.clone(),
        cancel_fn,
        id,
    })
}

/// Schedules a `requestIdleCallback` on `target`, passing `options` when `Some`.
pub fn request_idle_callback(
    target: &JsValue,
    callback: &JsValue,
    options: Option<&JsValue>,
) -> Option<WebTimerCancel> {
    let schedule_fn = get_fn(target, &REQUEST_IDLE_CALLBACK)?;
    let cancel_fn = get_fn(target, &CANCEL_IDLE_CALLBACK);
    let id = match options {
        Some(opts) => schedule_fn.call2(target, callback, opts).ok()?,
        None => schedule_fn.call1(target, callback).ok()?,
    };
    Some(WebTimerCancel {
        target: target.clone(),
        cancel_fn,
        id,
    })
}

/// Drops `closure` when `cancelled` is `true`; otherwise forgets it so a late browser tick invokes
/// a disarmed no-op shell instead of throwing `closure invoked recursively or after being dropped`.
pub fn drop_or_disarm_closure<T: ?Sized + WasmClosure>(cancelled: bool, closure: Closure<T>) {
    if cancelled {
        drop(closure);
    } else {
        closure.forget();
    }
}

struct OneShotState {
    handle: Cell<Option<WebTimerCancel>>,
    active: Cell<bool>,
    fired: Cell<bool>,
    uncancelled: Cell<bool>,
    cb: Cell<Option<Box<dyn FnOnce()>>>,
}

impl OneShotState {
    fn cancel(&self) {
        self.active.set(false);
        let _ = self.cb.take();
        if let Some(handle) = self.handle.take()
            && !handle.cancel()
        {
            self.uncancelled.set(true);
        }
    }
}

/// Owned one-shot browser timer, animation frame, or idle callback.
///
/// Dropping or calling [`cancel`](Self::cancel) before invocation drops the captured `FnOnce`
/// payload immediately and cancels the underlying handle against its registration-time cancel
/// function. When cancellation fails, the now-empty JS closure shell is forgotten via
/// [`drop_or_disarm_closure`] so a late tick runs a harmless no-op instead of throwing.
pub struct OneShotTimer {
    state: Rc<OneShotState>,
    closure: Option<Closure<dyn FnMut()>>,
}

impl OneShotTimer {
    fn arm(
        f: impl FnOnce() + 'static,
        schedule: impl FnOnce(&JsValue) -> Option<WebTimerCancel>,
    ) -> Option<Self> {
        let state = Rc::new(OneShotState {
            handle: Cell::new(None),
            active: Cell::new(true),
            fired: Cell::new(false),
            uncancelled: Cell::new(false),
            cb: Cell::new(Some(Box::new(f))),
        });
        let cb_state = AssertUnwindSafe(Rc::clone(&state));
        let closure = Closure::<dyn FnMut()>::new(move || {
            let _ = &cb_state;
            cb_state.fired.set(true);
            let _ = cb_state.handle.take();
            let cb = cb_state.cb.take();
            if cb_state.active.replace(false)
                && let Some(cb) = cb
            {
                cb();
            }
        });
        let Some(handle) = schedule(closure.as_ref()) else {
            let _ = state.cb.take();
            return None;
        };
        if !state.fired.get() {
            if !state.active.get() {
                if !handle.cancel() {
                    state.uncancelled.set(true);
                }
            } else {
                state.handle.set(Some(handle));
            }
        }
        Some(Self {
            state,
            closure: Some(closure),
        })
    }

    /// Schedules a one-shot `setTimeout` on `target` (clamping negative `delay_ms` to `0`).
    pub fn timeout(target: &JsValue, delay_ms: i32, f: impl FnOnce() + 'static) -> Option<Self> {
        Self::arm(f, |cb| set_timeout(target, cb, delay_ms))
    }

    /// Schedules a one-shot `requestAnimationFrame` on `target`.
    pub fn animation_frame(target: &JsValue, f: impl FnOnce() + 'static) -> Option<Self> {
        Self::arm(f, |cb| request_animation_frame(target, cb))
    }

    /// Schedules a one-shot `requestIdleCallback` on `target`, falling back to `setTimeout` with
    /// `fallback_ms` when `requestIdleCallback` is unavailable or fails.
    pub fn idle_or_timeout(
        target: &JsValue,
        options: Option<&JsValue>,
        fallback_ms: i32,
        f: impl FnOnce() + 'static,
    ) -> Option<Self> {
        Self::arm(f, |cb| {
            request_idle_callback(target, cb, options)
                .or_else(|| set_timeout(target, cb, fallback_ms))
        })
    }

    /// Returns `true` when the callback has not yet fired and has not been cancelled.
    pub fn is_pending(&self) -> bool {
        !self.state.fired.get() && self.state.active.get()
    }

    /// Cancels the scheduled callback, dropping its payload immediately and freeing the JS
    /// closure when cancellation succeeds.
    pub fn cancel(&mut self) {
        self.state.cancel();
        if let Some(closure) = self.closure.take() {
            drop_or_disarm_closure(!self.state.uncancelled.get(), closure);
        }
    }
}

impl Drop for OneShotTimer {
    fn drop(&mut self) {
        self.cancel();
    }
}

struct IntervalState {
    handle: Cell<Option<WebTimerCancel>>,
    active: Cell<bool>,
    uncancelled: Cell<bool>,
    cb: Cell<Option<Box<dyn FnMut()>>>,
}

impl IntervalState {
    fn cancel(&self) {
        self.active.set(false);
        let _ = self.cb.take();
        if let Some(handle) = self.handle.take()
            && !handle.cancel()
        {
            self.uncancelled.set(true);
        }
    }
}

/// Owned repeating `setInterval` handle whose captured `FnMut` payload is dropped immediately on
/// cancellation or drop, even when the underlying `clearInterval` call fails.
pub struct IntervalTimer {
    state: Rc<IntervalState>,
    closure: Option<Closure<dyn FnMut()>>,
}

impl IntervalTimer {
    /// Schedules a repeating `setInterval` on `target` (clamping negative `interval_ms` to `0`).
    pub fn start(target: &JsValue, interval_ms: i32, f: impl FnMut() + 'static) -> Option<Self> {
        let state = Rc::new(IntervalState {
            handle: Cell::new(None),
            active: Cell::new(true),
            uncancelled: Cell::new(false),
            cb: Cell::new(Some(Box::new(f))),
        });
        let cb_state = AssertUnwindSafe(Rc::clone(&state));
        let closure = Closure::<dyn FnMut()>::new(move || {
            let _ = &cb_state;
            if !cb_state.active.get() {
                return;
            }
            let Some(mut f) = cb_state.cb.take() else {
                return;
            };
            f();
            if cb_state.active.get() {
                cb_state.cb.set(Some(f));
            }
        });
        let Some(handle) = set_interval(target, closure.as_ref(), interval_ms) else {
            let _ = state.cb.take();
            return None;
        };
        if !state.active.get() {
            if !handle.cancel() {
                state.uncancelled.set(true);
            }
        } else {
            state.handle.set(Some(handle));
        }
        Some(Self {
            state,
            closure: Some(closure),
        })
    }

    /// Disarms the callback, drops its captured `FnMut` state immediately, and cancels the
    /// interval. Returns `Some(closure)` when cancellation succeeded so callers can defer dropping
    /// the JS wrapper, or `None` after forgetting the empty shell when cancellation failed.
    pub fn cancel_and_take_closure(&mut self) -> Option<Closure<dyn FnMut()>> {
        self.state.cancel();
        let closure = self.closure.take()?;
        if !self.state.uncancelled.get() {
            Some(closure)
        } else {
            drop_or_disarm_closure(false, closure);
            None
        }
    }

    /// Disarms the callback, drops its captured state immediately, and cancels the interval.
    pub fn cancel(&mut self) {
        if let Some(closure) = self.cancel_and_take_closure() {
            drop(closure);
        }
    }
}

impl Drop for IntervalTimer {
    fn drop(&mut self) {
        self.cancel();
    }
}
