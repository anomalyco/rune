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

use js_sys::{Function, Reflect};
use wasm_bindgen::closure::Closure;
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
pub fn drop_or_disarm_closure<T: ?Sized>(cancelled: bool, closure: Closure<T>) {
    if cancelled {
        drop(closure);
    } else {
        closure.forget();
    }
}
