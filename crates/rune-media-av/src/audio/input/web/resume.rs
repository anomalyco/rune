//! Bounded timeout race for `AudioContext.resume()` during web audio input startup.

#![forbid(unsafe_code)]

use super::super::AudioInputError;
use super::dom::{WebInputInner, js_error_name_and_message, make_js_error};
use super::{RESUME_TIMEOUT_MS, ResumeState, classify_web_input_error};
use rune_core::time::web_timers::{self, WebTimerCancel};
use rune_core::web_promise::{JsFuture, spawn_local};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use wasm_bindgen::JsValue;
use wasm_bindgen::closure::Closure;

struct ResumeTimerGuard {
    inner: Weak<RefCell<WebInputInner>>,
    active: Rc<Cell<bool>>,
    timer: Option<WebTimerCancel>,
    closure: Option<Closure<dyn FnMut()>>,
}

impl Drop for ResumeTimerGuard {
    fn drop(&mut self) {
        let was_active = self.active.replace(false);
        let cancelled = self.timer.take().is_none_or(|t| !was_active || t.cancel());
        if let Some(cell) = self.inner.upgrade()
            && let Ok(mut g) = cell.try_borrow_mut()
        {
            g.abort_resume = None;
        }
        if let Some(cb) = self.closure.take() {
            if cancelled {
                spawn_local(async move {
                    drop(cb);
                });
            } else {
                web_timers::drop_or_disarm_closure(false, cb);
            }
        }
    }
}

/// Marks `promise` as handled using a single process-wide no-op JS closure (no per-call leak and
/// no `eval` / `new Function`) without altering `promise`'s own settlement for callers.
fn suppress_unhandled_rejection(promise: &js_sys::Promise) {
    thread_local! {
        static NOOP: Closure<dyn FnMut(JsValue)> = Closure::<dyn FnMut(JsValue)>::new(|_: JsValue| {});
    }
    NOOP.with(|noop| drop(promise.then2(noop, noop)));
}

pub(super) async fn await_resume_with_timeout(
    window: &web_sys::Window,
    inner: &Rc<RefCell<WebInputInner>>,
    resume_promise: js_sys::Promise,
) -> Result<(), AudioInputError> {
    // Attach before checking cancellation or scheduling the timer so an early return never leaves
    // `AudioContext.resume()` as an unhandled rejection.
    suppress_unhandled_rejection(&resume_promise);
    if inner.borrow().stopped {
        return Err(AudioInputError::OpenFailed(
            "audio input stopped during startup".into(),
        ));
    }
    let state = Rc::new(Cell::new(ResumeState::Pending));
    let active = Rc::new(Cell::new(true));
    let (mut timer, mut timeout_cb, mut schedule_failed) = (None, None, false);
    let timeout_promise = js_sys::Promise::new(&mut |_resolve, reject| {
        inner.borrow_mut().abort_resume = Some(reject.clone());
        let st = Rc::clone(&state);
        let cb_active = Rc::clone(&active);
        let cb = Closure::<dyn FnMut()>::new(move || {
            if !cb_active.replace(false) {
                return;
            }
            let mut s = st.get();
            if s.settle(ResumeState::TimedOut) {
                st.set(s);
                let err = make_js_error("TimeoutError", &format!("after {RESUME_TIMEOUT_MS} ms"));
                let _ = reject.call1(&JsValue::UNDEFINED, &err);
            }
        });
        match web_timers::set_timeout(window.as_ref(), cb.as_ref(), RESUME_TIMEOUT_MS) {
            Some(handle) => {
                timer = Some(handle);
                timeout_cb = Some(cb);
            }
            None => schedule_failed = true,
        }
    });
    let guard = ResumeTimerGuard {
        inner: Rc::downgrade(inner),
        active,
        timer,
        closure: timeout_cb,
    };
    if schedule_failed {
        let mut s = state.get();
        s.settle(ResumeState::ScheduleFailed);
        state.set(s);
        return Err(AudioInputError::OpenFailed(
            "couldn't schedule AudioContext.resume timeout".into(),
        ));
    }
    let pair = js_sys::Array::of2(&resume_promise, &timeout_promise);
    let raced = JsFuture::from(js_sys::Promise::race(pair.as_ref())).await;
    drop(guard);
    match raced {
        Ok(_) => {
            let mut s = state.get();
            let next = if inner.try_borrow().is_ok_and(|g| g.stopped) {
                ResumeState::Cancelled
            } else {
                ResumeState::Resolved
            };
            s.settle(next);
            if s.needs_teardown() {
                Err(AudioInputError::OpenFailed(
                    "audio input stopped during startup".into(),
                ))
            } else {
                Ok(())
            }
        }
        Err(e) => {
            let (name, msg) = js_error_name_and_message(&e);
            let mut s = state.get();
            s.settle(match name.as_str() {
                "TimeoutError" => ResumeState::TimedOut,
                "AbortError" => ResumeState::Cancelled,
                _ => ResumeState::Rejected,
            });
            Err(classify_web_input_error(&name, &msg, "resume"))
        }
    }
}
