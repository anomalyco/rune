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

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use rune_core::machine::Attempt;
use wasm_bindgen::{JsCast, JsValue};

use super::error::SplitError;
use super::hook::SplitHookFuture;
use super::loader::{
    CallerId, ChunkState, SplitEffect, SplitEvent, SplitLoader, is_valid_build_id,
    note_stale_build, stale_build, validate_chunk_build_id,
};
use super::prefetch::{
    IdlePrefetchPolicy, IdlePrefetchQueue, idle_prefetch_policy, should_skip_idle_prefetch,
};

type IdleTimer = rune_core::time::web_timers::OneShotTimer;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ConnectionHints {
    save_data: bool,
    effective_type: Option<String>,
}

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
    idle_queue: IdlePrefetchQueue,
    idle_timer: Option<IdleTimer>,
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
            idle_queue: IdlePrefetchQueue::new(),
            idle_timer: None,
        }
    }

    fn refresh_main_build_id(&mut self) {
        if self.expected_build_id.is_none() && let Some(id) = read_main_build_id() {
            self.loader.set_build_id(id.clone());
            self.expected_build_id = Some(id);
        }
    }

    fn now_secs(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }
}

thread_local! {
    static RUNTIME: RefCell<Option<WebSplitRuntime>> = const { RefCell::new(None) };
}

rune_core::tls::thread_local! {
    /// Positive-only cache for `typeof window.__runeSplitLoad === "function"`.
    ///
    /// Only `true` is cached so a late-attached loader is still observed; `start_js_load` and
    /// `prefetch_idle_cancel` clear it if the hook is removed (for example on `destroy()`).
    static JS_SPLIT_LOAD_PRESENT: Cell<bool> = const { Cell::new(false) };
}

fn with_runtime<R>(f: impl FnOnce(&mut WebSplitRuntime) -> R) -> R {
    RUNTIME.with(|slot| {
        let mut borrow = slot.borrow_mut();
        let rt = borrow.get_or_insert_with(WebSplitRuntime::new);
        f(rt)
    })
}

/// Updates the pinned build ID after a verified dev-only cold split-chunk hot swap.
#[cfg(debug_assertions)]
pub(crate) fn accept_dev_build_id(build_id: &str) {
    if is_valid_build_id(build_id) { RUNTIME.with(|s| if let Some(rt) = s.borrow_mut().as_mut() { rt.loader.set_build_id(build_id); rt.expected_build_id = Some(build_id.into()); }); }
}

/// Configures the timeout applied to subsequent browser split-chunk loads.
pub fn set_deadline(deadline: Duration) {
    with_runtime(|rt| rt.loader.set_deadline(deadline));
}

fn apply_sync_loads(records: &[super::sync_load::SyncLoad]) -> bool {
    if records.is_empty() {
        return false;
    }
    let (changed, effects) = with_runtime(|rt| {
        let mut changed = false;
        let mut effects = rune_core::machine::Effects::none();
        for rec in records {
            if !rt.loader.is_loaded(&rec.chunk) {
                changed = true;
                for eff in rt.loader.mark_loaded_sync(rec.chunk.clone()) {
                    effects.push(eff);
                }
            }
        }
        (changed, effects)
    });
    dispatch_effects(effects);
    changed
}

fn reconcile_sync_loads() -> bool {
    apply_sync_loads(&super::sync_load::read_js_sync_loads())
}

/// Returns every synchronous early-call chunk load recorded by `window.__runeSplitSyncLoads()`,
/// and reconciles those chunks into the Rust [`SplitLoader`] as [`ChunkState::Loaded`].
pub fn sync_loads() -> Vec<super::sync_load::SyncLoad> {
    let records = super::sync_load::read_js_sync_loads();
    apply_sync_loads(&records);
    records
}

/// Returns the observable [`ChunkState`] for `chunk` in the browser split loader.
pub fn chunk_state(chunk: &str) -> ChunkState {
    let state = with_runtime(|rt| rt.loader.state(chunk));
    if state == ChunkState::Loaded || chunk.is_empty() {
        return state;
    }
    if reconcile_sync_loads() {
        return with_runtime(|rt| rt.loader.state(chunk));
    }
    state
}

