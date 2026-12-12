//! Off-thread browser Web Worker client for `vendor/highlights.wasm` using the `RW01` transferable
//! `ArrayBuffer` framing protocol.
//!
//! Runs `highlights.wasm` inside one dedicated, terminable Blob `Worker` whose JS import shim
//! (`src/web.js`) supplies `env.is_id_start` and `env.is_id_continue` with exact `env.rs` parity
//! (zero changes to `vendor/highlights.wasm`). Re-instantiates from the compiled
//! `WebAssembly.Module` inside the Worker whenever linear memory exceeds `2 MiB` after job
//! settlement, enforces an `8 MiB` linear-memory hard cap and `250 ms` per-job watchdog, routes
//! browser `pagehide` / BFCache `pageshow` synchronously through [`HighlightsWorkerMachine`], and
//! falls back automatically to the pooled main-thread `IDLE_INSTANCE` when `Worker`/`Blob` is
//! blocked by CSP or unavailable.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::VecDeque;
use std::ops::Range;

use js_sys::{Uint8Array, WebAssembly};
use rustc_hash::FxHashMap;
use wasm_bindgen::{JsCast, JsValue, closure::Closure, prelude::wasm_bindgen};

use crate::web_state::{
    ERR_OVER_MEMORY, ERR_REJECTED, ERR_TRAPPED, HighlightsWorkerEffect, HighlightsWorkerEvent,
    HighlightsWorkerMachine, MAX_WORKER_REPLY_BYTES, WIRE_KIND_REPLY_ERR, WIRE_KIND_REPLY_OK,
    WORKER_JOB_WATCHDOG_MS, WorkerCacheKey, WorkerResultCache, decode_highlight_reply,
    decode_rw01_reply, encode_highlight_payload, encode_rw01_request,
};
use crate::{Lang, Token};

const INIT_DEADLINE_MS: i32 = 5_000;
const MAX_QUEUED_JOBS: usize = 64;

#[wasm_bindgen(module = "/src/web.js")]
extern "C" {
    #[wasm_bindgen(js_name = registerHighlightsPageLifecycle)]
    fn register_highlights_page_lifecycle_js(
        on_page_hide: &js_sys::Function,
        on_page_show: &js_sys::Function,
    );

    #[wasm_bindgen(js_name = supportsHighlightsWorker)]
    fn supports_highlights_worker_js() -> bool;

    #[wasm_bindgen(js_name = spawnHighlightsWorker)]
    fn spawn_highlights_worker_js(
        module: &WebAssembly::Module,
        on_ready: &js_sys::Function,
        on_init_err: &js_sys::Function,
        on_reply: &js_sys::Function,
        on_error: &js_sys::Function,
    ) -> JsValue;

    #[wasm_bindgen(js_name = postHighlightsWorkerRequest)]
    fn post_highlights_worker_request_js(handle: &JsValue, frame: &[u8]) -> bool;

    #[wasm_bindgen(js_name = terminateHighlightsWorker)]
    fn terminate_highlights_worker_js(handle: &JsValue);

    #[wasm_bindgen(js_name = scheduleHighlightsTimer)]
    fn schedule_highlights_timer_js(ms: i32, callback: &js_sys::Function) -> i32;

    #[wasm_bindgen(js_name = cancelHighlightsTimer)]
    fn cancel_highlights_timer_js(id: i32);
}

/// Outcome of querying the off-thread Web Worker highlight lane for `(lang, src)`.
pub(crate) enum WorkerHighlightOutcome {
    /// Worker already finished this snippet; exact dedicated-lexer runs returned immediately.
    Hit(Vec<(Range<usize>, Token)>),
    /// Module is still loading or a Worker job is queued/in flight; caller should render
    /// [`crate::Lang::AUTO`] provisionally and upgrade when the waker fires.
    Pending,
    /// Worker is unavailable/CSP-blocked, disposed, headless (no waker), or this snippet declined
    /// off-thread execution; caller should run on the pooled main-thread `IDLE_INSTANCE`.
    UseMainThread,
}

/// Defers dropping retired `wasm_bindgen::Closure` objects onto the next microtask so callbacks
/// that synchronously dispose or replace their owner never free their own active JS->Wasm frame.
fn defer_drop<T: 'static>(value: T) {
    wasm_bindgen_futures::spawn_local(async move {
        drop(value);
    });
}

