//! Browser `wasm32` bridge for lazy split-chunk loading via `window.__runeSplitLoad`.
//!
//! `window.__runeSplitLoad(logical_name)` is emitted by `scripts/web-build.sh --split` (`#6720`)
//! and backed by `web-chunk-loader.mjs` (`#7574`), which sets `window.__runeBuildId`, validates
//! `main`'s `rune_build_id` against `split-manifest.json`'s `build_id`, and resolves with
//! `{ exports, buildId }` (or rejects with a `Stale` error carrying
//! `{ code: "stale", expected, found }`).
//!
//! When `window.__runeSplitLoad` is absent (for example on a non-split build), [`ensure_loaded`]
//! and [`load_chunk`] fail closed with [`SplitError::Compile`]. Any missing, malformed (not 16
//! lowercase ASCII hex characters), or mismatched build ID fails closed with [`SplitError::Stale`].

use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use rune_core::machine::Attempt;
use wasm_bindgen::{JsCast, JsValue};

use super::error::SplitError;
use super::loader::{
    CallerId, ChunkState, SplitEffect, SplitLoader, is_valid_build_id, validate_chunk_build_id,
};

struct WaiterSlot {
    result: Option<Result<(), SplitError>>,
    waker: Option<Waker>,
}

struct WebSplitRuntime {
    start: rune_core::time::Instant,
    /// `Some(id)` when the page shell exposed `window.__runeBuildId` / `window.rune_build_id` (or
    /// once pinned from the first active validated `#7574` chunk load). `None` initially if
    /// `web-chunk-loader.mjs` has not published `window.__runeBuildId` yet.
    expected_build_id: Option<Box<str>>,
    loader: SplitLoader,
    waiters: HashMap<CallerId, WaiterSlot>,
}

impl WebSplitRuntime {
    fn new() -> Self {
        let main_build = read_main_build_id();
        let loader = SplitLoader::new(main_build.as_deref().unwrap_or(""));
        Self {
            start: rune_core::time::now(),
            expected_build_id: main_build,
            loader,
            waiters: HashMap::new(),
        }
    }

