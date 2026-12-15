//! Browser `wasm32` bridge for lazy split-chunk loading via `window.__runeSplitLoad`.
//!
//! The `window.__runeSplitLoad(logical_name)` helper and `window.__runeBuildId` identifier are
//! emitted into the page bootstrap shell by `scripts/web-build.sh --split` (`#6720`). When absent
//! (for example on a non-split build), [`ensure_loaded`] and [`load_chunk`] fail closed with
//! [`SplitError::Compile`].

use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use rune_core::machine::Attempt;
use wasm_bindgen::{JsCast, JsValue};

use super::error::SplitError;
use super::loader::{CallerId, ChunkState, SplitEffect, SplitLoader};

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

/// Directly invokes `window.__runeSplitLoad(logical_name)` (emitted by
/// `scripts/web-build.sh --split`, `#6720`) and validates the returned chunk build ID.
///
/// Fails closed if `window.__runeSplitLoad` is missing ([`SplitError::Compile`]), if the resolved
/// payload omits a build ID ([`SplitError::Stale`]), or if the payload is malformed
/// ([`SplitError::Compile`]).
pub async fn load_chunk(logical_name: &str) -> Result<Box<str>, SplitError> {
    let expected_build = read_main_build_id();
    invoke_js_load(logical_name, &expected_build).await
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
    let mut to_fetch: Vec<(Box<str>, Attempt, Box<str>)> = Vec::new();
    let mut to_arm: Vec<(Box<str>, Attempt, f64)> = Vec::new();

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
                SplitEffect::WakeAt {
                    chunk,
                    attempt,
                    deadline_at,
                } => {
                    to_arm.push((chunk, attempt, deadline_at));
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
            let (timeout_effects, follow_up) = with_runtime(|rt| {
                // Enforce the deadline against elapsed time BEFORE settling a late fetch
                // completion (even if the browser timer callback has not fired yet).
                let now = rt.now_secs();
                let timeout_effects = rt.loader.tick(now);
                let follow_up = match outcome {
                    Ok(chunk_build) => rt.loader.complete(chunk, attempt, chunk_build),
                    Err(err) => rt.loader.fail(chunk, attempt, err),
                };
                (timeout_effects, follow_up)
            });
            dispatch_effects(timeout_effects);
            dispatch_effects(follow_up);
        });
    }

    for (chunk, attempt, deadline_at) in to_arm {
        if !arm_deadline_timer(chunk.clone(), attempt, deadline_at) {
            let fail_effects =
                with_runtime(|rt| rt.loader.fail(chunk, attempt, SplitError::Timeout));
            dispatch_effects(fail_effects);
        }
    }
}

/// Arms a browser `setTimeout` for `deadline_at`, rearming if the callback fires early while
/// `attempt` is still in flight. Returns `false` if timer registration fails.
fn arm_deadline_timer(chunk: Box<str>, attempt: Attempt, deadline_at: f64) -> bool {
    let Some(window) = web_sys::window() else {
        return false;
    };
    let remaining_secs = with_runtime(|rt| (deadline_at - rt.now_secs()).max(0.0));
    let delay_ms = (remaining_secs * 1000.0)
        .ceil()
        .clamp(0.0, i32::MAX as f64) as i32;
    let chunk_for_cb = chunk;
    let cb = wasm_bindgen::closure::Closure::once_into_js(move || {
        let (effects, needs_rearm) = with_runtime(|rt| {
            let now = rt.now_secs();
            let effects = rt.loader.tick(now);
            let still_active = matches!(
                rt.loader.state(&chunk_for_cb),
                ChunkState::Loading { attempt: active, .. } if active == attempt
            );
            (effects, still_active && now < deadline_at)
        });
        dispatch_effects(effects);
        if needs_rearm && !arm_deadline_timer(chunk_for_cb.clone(), attempt, deadline_at) {
            let fail_effects =
                with_runtime(|rt| rt.loader.fail(chunk_for_cb, attempt, SplitError::Timeout));
            dispatch_effects(fail_effects);
        }
    });
    window
        .set_timeout_with_callback_and_timeout_and_arguments_0(cb.unchecked_ref(), delay_ms)
        .is_ok()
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
    expected_build_id: &str,
) -> Result<Box<str>, SplitError> {
    let promise = start_js_load(logical_name)?;
    match wasm_bindgen_futures::JsFuture::from(promise).await {
        Ok(val) => extract_build_id(&val, expected_build_id),
        Err(err) => Err(classify_js_error(&err)),
    }
}

/// Invokes `window.__runeSplitLoad(logical_name)`, emitted by `scripts/web-build.sh --split`
/// (`#6720`), failing closed with [`SplitError::Compile`] if the browser shell hook is absent.
fn start_js_load(logical_name: &str) -> Result<js_sys::Promise, SplitError> {
    let window = web_sys::window().ok_or(SplitError::Compile)?;
    let prop = js_sys::Reflect::get(&window, &JsValue::from_str("__runeSplitLoad"))
        .map_err(|_| SplitError::Compile)?;
    let func = prop
        .dyn_into::<js_sys::Function>()
        .map_err(|_| SplitError::Compile)?;
    let ret = func
        .call1(&window, &JsValue::from_str(logical_name))
        .map_err(|err| classify_js_error(&err))?;
    ret.dyn_into::<js_sys::Promise>()
        .map_err(|_| SplitError::Compile)
}

/// Extracts a mandatory non-empty chunk build ID from the Promise resolution value.
///
/// Fails closed instead of substituting `expected_build_id`:
/// - Missing, `null`, `undefined`, or empty build ID -> [`SplitError::Stale`] with `found: ""`
/// - Malformed non-string build ID or unexpected value type -> [`SplitError::Compile`]
fn extract_build_id(val: &JsValue, expected_build_id: &str) -> Result<Box<str>, SplitError> {
    if val.is_undefined() || val.is_null() {
        return Err(SplitError::stale(expected_build_id, ""));
    }
    if let Some(s) = val.as_string() {
        return if s.is_empty() {
            Err(SplitError::stale(expected_build_id, ""))
        } else {
            Ok(s.into_boxed_str())
        };
    }
    if val.is_object() {
        let prop = js_sys::Reflect::get(val, &JsValue::from_str("buildId"))
            .map_err(|_| SplitError::Compile)?;
        if prop.is_undefined() || prop.is_null() {
            return Err(SplitError::stale(expected_build_id, ""));
        }
        return match prop.as_string() {
            Some(s) if !s.is_empty() => Ok(s.into_boxed_str()),
            Some(_) => Err(SplitError::stale(expected_build_id, "")),
            None => Err(SplitError::Compile),
        };
    }
    Err(SplitError::Compile)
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