struct ActiveTimer {
    id: i32,
    cb: Option<Closure<dyn FnMut()>>,
}

impl ActiveTimer {
    fn arm(ms: i32, f: impl FnOnce() + 'static) -> Self {
        let mut cell = Some(f);
        let cb = Closure::<dyn FnMut()>::new(move || {
            if let Some(run) = cell.take() {
                run();
            }
        });
        let id = schedule_highlights_timer_js(ms, cb.as_ref().unchecked_ref());
        Self { id, cb: Some(cb) }
    }
}

impl Drop for ActiveTimer {
    fn drop(&mut self) {
        cancel_highlights_timer_js(self.id);
        if let Some(cb) = self.cb.take() {
            defer_drop(cb);
        }
    }
}

struct WorkerClosures {
    _on_ready: Closure<dyn FnMut()>,
    _on_init_err: Closure<dyn FnMut()>,
    _on_reply: Closure<dyn FnMut(Uint8Array, bool)>,
    _on_error: Closure<dyn FnMut()>,
}

struct LiveWorker {
    worker_id: u64,
    handle: JsValue,
    closures: Option<WorkerClosures>,
}

impl Drop for LiveWorker {
    fn drop(&mut self) {
        terminate_highlights_worker_js(&self.handle);
        if let Some(closures) = self.closures.take() {
            defer_drop(closures);
        }
    }
}

struct QueuedJob {
    epoch: u64,
    key: WorkerCacheKey,
    src: Box<str>,
    payload: Vec<u8>,
}

struct InFlightJob {
    epoch: u64,
    key: WorkerCacheKey,
    src: Box<str>,
    _watchdog: ActiveTimer,
}

#[derive(Default)]
struct BridgeState {
    machine: HighlightsWorkerMachine,
    module: Option<WebAssembly::Module>,
    live: Option<LiveWorker>,
    init_timer: Option<ActiveTimer>,
    lifecycle_cbs: Option<(Closure<dyn FnMut()>, Closure<dyn FnMut(bool)>)>,
    next_req_id: u32,
    queued: VecDeque<QueuedJob>,
    in_flight: FxHashMap<u32, InFlightJob>,
    cache: WorkerResultCache,
}

impl BridgeState {
    fn alloc_req_id(&mut self) -> u32 {
        self.next_req_id = self.next_req_id.wrapping_add(1);
        if self.next_req_id == 0 {
            self.next_req_id = 1;
        }
        self.next_req_id
    }

    fn clear_pending_jobs(&mut self, mark_failed: bool) -> Vec<ActiveTimer> {
        let mut timers = Vec::with_capacity(self.in_flight.len());
        self.queued.clear();
        for (_, job) in self.in_flight.drain() {
            if mark_failed {
                self.cache.mark_failed(job.epoch, job.key);
            }
            timers.push(job._watchdog);
        }
        self.cache.clear_in_flight();
        timers
    }
}

thread_local! {
    static BRIDGE: RefCell<BridgeState> = RefCell::new(BridgeState::default());
}

fn ensure_page_lifecycle_registered() {
    let fns = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.lifecycle_cbs.is_some() {
            return None;
        }
        let hide_cb = Closure::<dyn FnMut()>::new(|| {
            on_page_hide();
        });
        let show_cb = Closure::<dyn FnMut(bool)>::new(|persisted: bool| {
            on_page_show(persisted);
        });
        let hide_fn: js_sys::Function = hide_cb.as_ref().unchecked_ref::<js_sys::Function>().clone();
        let show_fn: js_sys::Function = show_cb.as_ref().unchecked_ref::<js_sys::Function>().clone();
        st.lifecycle_cbs = Some((hide_cb, show_cb));
        Some((hide_fn, show_fn))
    });
    if let Some((hide_fn, show_fn)) = fns {
        register_highlights_page_lifecycle_js(&hide_fn, &show_fn);
    }
}

fn on_page_hide() {
    let effect = BRIDGE.with(|cell| cell.borrow_mut().machine.step(HighlightsWorkerEvent::PageHide));
    apply_effect(effect);
    crate::wasm_host::clear_idle_instance();
}