/// Returns `true` when `chunk` has already been loaded and verified in the browser.
pub fn is_chunk_loaded(chunk: &str) -> bool {
    matches!(chunk_state(chunk), ChunkState::Loaded)
}

/// Returns `true` when `chunk` was loaded by a synchronous early-call fallback.
pub fn is_chunk_loaded_sync(chunk: &str) -> bool {
    if chunk.is_empty() {
        return false;
    }
    if with_runtime(|rt| rt.loader.is_loaded_sync(chunk)) {
        return true;
    }
    reconcile_sync_loads() && with_runtime(|rt| rt.loader.is_loaded_sync(chunk))
}

/// Reads the logical split chunk names exposed by `window.__runeSplitChunks()` (installed by
/// `web-chunk-loader.mjs` on `--split` builds), returning an empty `Vec` when absent.
pub fn manifest_chunks() -> Vec<Box<str>> {
    let Some(window) = web_sys::window() else {
        return Vec::new();
    };
    let Ok(prop) = js_sys::Reflect::get(&window, &JsValue::from_str("__runeSplitChunks")) else {
        return Vec::new();
    };
    let Ok(func) = prop.dyn_into::<js_sys::Function>() else {
        return Vec::new();
    };
    let Ok(ret) = func.call0(&window) else {
        return Vec::new();
    };
    if !js_sys::Array::is_array(&ret) {
        return Vec::new();
    }
    let arr = js_sys::Array::from(&ret);
    let len = arr.length();
    let mut out = Vec::with_capacity(len as usize);
    for idx in 0..len {
        if let Some(name) = arr.get(idx).as_string()
            && !name.is_empty()
        {
            out.push(name.into_boxed_str());
        }
    }
    out
}

/// Starts a background fetch and compile of `chunk` if it is not already loading or loaded.
///
/// Safe no-op when `chunk` is empty or when the page was not built with `--split`
/// (`window.__runeSplitLoad` is absent). Concurrent foreground calls to [`ensure_loaded`]
/// coalesce onto the in-flight prefetch.
pub fn prefetch(chunk: &str) {
    if chunk.is_empty() || !has_js_split_load() {
        return;
    }
    if !with_runtime(|rt| rt.loader.is_loaded(chunk)) {
        reconcile_sync_loads();
    }
    let effects = with_runtime(|rt| {
        rt.refresh_main_build_id();
        let now = rt.now_secs();
        rt.loader.prefetch(chunk, now)
    });
    dispatch_effects(effects);
}

/// Queues every chunk listed by `window.__runeSplitChunks()` for background prefetching under
/// [`idle_prefetch_policy`], draining one chunk per browser idle slice via `requestIdleCallback`
/// (with a 50 ms `setTimeout` fallback on browsers without `requestIdleCallback`).
pub fn prefetch_idle() {
    prefetch_idle_with_policy(manifest_chunks(), idle_prefetch_policy());
}

/// Queues caller-specified `chunks` for background idle prefetching under an explicit
/// [`IdlePrefetchPolicy`].
pub fn prefetch_idle_with_policy<I, S>(chunks: I, policy: IdlePrefetchPolicy)
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    if !has_js_split_load() || stale_build() {
        return;
    }
    let hints = read_connection_hints();
    if should_skip_idle_prefetch(policy, hints.save_data, hints.effective_type.as_deref()) {
        return;
    }
    // Collect caller iterator strictly outside `with_runtime` so adapters calling
    // `is_chunk_loaded` / `chunk_state` cannot cause a reentrant `RefCell` borrow panic.
    let collected: Vec<Box<str>> = chunks
        .into_iter()
        .map(|chunk| Box::<str>::from(chunk.as_ref()))
        .collect();
    if collected.is_empty() {
        return;
    }
    reconcile_sync_loads();
    let should_schedule = with_runtime(|rt| {
        rt.idle_queue
            .enqueue_all_with_policy(collected, policy, &rt.loader);
        rt.idle_timer.is_none() && !rt.idle_queue.is_empty()
    });
    if should_schedule {
        schedule_next_idle_slice();
    }
}