    fn refresh_main_build_id(&mut self) {
        if self.expected_build_id.is_none() {
            if let Some(main_build) = read_main_build_id() {
                self.loader.set_build_id(main_build.clone());
                self.expected_build_id = Some(main_build);
            }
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
/// `scripts/web-build.sh --split`, `#6720` / `web-chunk-loader.mjs`, `#7574`) and validates the
/// returned 16-char lowercase hex chunk `buildId`.
///
/// Fails closed if `window.__runeSplitLoad` is missing ([`SplitError::Compile`]), or if the
/// resolved payload omits or returns a malformed/mismatched `buildId` ([`SplitError::Stale`]).
pub async fn load_chunk(logical_name: &str) -> Result<Box<str>, SplitError> {
    let expected_build = read_main_build_id();
    invoke_js_load(logical_name, expected_build.as_deref()).await
}

/// Ensures `logical_name` is loaded in the browser, deduplicating concurrent callers through
/// [`SplitLoader`] and enforcing the configured deadline and build-ID check.
pub async fn ensure_loaded(logical_name: &'static str) -> Result<(), SplitError> {
    super::hook::check(logical_name).await?;
    let (caller, effects) = with_runtime(|rt| {
        rt.refresh_main_build_id();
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
    let mut to_fetch: Vec<(Box<str>, Attempt, Option<Box<str>>)> = Vec::new();
    let mut to_arm: Vec<(Box<str>, Attempt, f64)> = Vec::new();

    with_runtime(|rt| {
        rt.refresh_main_build_id();
        let expected_build = rt.expected_build_id.clone();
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
                    to_fetch.push((chunk, attempt, expected_build.clone()));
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
            let outcome = invoke_js_load(&chunk, expected_build.as_deref()).await;
            let (timeout_effects, follow_up) = with_runtime(|rt| {
                // Enforce the deadline against elapsed time BEFORE checking whether this attempt
                // is still active or settling a late fetch completion.
                let now = rt.now_secs();
                let timeout_effects = rt.loader.tick(now);
                let attempt_still_active = matches!(
                    rt.loader.state(&chunk),
                    ChunkState::Loading { attempt: active, .. } if active == attempt
                );
                let follow_up = match outcome {
                    Ok(chunk_build) if attempt_still_active => {
                        rt.refresh_main_build_id();
                        if rt.expected_build_id.is_none() && is_valid_build_id(&chunk_build) {
                            rt.expected_build_id = Some(chunk_build.clone());
                            rt.loader.set_build_id(chunk_build.clone());
                        }
                        rt.loader.complete(chunk, attempt, chunk_build)
                    }
                    Ok(_) => rune_core::machine::Effects::none(),
                    Err(err) if attempt_still_active => rt.loader.fail(chunk, attempt, err),
                    Err(_) => rune_core::machine::Effects::none(),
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

fn read_main_build_id() -> Option<Box<str>> {
    let window = web_sys::window()?;
    for key in ["__runeBuildId", "rune_build_id"] {
        if let Ok(prop) = js_sys::Reflect::get(&window, &JsValue::from_str(key)) {
            if !prop.is_undefined() && !prop.is_null() {
                return Some(prop.as_string().unwrap_or_default().into_boxed_str());
            }
        }
    }
    None
}

async fn invoke_js_load(
    logical_name: &str,
    expected_build_id: Option<&str>,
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

/// Extracts and validates the 16-char lowercase ASCII hex `buildId` returned by
/// `window.__runeSplitLoad` (`{ exports, buildId }` from `#7574`'s `web-chunk-loader.mjs`, or a
/// bare 16-char lowercase hex string).
///
/// Any missing, malformed, or mismatched `buildId` fails closed with [`SplitError::Stale`].
fn extract_build_id(
    val: &JsValue,
    expected_build_id: Option<&str>,
) -> Result<Box<str>, SplitError> {
    if val.is_undefined() || val.is_null() {
        return validate_chunk_build_id(expected_build_id, None);
    }
    if let Some(s) = val.as_string() {
        return validate_chunk_build_id(expected_build_id, Some(&s));
    }
    if val.is_object() {
        let mut prop = js_sys::Reflect::get(val, &JsValue::from_str("buildId"))
            .map_err(|_| SplitError::Compile)?;
        if prop.is_undefined() || prop.is_null() {
            prop = js_sys::Reflect::get(val, &JsValue::from_str("build_id"))
                .map_err(|_| SplitError::Compile)?;
        }
        if prop.is_undefined() || prop.is_null() {
            return validate_chunk_build_id(expected_build_id, None);
        }
        let found = prop.as_string();
        return validate_chunk_build_id(expected_build_id, found.as_deref());
    }
    Err(SplitError::Compile)
}

fn classify_js_error(err: &JsValue) -> SplitError {
    if err.is_object() {
        // Align with `#7574`'s `web-chunk-loader.mjs` (`{ code: "stale", expected, found }`)
        // as well as `{ kind: "fetch" | "compile" | "timeout" | "stale", ... }`.
        let tag = read_opt_str_prop(err, "code").or_else(|| read_opt_str_prop(err, "kind"));
        if let Some(tag) = tag {
            match tag.to_ascii_lowercase().as_str() {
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
        if let Some(name) = read_opt_str_prop(err, "name") {
            match name.as_str() {
                "CompileError" | "LinkError" | "RuntimeError" => return SplitError::Compile,
                "TimeoutError" | "AbortError" => return SplitError::Timeout,
                "StaleError" | "SplitStaleError" => {
                    return SplitError::Stale {
                        expected: read_str_prop(err, "expected"),
                        found: read_str_prop(err, "found"),
                    };
                }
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

fn read_opt_str_prop(obj: &JsValue, key: &str) -> Option<String> {
    js_sys::Reflect::get(obj, &JsValue::from_str(key))
        .ok()
        .and_then(|v| v.as_string())
}

fn read_str_prop(obj: &JsValue, key: &str) -> Box<str> {
    read_opt_str_prop(obj, key)
        .unwrap_or_default()
        .into_boxed_str()
}