fn on_page_show(persisted: bool) {
    let effect = BRIDGE.with(|cell| {
        cell.borrow_mut()
            .machine
            .step(HighlightsWorkerEvent::PageShow { persisted })
    });
    apply_effect(effect);
}

/// Registers the compiled `highlights.wasm` module and starts the off-thread Web Worker if
/// supported, or enters `HighlightsWorkerState::Fallback` when `Worker`/`Blob` is unavailable.
pub(crate) fn start_with_module(module: WebAssembly::Module) {
    ensure_page_lifecycle_registered();
    let supports = supports_highlights_worker_js();
    let effect = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.module = Some(module);
        st.machine
            .step(HighlightsWorkerEvent::Start { supports_worker: supports })
    });
    apply_effect(effect);
}

/// Terminates any running Web Worker, clears cached off-thread results, and returns the machine
/// to `Idle` for a newly configured `highlights.wasm` URL.
pub(crate) fn reset() {
    let effect = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.module = None;
        st.cache.invalidate();
        st.machine.step(HighlightsWorkerEvent::Reset)
    });
    apply_effect(effect);
}

/// Queries or schedules an off-thread `OP_HIGHLIGHT` job for `(lang, src)`.
pub(crate) fn try_highlight_off_thread(lang: Lang, src: &str) -> WorkerHighlightOutcome {
    if !crate::wasm_host::has_waker() {
        return WorkerHighlightOutcome::UseMainThread;
    }
    let key = WorkerCacheKey::new(lang.0, src);
    let supports = supports_highlights_worker_js();
    let (outcome, effect) = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.machine.is_fallback() || st.machine.is_disposed() || st.module.is_none() {
            return (WorkerHighlightOutcome::UseMainThread, None);
        }
        if let Some(runs) = st.cache.get(key, src) {
            return (WorkerHighlightOutcome::Hit(runs.to_vec()), None);
        }
        if st.cache.is_failed(key) {
            return (WorkerHighlightOutcome::UseMainThread, None);
        }
        if st.cache.is_in_flight(key) {
            let eff = st
                .machine
                .step(HighlightsWorkerEvent::Start { supports_worker: supports });
            return (WorkerHighlightOutcome::Pending, eff);
        }
        if st.queued.len() >= MAX_QUEUED_JOBS {
            return (WorkerHighlightOutcome::UseMainThread, None);
        }
        let Some(payload) = encode_highlight_payload(lang.0, src) else {
            return (WorkerHighlightOutcome::UseMainThread, None);
        };
        if !st.cache.mark_in_flight(key) {
            return (WorkerHighlightOutcome::Pending, None);
        }
        let epoch = st.cache.epoch();
        st.queued.push_back(QueuedJob {
            epoch,
            key,
            src: Box::<str>::from(src),
            payload,
        });
        let eff = if st.machine.is_ready() {
            st.machine
                .active_worker_id()
                .map(|worker_id| HighlightsWorkerEffect::FlushQueued { worker_id })
        } else {
            st.machine
                .step(HighlightsWorkerEvent::Start { supports_worker: supports })
        };
        (WorkerHighlightOutcome::Pending, eff)
    });
    apply_effect(effect);
    outcome
}

fn take_live_and_clear(
    mark_failed: bool,
) -> (Option<LiveWorker>, Option<ActiveTimer>, Vec<ActiveTimer>) {
    BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        let live = st.live.take();
        let init_timer = st.init_timer.take();
        let timers = st.clear_pending_jobs(mark_failed);
        (live, init_timer, timers)
    })
}