/// Cancels any armed idle prefetch timer (`cancelIdleCallback` / `clearTimeout`) and clears the
/// pending idle prefetch queue.
pub fn prefetch_idle_cancel() {
    JS_SPLIT_LOAD_PRESENT.with(|cached| cached.set(false));
    let timer = with_runtime(|rt| {
        rt.idle_queue.clear();
        rt.idle_timer.take()
    });
    if let Some(timer) = timer {
        cancel_idle_timer(timer);
    }
}

fn read_connection_hints() -> ConnectionHints {
    let Some(window) = web_sys::window() else {
        return ConnectionHints::default();
    };
    let Ok(navigator) = js_sys::Reflect::get(&window, &JsValue::from_str("navigator")) else {
        return ConnectionHints::default();
    };
    if !navigator.is_object() {
        return ConnectionHints::default();
    }
    let Ok(connection) = js_sys::Reflect::get(&navigator, &JsValue::from_str("connection")) else {
        return ConnectionHints::default();
    };
    if !connection.is_object() {
        return ConnectionHints::default();
    }
    let save_data = js_sys::Reflect::get(&connection, &JsValue::from_str("saveData"))
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let effective_type = read_opt_str_prop(&connection, "effectiveType");
    ConnectionHints {
        save_data,
        effective_type,
    }
}

fn lookup_js_split_load() -> Option<(web_sys::Window, js_sys::Function)> {
    let window = web_sys::window()?;
    let prop = js_sys::Reflect::get(&window, &JsValue::from_str("__runeSplitLoad")).ok()?;
    let func = prop.dyn_into::<js_sys::Function>().ok()?;
    Some((window, func))
}

fn has_js_split_load() -> bool {
    if JS_SPLIT_LOAD_PRESENT.with(Cell::get) {
        return true;
    }
    let present = lookup_js_split_load().is_some();
    if present {
        JS_SPLIT_LOAD_PRESENT.with(|cached| cached.set(true));
    }
    present
}

fn drain_one_idle_chunk() {
    drop(with_runtime(|rt| rt.idle_timer.take()));
    if stale_build() {
        with_runtime(|rt| rt.idle_queue.clear());
        return;
    }
    reconcile_sync_loads();
    let hints = read_connection_hints();
    let (effects, more) = with_runtime(|rt| {
        rt.refresh_main_build_id();
        let effects = if let Some(chunk) = rt.idle_queue.pop_next_eligible(
            &rt.loader,
            hints.save_data,
            hints.effective_type.as_deref(),
        ) {
            let now = rt.now_secs();
            rt.loader.prefetch(chunk, now)
        } else {
            rune_core::machine::Effects::none()
        };
        let more = !rt.idle_queue.is_empty();
        (effects, more)
    });
    dispatch_effects(effects);
    if more && !stale_build() {
        schedule_next_idle_slice();
    }
}

fn cancel_idle_timer(timer: IdleTimer) {
    drop(timer);
}

fn schedule_next_idle_slice() {
    let Some(window) = web_sys::window() else {
        drop(with_runtime(|rt| rt.idle_timer.take()));
        return;
    };
    let Some(timer) = IdleTimer::idle_or_timeout(window.as_ref(), None, 50, drain_one_idle_chunk)
        .filter(IdleTimer::is_pending)
    else {
        return;
    };
    let stale = with_runtime(|rt| {
        if rt.idle_queue.is_empty() || rt.idle_timer.is_some() {
            Some(timer)
        } else {
            rt.idle_timer = Some(timer);
            None
        }
    });
    drop(stale);
}

/// Directly invokes `window.__runeSplitLoad(logical_name)` (emitted by
/// `scripts/web-build.sh --split`, `#6720` / `web-chunk-loader.mjs`, `#7574`) and validates the
/// returned 16-char lowercase hex chunk `buildId`.
///
/// Fails closed if `window.__runeSplitLoad` is missing ([`SplitError::Compile`]), or if the
/// resolved payload omits or returns a malformed/mismatched `buildId` ([`SplitError::Stale`]).
pub async fn load_chunk(logical_name: &str) -> Result<Box<str>, SplitError> {
    let expected_build = read_main_build_id();
    let result = invoke_js_load(logical_name, expected_build.as_deref()).await;
    if matches!(result, Err(SplitError::Stale { .. })) {
        prefetch_idle_cancel();
        note_stale_build();
    }
    result
}

