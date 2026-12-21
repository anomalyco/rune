//! JavaScript `Promise` <-> Rust `Future` bridge for browser `wasm32` targets.
//!
//! Re-exports [`js_sys::futures`] directly (matching `wasm-bindgen-futures` 0.4.79's own shim) so
//! workspace crates can drop `wasm-bindgen-futures` while preserving `atomics`
//! (`Atomics.waitAsync`) cross-thread wakeups, JSPI `spawn_promising` context inheritance, and
//! `PanicError` rejection under `panic=unwind`. Serves as the single workspace seam if `js-sys`'s
//! default `std` feature is ever retired later.

#![forbid(unsafe_code)]

use std::future::Future;
use std::pin::Pin;

use js_sys::{ArrayBuffer, Function, Promise, Reflect, Uint8Array};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};

pub use js_sys::futures::{JsFuture, future_to_promise, spawn_local};

crate::tls::thread_local! {
    static IGNORE_REJECTION: Closure<dyn FnMut(JsValue)> =
        Closure::<dyn FnMut(JsValue)>::new(|_err: JsValue| {});
}

/// Spawns a type-erased local future on the current thread via [`spawn_local`], keeping the
/// `js_sys::futures` task-spawning machinery monomorphized once across callers.
#[inline(never)]
pub fn spawn_boxed(fut: Pin<Box<dyn Future<Output = ()> + 'static>>) {
    spawn_local(fut);
}

/// Attaches a shared thread-local no-op rejection handler to `p` so intentionally discarded
/// promises cannot surface as unhandled rejections without creating an `async` task per call.
#[inline(never)]
pub fn ignore_promise(p: &Promise) {
    IGNORE_REJECTION.with(|noop| drop(p.catch(noop)));
}

fn is_js_object(val: &JsValue) -> bool {
    !val.is_null() && !val.is_undefined() && val.is_object()
}

fn is_aborted(signal: Option<&JsValue>, key: Option<&JsValue>) -> bool {
    match (signal, key) {
        (Some(sig), Some(key)) => Reflect::get(sig, key)
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        _ => false,
    }
}

fn get_method(target: &JsValue, name: &str) -> Option<Function> {
    Reflect::get(target, &JsValue::from_str(name))
        .ok()?
        .dyn_into::<Function>()
        .ok()
}

fn call_method0(target: &JsValue, name: &str) -> Option<JsValue> {
    get_method(target, name)?.call0(target).ok()
}

fn cancel_and_ignore(target: &JsValue) {
    if let Some(promise) = call_method0(target, "cancel").and_then(|v| v.dyn_into::<Promise>().ok())
    {
        ignore_promise(&promise);
    }
}

fn cancel_and_release(reader: &JsValue) {
    cancel_and_ignore(reader);
    drop(call_method0(reader, "releaseLock"));
}

/// Reads a Fetch `Response` body into a `Vec<u8>` whose length lies within `min_bytes..=max_bytes`,
/// using `js_sys::Reflect` so `rune-core` needs no extra `web-sys` feature flags.
///
/// Falls back to `response.arrayBuffer()` when `response.body` is absent. When streaming through
/// `getReader()`, cancels the reader (suppressing any cancellation rejection via
/// [`ignore_promise`]) and releases its lock on abort, read failure, non-`Uint8Array` chunks, or
/// overflow beyond `max_bytes`.
pub async fn read_stream_bounded(
    response: &JsValue,
    min_bytes: usize,
    max_bytes: usize,
    signal: Option<&JsValue>,
) -> Option<Vec<u8>> {
    let aborted_key = signal.map(|_| JsValue::from_str("aborted"));
    let body = Reflect::get(response, &JsValue::from_str("body"))
        .ok()
        .filter(is_js_object);
    if min_bytes > max_bytes || is_aborted(signal, aborted_key.as_ref()) {
        if let Some(stream) = &body {
            cancel_and_ignore(stream);
        }
        return None;
    }
    let Some(body) = body else {
        let ab_promise: Promise = call_method0(response, "arrayBuffer")?.dyn_into().ok()?;
        let buf: ArrayBuffer = JsFuture::from(ab_promise).await.ok()?.dyn_into().ok()?;
        if is_aborted(signal, aborted_key.as_ref()) {
            return None;
        }
        let total = buf.byte_length() as usize;
        if total < min_bytes || total > max_bytes {
            return None;
        }
        let mut out = vec![0u8; total];
        if total > 0 {
            Uint8Array::new(&buf).copy_to(&mut out);
        }
        return Some(out);
    };
    let reader = call_method0(&body, "getReader").filter(is_js_object)?;
    let Some(read_fn) = get_method(&reader, "read") else {
        cancel_and_release(&reader);
        return None;
    };
    let done_key = JsValue::from_str("done");
    let value_key = JsValue::from_str("value");
    let mut out = Vec::new();
    loop {
        if is_aborted(signal, aborted_key.as_ref()) {
            cancel_and_release(&reader);
            return None;
        }
        let Some(read_promise) = read_fn
            .call0(&reader)
            .ok()
            .and_then(|v| v.dyn_into::<Promise>().ok())
        else {
            cancel_and_release(&reader);
            return None;
        };
        let Ok(chunk_val) = JsFuture::from(read_promise).await else {
            cancel_and_release(&reader);
            return None;
        };
        let done = Reflect::get(&chunk_val, &done_key)
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if done {
            drop(call_method0(&reader, "releaseLock"));
            break;
        }
        let Ok(val) = Reflect::get(&chunk_val, &value_key) else {
            cancel_and_release(&reader);
            return None;
        };
        if val.is_undefined() || val.is_null() {
            continue;
        }
        let Ok(chunk) = val.dyn_into::<Uint8Array>() else {
            cancel_and_release(&reader);
            return None;
        };
        let chunk_len = chunk.length() as usize;
        let Some(next_len) = out.len().checked_add(chunk_len).filter(|&n| n <= max_bytes) else {
            cancel_and_release(&reader);
            return None;
        };
        if chunk_len > 0 {
            let prev = out.len();
            out.resize(next_len, 0);
            chunk.copy_to(&mut out[prev..]);
        }
    }
    if out.len() < min_bytes {
        return None;
    }
    Some(out)
}