fn apply_effect(effect: Option<HighlightsWorkerEffect>) {
    match effect {
        None => {}
        Some(HighlightsWorkerEffect::SpawnWorker { worker_id }) => spawn_worker(worker_id),
        Some(HighlightsWorkerEffect::FlushQueued { worker_id }) => flush_queued(worker_id),
        Some(HighlightsWorkerEffect::TerminateAndFallback { .. }) => {
            let (old_live, old_init, old_timers) = take_live_and_clear(false);
            drop(old_timers);
            drop(old_init);
            drop(old_live);
            crate::wasm_host::notify_waker();
        }
        Some(HighlightsWorkerEffect::TerminateForRestart { .. }) => {
            let (old_live, old_init, old_timers) = take_live_and_clear(true);
            drop(old_timers);
            drop(old_init);
            drop(old_live);
            crate::wasm_host::notify_waker();
        }
        Some(HighlightsWorkerEffect::TerminateForPageHide { .. }) => {
            let (old_live, old_init, old_timers) = take_live_and_clear(false);
            drop(old_timers);
            drop(old_init);
            drop(old_live);
        }
        Some(HighlightsWorkerEffect::TerminateAndDispose { .. }) => {
            let (old_live, old_init, old_timers) = take_live_and_clear(false);
            drop(old_timers);
            drop(old_init);
            drop(old_live);
        }
        Some(HighlightsWorkerEffect::WakeAfterPageShow) => {
            crate::wasm_host::notify_waker();
        }
        Some(HighlightsWorkerEffect::RejectPending) => {
            let (old_init, old_timers) = BRIDGE.with(|cell| {
                let mut st = cell.borrow_mut();
                (st.init_timer.take(), st.clear_pending_jobs(false))
            });
            drop(old_timers);
            drop(old_init);
        }
    }
}

fn spawn_worker(worker_id: u64) {
    let Some(module) = BRIDGE.with(|cell| cell.borrow().module.clone()) else {
        let eff = BRIDGE.with(|cell| {
            cell.borrow_mut()
                .machine
                .step(HighlightsWorkerEvent::InitFailed { worker_id })
        });
        apply_effect(eff);
        return;
    };

    let on_ready = Closure::<dyn FnMut()>::new(move || {
        let (old_timer, eff) = BRIDGE.with(|cell| {
            let mut st = cell.borrow_mut();
            let timer = st.init_timer.take();
            let eff = st
                .machine
                .step(HighlightsWorkerEvent::Ready { worker_id });
            (timer, eff)
        });
        drop(old_timer);
        apply_effect(eff);
    });

    let on_init_err = Closure::<dyn FnMut()>::new(move || {
        let eff = BRIDGE.with(|cell| {
            cell.borrow_mut()
                .machine
                .step(HighlightsWorkerEvent::InitFailed { worker_id })
        });
        apply_effect(eff);
    });

    let on_reply = Closure::<dyn FnMut(Uint8Array, bool)>::new(move |frame: Uint8Array, fatal: bool| {
        handle_reply(worker_id, frame, fatal);
    });

    let on_error = Closure::<dyn FnMut()>::new(move || {
        let eff = BRIDGE.with(|cell| {
            cell.borrow_mut()
                .machine
                .step(HighlightsWorkerEvent::Faulted { worker_id })
        });
        apply_effect(eff);
    });

    let handle = spawn_highlights_worker_js(
        &module,
        on_ready.as_ref().unchecked_ref(),
        on_init_err.as_ref().unchecked_ref(),
        on_reply.as_ref().unchecked_ref(),
        on_error.as_ref().unchecked_ref(),
    );

    if handle.is_null() || handle.is_undefined() {
        defer_drop(WorkerClosures {
            _on_ready: on_ready,
            _on_init_err: on_init_err,
            _on_reply: on_reply,
            _on_error: on_error,
        });
        let eff = BRIDGE.with(|cell| {
            cell.borrow_mut()
                .machine
                .step(HighlightsWorkerEvent::InitFailed { worker_id })
        });
        apply_effect(eff);
        return;
    }

    let timer = ActiveTimer::arm(INIT_DEADLINE_MS, move || {
        let eff = BRIDGE.with(|cell| {
            cell.borrow_mut()
                .machine
                .step(HighlightsWorkerEvent::InitFailed { worker_id })
        });
        apply_effect(eff);
    });

    let live = LiveWorker {
        worker_id,
        handle,
        closures: Some(WorkerClosures {
            _on_ready: on_ready,
            _on_init_err: on_init_err,
            _on_reply: on_reply,
            _on_error: on_error,
        }),
    };

    let (old_live, old_timer) = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.machine.active_worker_id() == Some(worker_id) {
            let prev_live = st.live.replace(live);
            let prev_timer = st.init_timer.replace(timer);
            (prev_live, prev_timer)
        } else {
            (Some(live), Some(timer))
        }
    });
    drop(old_timer);
    drop(old_live);
}