/// Ensures `logical_name` is loaded in the browser, deduplicating concurrent callers through
/// [`SplitLoader`] and enforcing the configured deadline and build-ID check.
pub async fn ensure_loaded(logical_name: &'static str) -> Result<(), SplitError> {
    EnsureLoaded::new(logical_name).await
}

enum EnsureLoadedState {
    Init(&'static str),
    Hook {
        logical_name: &'static str,
        fut: SplitHookFuture,
    },
    Waiting(CallerId),
    Done,
}

/// Concrete, non-generic future driving [`ensure_loaded`] so synchronous split wrappers share one
/// monomorphized poll/drop state machine without retaining return-value storage.
#[must_use = "futures do nothing unless you `.await` or poll them"]
pub(super) struct EnsureLoaded(EnsureLoadedState);

impl EnsureLoaded {
    pub(super) const fn new(logical_name: &'static str) -> Self {
        Self(EnsureLoadedState::Init(logical_name))
    }
}

fn begin_load(logical_name: &'static str) -> Option<CallerId> {
    if with_runtime(|rt| rt.loader.is_loaded(logical_name)) {
        return None;
    }
    reconcile_sync_loads();
    let pending = with_runtime(|rt| {
        if rt.loader.is_loaded(logical_name) {
            return None;
        }
        rt.refresh_main_build_id();
        let caller = rt.loader.next_caller();
        rt.waiters.insert(caller, WaiterSlot { result: None, waker: None });
        let now = rt.now_secs();
        Some((caller, rt.loader.request(caller, logical_name, now)))
    });
    let (caller, effects) = pending?;
    dispatch_effects(effects);
    Some(caller)
}

impl Future for EnsureLoaded {
    type Output = Result<(), SplitError>;

    #[inline(never)]
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        loop {
            let logical_name = match &mut self.0 {
                EnsureLoadedState::Init(name) => {
                    let logical_name = *name;
                    if super::hook::is_installed() {
                        self.0 = EnsureLoadedState::Hook {
                            logical_name,
                            fut: Box::pin(super::hook::check(logical_name)),
                        };
                        continue;
                    }
                    logical_name
                }
                EnsureLoadedState::Hook { logical_name, fut } => {
                    let logical_name = *logical_name;
                    match fut.as_mut().poll(cx) {
                        Poll::Pending => return Poll::Pending,
                        Poll::Ready(Err(err)) => {
                            self.0 = EnsureLoadedState::Done;
                            return Poll::Ready(Err(err));
                        }
                        Poll::Ready(Ok(())) => logical_name,
                    }
                }
                EnsureLoadedState::Waiting(caller) => {
                    let caller = *caller;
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
                        self.0 = EnsureLoadedState::Done;
                    }
                    return polled;
                }
                EnsureLoadedState::Done => panic!("EnsureLoaded polled after completion"),
            };
            // Drop any finished hook future before borrowing the runtime or invoking JS.
            self.0 = EnsureLoadedState::Done;
            match begin_load(logical_name) {
                None => return Poll::Ready(Ok(())),
                Some(caller) => self.0 = EnsureLoadedState::Waiting(caller),
            }
        }
    }
}

impl Drop for EnsureLoaded {
    fn drop(&mut self) {
        if let EnsureLoadedState::Waiting(caller) = self.0 {
            with_runtime(|rt| {
                rt.waiters.remove(&caller);
            });
        }
    }
}

fn dispatch_effects(effects: rune_core::machine::Effects<SplitEffect>) {
    dispatch_effects_with_stale(effects, false);
}

