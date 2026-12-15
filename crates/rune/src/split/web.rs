//! Browser `wasm32` bridge for lazy split-chunk loading via `window.__runeSplitLoad`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use wasm_bindgen::{JsCast, JsValue};

use super::error::SplitError;
use super::loader::{CallerId, SplitEffect, SplitLoader};

struct WaiterSlot {
    result: Option<Result<(), SplitError>>,
    waker: Option<Waker>,
}

struct WebSplitRuntime {
    start: rune_core::time::Instant,
    loader: SplitLoader,
    waiters: HashMap<CallerId, WaiterSlot>,
}

impl WebSplitRuntime {
    fn new() -> Self {
        Self {
            start: rune_core::time::now(),
            loader: SplitLoader::new(read_main_build_id()),
            waiters: HashMap::new(),
        }
    }

    fn now_secs(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }
}

thread_local! {
    static RUNTIME: RefCell<Option<WebSplitRuntime>> = const { RefCell::new(None) };
}

fn with_runtime<R>(f: impl FnOnce(&mut WebSplitRuntime) -> R) -> R {
    RUNTIME.with(|slot| {
        let mut borrow = slot.borrow_mut();
        let rt = borrow.get_or_insert_with(WebSplitRuntime::new);
        f(rt)
    })
}

/// Configures the timeout applied to subsequent browser split-chunk loads.
pub fn set_deadline(deadline: Duration) {
    with_runtime(|rt| rt.loader.set_deadline(deadline));
}

/// Directly invokes `window.__runeSplitLoad(logical_name)` and returns the resolved chunk build ID.
pub async fn load_chunk(logical_name: &str) -> Result<Box<str>, SplitError> {
    let fallback_build = read_main_build_id();
    invoke_js_load(logical_name, &fallback_build).await
}

/// Ensures `logical_name` is loaded in the browser, deduplicating concurrent callers through
/// [`SplitLoader`] and enforcing the configured deadline and build-ID check.
pub async fn ensure_loaded(logical_name: &'static str) -> Result<(), SplitError> {
    super::hook::check(logical_name).await?;
    let (caller, effects) = with_runtime(|rt| {
        let caller = rt.loader.next_caller();
        rt.waiters.insert(
            caller,
            WaiterSlot {
                result: None,
                waker: None,
            },
        );
        let now = rt.now_secs();
        let effects = rt.loader.request(caller, logical_name, now);
        (caller, effects)
    });
    dispatch_effects(effects);
    ChunkLoadFuture {
        caller,
        done: false,
    }
    .await
}

struct ChunkLoadFuture {
    caller: CallerId,
    done: bool,
}

impl Future for ChunkLoadFuture {
    type Output = Result<(), SplitError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let caller = self.caller;
        let polled = with_runtime(|rt| {
            let Some(slot) = rt.waiters.get_mut(&caller) else {
                return Poll::Ready(Err(SplitError::Fetch(0)));
            };
            if let Some(res) = slot.result.take() {
                rt.waiters.remove(&caller);
                Poll::Ready(res)
            } else {
                slot.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        });
        if polled.is_ready() {
            self.done = true;
        }
        polled
    }
}

impl Drop for ChunkLoadFuture {
    fn drop(&mut self) {
        if !self.done {
            let caller = self.caller;
            with_runtime(|rt| {
                rt.waiters.remove(&caller);
            });
        }
    }
}

fn dispatch_effects(effects: rune_core::machine::Effects<SplitEffect>) {
    let mut to_wake: Vec<Waker> = Vec::new();
    let mut to_fetch: Vec<(Box<str>, rune_core::machine::Attempt, Box<str>)> = Vec::new();
    let mut to_arm: Vec<f64> = Vec::new();

    with_runtime(|rt| {
        let build_id: Box<str> = Box::from(rt.loader.build_id());
        for effect in effects {
            match effect {
                SplitEffect::Resolve { caller, result, .. } => {
                    if let Some(slot) = rt.waiters.get_mut(&caller) {
                        slot.result = Some(result);
                        if let Some(waker) = slot.waker.take() {
                            to_wake.push(waker);
                        }
                    }
                }
                SplitEffect::StartFetch { chunk, attempt, .. } => {
                    to_fetch.push((chunk, attempt, build_id.clone()));
                }
                SplitEffect::WakeAt { deadline_at, .. } => {
                    to_arm.push(deadline_at);
                }
            }
        }
    });

    for waker in to_wake {
        waker.wake();
    }

    for (chunk, attempt, expected_build) in to_fetch {
        wasm_bindgen_futures::spawn_local(async move {
            let outcome = invoke_js_load(&chunk, &expected_build).await;
            let follow_up = with_runtime(|rt| match outcome {
                Ok(chunk_build) => rt.loader.complete(chunk, attempt, chunk_build),
                Err(err) => rt.loader.fail(chunk, attempt, err),
            });
            dispatch_effects(follow_up);
        });
    }

    if !to_arm.is_empty() {
        let now = with_runtime(|rt| rt.now_secs());
        for deadline_at in to_arm {
            arm_deadline_timer((deadline_at - now).max(0.0));
        }
    }
}