fn flush_queued(worker_id: u64) {
    loop {
        let next = BRIDGE.with(|cell| {
            let mut st = cell.borrow_mut();
            if !st.machine.is_ready() || st.machine.active_worker_id() != Some(worker_id) {
                return None;
            }
            let handle = st
                .live
                .as_ref()
                .filter(|w| w.worker_id == worker_id)
                .map(|w| w.handle.clone())?;
            let job = st.queued.pop_front()?;
            let req_id = st.alloc_req_id();
            Some((handle, req_id, job))
        });
        let Some((handle, req_id, job)) = next else {
            return;
        };
        let Some(frame) = encode_rw01_request(req_id, &job.payload) else {
            BRIDGE.with(|cell| {
                cell.borrow_mut().cache.mark_failed(job.epoch, job.key);
            });
            continue;
        };
        let watchdog = ActiveTimer::arm(WORKER_JOB_WATCHDOG_MS, move || {
            let eff = BRIDGE.with(|cell| {
                cell.borrow_mut()
                    .machine
                    .step(HighlightsWorkerEvent::TimedOut { worker_id })
            });
            apply_effect(eff);
        });
        let installed = BRIDGE.with(|cell| {
            let mut st = cell.borrow_mut();
            if !st.machine.is_ready() || st.machine.active_worker_id() != Some(worker_id) {
                return Err(watchdog);
            }
            st.in_flight.insert(
                req_id,
                InFlightJob {
                    epoch: job.epoch,
                    key: job.key,
                    src: job.src,
                    _watchdog: watchdog,
                },
            );
            Ok(())
        });
        if let Err(unused_timer) = installed {
            drop(unused_timer);
            return;
        }
        if !post_highlights_worker_request_js(&handle, &frame) {
            let eff = BRIDGE.with(|cell| {
                cell.borrow_mut()
                    .machine
                    .step(HighlightsWorkerEvent::Faulted { worker_id })
            });
            apply_effect(eff);
            return;
        }
    }
}

fn handle_reply(worker_id: u64, frame: Uint8Array, fatal: bool) {
    let raw = frame.to_vec();
    let Some((kind, req_id, payload)) = decode_rw01_reply(&raw, MAX_WORKER_REPLY_BYTES) else {
        let eff = BRIDGE.with(|cell| {
            cell.borrow_mut()
                .machine
                .step(HighlightsWorkerEvent::Faulted { worker_id })
        });
        apply_effect(eff);
        return;
    };

    let job = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.machine.active_worker_id() != Some(worker_id) {
            return None;
        }
        st.in_flight.remove(&req_id)
    });
    let Some(job) = job else {
        if fatal {
            let eff = BRIDGE.with(|cell| {
                cell.borrow_mut()
                    .machine
                    .step(HighlightsWorkerEvent::Faulted { worker_id })
            });
            apply_effect(eff);
        }
        return;
    };
    let InFlightJob { epoch, key, src, _watchdog } = job;
    drop(_watchdog);

    if kind == WIRE_KIND_REPLY_OK
        && let Some(record_bytes) = decode_highlight_reply(payload)
    {
        let mut runs = Vec::new();
        crate::push_runs_bytes(&mut runs, &src, record_bytes);
        let stored = BRIDGE.with(|cell| {
            let mut st = cell.borrow_mut();
            let _ = st
                .machine
                .step(HighlightsWorkerEvent::JobCompleted { worker_id });
            st.cache.insert(epoch, key, src, runs)
        });
        if stored {
            crate::wasm_host::notify_waker();
        }
        return;
    }

    let err_code = if kind == WIRE_KIND_REPLY_ERR {
        payload.first().copied().unwrap_or(ERR_TRAPPED)
    } else {
        ERR_TRAPPED
    };
    let fault = fatal || !matches!(err_code, ERR_REJECTED | ERR_OVER_MEMORY);
    let eff = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.cache.mark_failed(epoch, key);
        if fault {
            st.machine
                .step(HighlightsWorkerEvent::Faulted { worker_id })
        } else {
            None
        }
    });
    if eff.is_some() {
        apply_effect(eff);
    } else {
        crate::wasm_host::notify_waker();
    }
}