fn dispatch_effects_with_stale(
    effects: rune_core::machine::Effects<SplitEffect>,
    mut saw_stale: bool,
) {
    let mut to_wake: Vec<Waker> = Vec::new();
    let mut to_fetch: Vec<(Box<str>, Attempt, Option<Box<str>>)> = Vec::new();
    let mut to_arm: Vec<(Box<str>, Attempt, f64)> = Vec::new();
    let mut cancel_timer = None;

    with_runtime(|rt| {
        rt.refresh_main_build_id();
        let expected_build = rt.expected_build_id.clone();
        for effect in effects {
            match effect {
                SplitEffect::Resolve { caller, result, .. } => {
                    if matches!(result, Err(SplitError::Stale { .. })) {
                        saw_stale = true;
                    }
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
        if saw_stale || stale_build() {
            rt.idle_queue.clear();
            cancel_timer = rt.idle_timer.take();
        }
    });

    if let Some(timer) = cancel_timer {
        cancel_idle_timer(timer);
    }
    if saw_stale {
        note_stale_build();
    }

    for waker in to_wake {
        waker.wake();
    }

    for (chunk, attempt, expected_build) in to_fetch {
        rune_core::web_promise::spawn_local(async move {
            let outcome = invoke_js_load(&chunk, expected_build.as_deref()).await;
            let (timeout_effects, follow_up, saw_stale) = with_runtime(|rt| {
                // Enforce the deadline against elapsed time BEFORE checking whether this attempt
                // is still active or settling a late fetch completion.
                let now = rt.now_secs();
                let timeout_effects = rt.loader.tick(now);
                let attempt_still_active = matches!(
                    rt.loader.state(&chunk),
                    ChunkState::Loading { attempt: active, .. } if active == attempt
                );
                let (follow_up, saw_stale) = match outcome {
                    Ok(chunk_build) if attempt_still_active => {
                        rt.refresh_main_build_id();
                        if rt.expected_build_id.is_none() && is_valid_build_id(&chunk_build) {
                            rt.expected_build_id = Some(chunk_build.clone());
                            rt.loader.set_build_id(chunk_build.clone());
                        }
                        rt.loader.step_unlatched(SplitEvent::Fetched {
                            chunk,
                            attempt,
                            build_id: chunk_build,
                        })
                    }
                    Ok(_) => (rune_core::machine::Effects::none(), false),
                    Err(err) if attempt_still_active => {
                        rt.loader.step_unlatched(SplitEvent::Failed {
                            chunk,
                            attempt,
                            error: err,
                        })
                    }
                    Err(_) => (rune_core::machine::Effects::none(), false),
                };
                (timeout_effects, follow_up, saw_stale)
            });
            dispatch_effects(timeout_effects);
            dispatch_effects_with_stale(follow_up, saw_stale);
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
    match rune_core::web_promise::JsFuture::from(promise).await {
        Ok(val) => extract_build_id(&val, expected_build_id),
        Err(err) => Err(classify_js_error(&err)),
    }
}

/// Invokes `window.__runeSplitLoad(logical_name)`, emitted by `scripts/web-build.sh --split`
/// (`#6720`), failing closed with [`SplitError::Compile`] if the browser shell hook is absent.
fn start_js_load(logical_name: &str) -> Result<js_sys::Promise, SplitError> {
    let Some((window, func)) = lookup_js_split_load() else {
        JS_SPLIT_LOAD_PRESENT.with(|cached| cached.set(false));
        return Err(SplitError::Compile);
    };
    JS_SPLIT_LOAD_PRESENT.with(|cached| cached.set(true));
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

fn classify_fetch_status(status: u16) -> SplitError {
    if matches!(status, 404 | 410) {
        SplitError::Stale {
            expected: read_main_build_id().unwrap_or_default(),
            found: format!("http-{status}").into_boxed_str(),
        }
    } else {
        SplitError::Fetch(status)
    }
}

fn classify_js_error(err: &JsValue) -> SplitError {
    if err.is_object() {
        // Align with `#7574`'s `web-chunk-loader.mjs` (`{ code: "stale", expected, found }`)
        // as well as `{ kind: "fetch" | "compile" | "timeout" | "stale", ... }`.
        let tag = read_opt_str_prop(err, "code").or_else(|| read_opt_str_prop(err, "kind"));
        if let Some(tag) = tag {
            match tag.to_ascii_lowercase().as_str() {
                "fetch" => return classify_fetch_status(read_u16_prop(err, "status")),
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
            return classify_fetch_status(status);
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