fn arm_deadline_timer(delay_secs: f64) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let delay_ms = (delay_secs * 1000.0).ceil().clamp(0.0, i32::MAX as f64) as i32;
    let cb = wasm_bindgen::closure::Closure::once_into_js(move || {
        let effects = with_runtime(|rt| {
            let now = rt.now_secs();
            rt.loader.tick(now)
        });
        dispatch_effects(effects);
    });
    if let Ok(_id) = window.set_timeout_with_callback_and_timeout_and_arguments_0(
        cb.unchecked_ref(),
        delay_ms,
    ) {}
}

fn read_main_build_id() -> Box<str> {
    let Some(window) = web_sys::window() else {
        return Box::from("");
    };
    js_sys::Reflect::get(&window, &JsValue::from_str("__runeBuildId"))
        .ok()
        .and_then(|v| v.as_string())
        .unwrap_or_default()
        .into_boxed_str()
}

async fn invoke_js_load(
    logical_name: &str,
    fallback_build_id: &str,
) -> Result<Box<str>, SplitError> {
    let promise = start_js_load(logical_name)?;
    match wasm_bindgen_futures::JsFuture::from(promise).await {
        Ok(val) => Ok(extract_build_id(&val, fallback_build_id)),
        Err(err) => Err(classify_js_error(&err)),
    }
}

fn start_js_load(logical_name: &str) -> Result<js_sys::Promise, SplitError> {
    let window = web_sys::window().ok_or(SplitError::Fetch(0))?;
    let prop = js_sys::Reflect::get(&window, &JsValue::from_str("__runeSplitLoad"))
        .map_err(|_| SplitError::Fetch(0))?;
    let func = prop
        .dyn_into::<js_sys::Function>()
        .map_err(|_| SplitError::Fetch(0))?;
    let ret = func
        .call1(&window, &JsValue::from_str(logical_name))
        .map_err(|err| classify_js_error(&err))?;
    ret.dyn_into::<js_sys::Promise>()
        .map_err(|_| SplitError::Compile)
}

fn extract_build_id(val: &JsValue, fallback_build_id: &str) -> Box<str> {
    if let Some(s) = val.as_string() {
        return s.into_boxed_str();
    }
    if val.is_object() {
        if let Ok(prop) = js_sys::Reflect::get(val, &JsValue::from_str("buildId")) {
            if let Some(s) = prop.as_string() {
                return s.into_boxed_str();
            }
        }
    }
    Box::from(fallback_build_id)
}

fn classify_js_error(err: &JsValue) -> SplitError {
    if err.is_object() {
        if let Some(kind) = js_sys::Reflect::get(err, &JsValue::from_str("kind"))
            .ok()
            .and_then(|v| v.as_string())
        {
            match kind.as_str() {
                "fetch" => return SplitError::Fetch(read_u16_prop(err, "status")),
                "compile" => return SplitError::Compile,
                "timeout" => return SplitError::Timeout,
                "stale" => {
                    return SplitError::Stale {
                        expected: read_str_prop(err, "expected"),
                        found: read_str_prop(err, "found"),
                    };
                }
                _ => {}
            }
        }
        if let Some(status) = try_read_u16_prop(err, "status") {
            return SplitError::Fetch(status);
        }
        if let Some(name) = js_sys::Reflect::get(err, &JsValue::from_str("name"))
            .ok()
            .and_then(|v| v.as_string())
        {
            match name.as_str() {
                "CompileError" | "LinkError" | "RuntimeError" => return SplitError::Compile,
                "TimeoutError" | "AbortError" => return SplitError::Timeout,
                _ => {}
            }
        }
    }
    SplitError::Fetch(0)
}

fn try_read_u16_prop(obj: &JsValue, key: &str) -> Option<u16> {
    let num = js_sys::Reflect::get(obj, &JsValue::from_str(key))
        .ok()
        .and_then(|v| v.as_f64())?;
    if num.is_finite() && (0.0..=f64::from(u16::MAX)).contains(&num) {
        Some(num as u16)
    } else {
        None
    }
}

fn read_u16_prop(obj: &JsValue, key: &str) -> u16 {
    try_read_u16_prop(obj, key).unwrap_or(0)
}

fn read_str_prop(obj: &JsValue, key: &str) -> Box<str> {
    js_sys::Reflect::get(obj, &JsValue::from_str(key))
        .ok()
        .and_then(|v| v.as_string())
        .unwrap_or_default()
        .into_boxed_str()
}