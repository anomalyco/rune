//! Off-thread browser Web Worker client for zero-import `mermaid.wasm` using the `RW01`
//! transferable `ArrayBuffer` framing protocol.
//!
//! Runs Mermaid parsing, Sugiyama layout, edge routing, and vector canvas assembly inside a
//! dedicated, terminable inline `Blob` `Worker` while servicing missing text measurements on the
//! main thread via `rune::text::{measure, measure_lines}` (`REPLY_NEED_MEASURES` ->
//! `OP_SUPPLY_AND_RENDER`). Enforces at most 1 in-flight request plus 1 latest-source slot per
//! [`JobKey`], a 500 ms per-request deadline, synchronous `pagehide` termination + `Blob` URL
//! revocation with BFCache `pageshow` lazy respawn, and automatic main-thread fallback if
//! `Worker`/`Blob` is unavailable or blocked by CSP.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use js_sys::{Uint8Array, WebAssembly};
use rune::Color;
use wasm_bindgen::{JsCast, JsValue, closure::Closure, prelude::wasm_bindgen};

use crate::DiagramStyle;
use crate::FenceId;
use crate::canvas::model::Hover;
use crate::error::MermaidError;
use crate::measure::measure_queries_on_main_thread;
use crate::web_state::{
    INIT_DEADLINE_MS, JobKey, LatestCoalescer, MAX_MEASURE_ROUNDS, MAX_OUTPUT_BYTES,
    MermaidWorkerEffect, MermaidWorkerEvent, MermaidWorkerMachine, MermaidWorkerState,
    REQUEST_DEADLINE_MS, SubmitOutcome,
};
use crate::wire::worker::{
    FenceKey, RW01_KIND_REPLY_ERR, RW01_KIND_REPLY_OK, SuppliedMeasure, WORKER_ERR_TRAPPED,
    WorkerReply, WorkerRequest, decode_rw01_reply, decode_worker_reply, encode_rw01_request,
    encode_worker_request,
};
use crate::wire::{
    FLAG_GROWING, FLAG_RESET_FENCE_SLOT, FLAG_USE_FENCE_SLOT, decode_scene_result,
    encode_style_request,
};

#[wasm_bindgen(module = "/src/web.js")]
extern "C" {
    #[wasm_bindgen(js_name = registerMermaidPageLifecycle)]
    fn register_page_lifecycle_js(on_page_hide: &js_sys::Function, on_page_show: &js_sys::Function);

    #[wasm_bindgen(js_name = supportsMermaidWorker)]
    fn supports_mermaid_worker_js() -> bool;

    #[wasm_bindgen(js_name = spawnMermaidWorker)]
    fn spawn_mermaid_worker_js(
        module: &WebAssembly::Module,
        on_ready: &js_sys::Function,
        on_init_err: &js_sys::Function,
        on_reply: &js_sys::Function,
        on_error: &js_sys::Function,
    ) -> JsValue;

    #[wasm_bindgen(js_name = postMermaidWorkerRequest)]
    fn post_mermaid_worker_request_js(handle: &JsValue, frame: &[u8]) -> bool;

    #[wasm_bindgen(js_name = terminateMermaidWorker)]
    fn terminate_mermaid_worker_js(handle: &JsValue);

    #[wasm_bindgen(js_name = scheduleMermaidTimer)]
    fn schedule_mermaid_timer_js(ms: i32, callback: &js_sys::Function) -> i32;

    #[wasm_bindgen(js_name = cancelMermaidTimer)]
    fn cancel_mermaid_timer_js(id: i32);
}

static NEXT_INSTANCE_GEN: AtomicU64 = AtomicU64::new(1);

fn next_instance_gen() -> u64 {
    NEXT_INSTANCE_GEN.fetch_add(1, Ordering::Relaxed)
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
        let id = schedule_mermaid_timer_js(ms, cb.as_ref().unchecked_ref());
        Self { id, cb: Some(cb) }
    }
}

impl Drop for ActiveTimer {
    fn drop(&mut self) {
        cancel_mermaid_timer_js(self.id);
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
        terminate_mermaid_worker_js(&self.handle);
        if let Some(closures) = self.closures.take() {
            defer_drop(closures);
        }
    }
}

#[derive(Clone)]
pub(crate) struct PendingJob {
    pub(crate) src: String,
    pub(crate) style: DiagramStyle,
    pub(crate) hover: Option<(Hover, Color)>,
    pub(crate) growing: bool,
    pub(crate) fence: Option<FenceKey>,
    pub(crate) reset_slot: bool,
    pub(crate) font_epoch: u64,
    pub(crate) module_gen: u64,
    pub(crate) rounds: u8,
    pub(crate) diagram_hint: String,
}

#[derive(Default)]
struct BridgeState {
    machine: MermaidWorkerMachine,
    module: Option<WebAssembly::Module>,
    zero_import: bool,
    live: Option<LiveWorker>,
    init_timer: Option<ActiveTimer>,
    req_timers: HashMap<u32, ActiveTimer>,
    coalescer: LatestCoalescer<PendingJob>,
    aux_req_id: u32,
    had_interrupted_on_hide: bool,
    lifecycle_cbs: Option<(Closure<dyn FnMut()>, Closure<dyn FnMut()>)>,
}

impl BridgeState {
    fn alloc_aux_req_id(&mut self) -> u32 {
        // Reserve high bit for fire-and-forget auxiliary messages (`OP_FORGET_FENCE`,
        // `OP_SUPPLY_MEASURES`) so they never collide with coalesced render `req_id`s.
        self.aux_req_id = self.aux_req_id.wrapping_add(1);
        let low = self.aux_req_id & 0x7fff_ffff;
        0x8000_0000 | low.max(1)
    }

    fn take_timers(&mut self) -> (Option<ActiveTimer>, Vec<ActiveTimer>) {
        let init = self.init_timer.take();
        let reqs: Vec<ActiveTimer> = self.req_timers.drain().map(|(_, t)| t).collect();
        (init, reqs)
    }
}

thread_local! {
    static BRIDGE: RefCell<BridgeState> = RefCell::new(BridgeState::default());
}

fn ensure_page_lifecycle_registered() {
    let funcs = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.lifecycle_cbs.is_some() {
            return None;
        }
        let on_hide = Closure::<dyn FnMut()>::new(|| {
            on_page_hide();
        });
        let on_show = Closure::<dyn FnMut()>::new(|| {
            on_page_show();
        });
        let hide_fn: js_sys::Function =
            on_hide.as_ref().unchecked_ref::<js_sys::Function>().clone();
        let show_fn: js_sys::Function =
            on_show.as_ref().unchecked_ref::<js_sys::Function>().clone();
        st.lifecycle_cbs = Some((on_hide, on_show));
        Some((hide_fn, show_fn))
    });
    if let Some((hide_fn, show_fn)) = funcs {
        register_page_lifecycle_js(&hide_fn, &show_fn);
    }
}

fn step_machine(event: MermaidWorkerEvent, cause: FaultCause) {
    let eff = BRIDGE.with(|cell| cell.borrow_mut().machine.step(event));
    apply_effect(eff, cause);
}

fn on_page_hide() {
    step_machine(MermaidWorkerEvent::PageHide, FaultCause::Trap);
}

fn on_page_show() {
    step_machine(MermaidWorkerEvent::PageShow, FaultCause::Trap);
}

pub(crate) fn can_use_worker() -> bool {
    BRIDGE.with(|cell| {
        let st = cell.borrow();
        st.zero_import
            && st.module.is_some()
            && !st.machine.is_fallback()
            && !st.machine.is_disposed()
            && !st.machine.is_suspended()
    })
}

pub(crate) fn configure_module(module: WebAssembly::Module, zero_import: bool) {
    ensure_page_lifecycle_registered();
    let reset_eff = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.module = Some(module);
        st.zero_import = zero_import;
        st.machine.step(MermaidWorkerEvent::Reset)
    });
    apply_effect(reset_eff, FaultCause::Trap);
    if !zero_import {
        let fb_eff = BRIDGE.with(|cell| {
            cell.borrow_mut().machine.step(MermaidWorkerEvent::Start {
                supports_worker: false,
                zero_import: false,
            })
        });
        apply_effect(fb_eff, FaultCause::Trap);
    }
}

pub(crate) fn reset() {
    let effect = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.module = None;
        st.zero_import = false;
        st.machine.step(MermaidWorkerEvent::Reset)
    });
    apply_effect(effect, FaultCause::Trap);
}

fn ensure_started() {
    let supports = supports_mermaid_worker_js();
    let effect = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.module.is_none() {
            return None;
        }
        let zero_import = st.zero_import;
        st.machine.step(MermaidWorkerEvent::Start {
            supports_worker: supports,
            zero_import,
        })
    });
    apply_effect(effect, FaultCause::Trap);
}

pub(crate) fn submit_job(key: JobKey, content_hash: u64, job: PendingJob) -> bool {
    ensure_started();
    let decision = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        if !st.machine.is_worker_active() {
            return None;
        }
        let outcome = st.coalescer.submit(key, content_hash, job);
        let ready_worker = st
            .machine
            .ready_gen()
            .and_then(|_| st.live.as_ref().map(|w| w.worker_id));
        Some((outcome, ready_worker))
    });
    let Some((outcome, ready_worker)) = decision else {
        return false;
    };
    match outcome {
        SubmitOutcome::DispatchNow { req_id } => {
            if let Some(worker_id) = ready_worker {
                dispatch_req(worker_id, req_id, Vec::new());
            }
            true
        }
        SubmitOutcome::CoalescedLatest | SubmitOutcome::AlreadyPending => true,
        SubmitOutcome::RejectedFull => false,
    }
}

pub(crate) fn forget_fence(id: FenceId) {
    let (old_timer, to_send) = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        let old_timer = st
            .coalescer
            .forget(JobKey::Fence(id))
            .and_then(|req_id| st.req_timers.remove(&req_id));
        if st.machine.ready_gen().is_none() {
            return (old_timer, None);
        }
        let send = st
            .live
            .as_ref()
            .map(|w| (w.handle.clone(), st.alloc_aux_req_id()));
        (old_timer, send)
    });
    drop(old_timer);
    if let Some((handle, req_id)) = to_send {
        let mut payload = Vec::with_capacity(25);
        let fk = FenceKey {
            document: id.document,
            index: id.index as u64,
            offset: id.offset as u64,
        };
        if encode_worker_request(&WorkerRequest::ForgetFence(fk), &mut payload).is_ok()
            && let Some(frame) = encode_rw01_request(req_id, &payload)
        {
            drop(post_mermaid_worker_request_js(&handle, &frame));
        }
    }
}

#[derive(Clone, Copy)]
enum FaultCause {
    Timeout,
    Trap,
}

fn teardown_worker(mark_hidden: bool) -> usize {
    let (old_live, init_t, req_ts, dropped) = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        let (init_t, req_ts) = st.take_timers();
        let dropped = st.coalescer.clear();
        if mark_hidden && dropped > 0 {
            st.had_interrupted_on_hide = true;
        }
        (st.live.take(), init_t, req_ts, dropped)
    });
    drop((init_t, req_ts, old_live));
    dropped
}

fn apply_effect(effect: Option<MermaidWorkerEffect>, cause: FaultCause) {
    match effect {
        None => {}
        Some(MermaidWorkerEffect::SpawnWorker { worker_id }) => spawn_worker(worker_id),
        Some(MermaidWorkerEffect::FlushQueued { worker_id, .. }) => flush_queued(worker_id),
        Some(MermaidWorkerEffect::TerminateAndFallback { .. }) => {
            if teardown_worker(false) > 0 {
                crate::wasm_host::wake_for_result();
            }
        }
        Some(MermaidWorkerEffect::TerminateAndFault { .. }) => {
            let (old_live, init_t, req_ts, in_flight) = BRIDGE.with(|cell| {
                let mut st = cell.borrow_mut();
                let (init_t, req_ts) = st.take_timers();
                let in_flight = st.coalescer.drain_in_flight_only();
                (st.live.take(), init_t, req_ts, in_flight)
            });
            drop((init_t, req_ts, old_live));
            let woke = !in_flight.is_empty();
            for (key, job) in in_flight {
                let err = match cause {
                    FaultCause::Timeout => MermaidError::LayoutLimitExceeded {
                        diagram: job.diagram_hint.clone(),
                    },
                    FaultCause::Trap => MermaidError::InternalError,
                };
                settle_job_result(key, &job, Err(err));
            }
            if woke {
                crate::wasm_host::wake_for_result();
            }
        }
        Some(MermaidWorkerEffect::TerminateForPageHide { .. }) => {
            teardown_worker(true);
        }
        Some(MermaidWorkerEffect::NotifyPageShow) => {
            let should_wake =
                BRIDGE.with(|cell| std::mem::take(&mut cell.borrow_mut().had_interrupted_on_hide));
            if should_wake {
                crate::wasm_host::wake_for_result();
            }
        }
        Some(MermaidWorkerEffect::TerminateAndDispose { .. })
        | Some(MermaidWorkerEffect::ClearPending) => {
            teardown_worker(false);
        }
    }
}

fn spawn_worker(worker_id: u64) {
    let Some(module) = BRIDGE.with(|cell| cell.borrow().module.clone()) else {
        step_machine(
            MermaidWorkerEvent::InitFailed { worker_id },
            FaultCause::Trap,
        );
        return;
    };

    let on_ready = Closure::<dyn FnMut()>::new(move || {
        let gen_id = next_instance_gen();
        let (old_timer, eff) = BRIDGE.with(|cell| {
            let mut st = cell.borrow_mut();
            let timer = st.init_timer.take();
            let eff = st.machine.step(MermaidWorkerEvent::Ready {
                worker_id,
                instance_gen: gen_id,
            });
            (timer, eff)
        });
        drop(old_timer);
        apply_effect(eff, FaultCause::Trap);
    });

    let on_init_err = Closure::<dyn FnMut()>::new(move || {
        step_machine(
            MermaidWorkerEvent::InitFailed { worker_id },
            FaultCause::Trap,
        );
    });

    let on_reply =
        Closure::<dyn FnMut(Uint8Array, bool)>::new(move |frame: Uint8Array, fatal: bool| {
            handle_reply(worker_id, frame, fatal);
        });

    let on_error = Closure::<dyn FnMut()>::new(move || {
        step_machine(MermaidWorkerEvent::Faulted { worker_id }, FaultCause::Trap);
    });

    let handle = spawn_mermaid_worker_js(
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
        step_machine(
            MermaidWorkerEvent::InitFailed { worker_id },
            FaultCause::Trap,
        );
        return;
    }

    let timer = ActiveTimer::arm(INIT_DEADLINE_MS, move || {
        step_machine(
            MermaidWorkerEvent::InitFailed { worker_id },
            FaultCause::Timeout,
        );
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
        if matches!(
            st.machine.state(),
            MermaidWorkerState::Starting { worker_id: cur } if cur == worker_id
        ) {
            (st.live.replace(live), st.init_timer.replace(timer))
        } else {
            (Some(live), Some(timer))
        }
    });
    drop(old_timer);
    drop(old_live);
}

fn flush_queued(worker_id: u64) {
    let req_ids = BRIDGE.with(|cell| {
        let st = cell.borrow();
        if st.live.as_ref().is_none_or(|w| w.worker_id != worker_id)
            || st.machine.ready_gen().is_none()
        {
            return Vec::new();
        }
        st.coalescer.all_in_flight_ids()
    });
    for req_id in req_ids {
        dispatch_req(worker_id, req_id, Vec::new());
    }
}

fn build_render_request(job: &PendingJob, supplied: Vec<SuppliedMeasure>) -> Option<Vec<u8>> {
    let mut style_bytes = Vec::with_capacity(256);
    encode_style_request(&job.style, job.hover, None, &mut style_bytes).ok()?;
    let mut flags = if job.growing { FLAG_GROWING } else { 0 };
    if job.fence.is_some() {
        flags |= FLAG_USE_FENCE_SLOT;
        if job.reset_slot {
            flags |= FLAG_RESET_FENCE_SLOT;
        }
    }
    let req = WorkerRequest::RenderScene {
        flags,
        font_epoch: job.font_epoch,
        fence: job.fence,
        src: job.src.clone(),
        style_bytes,
        supplied,
    };
    let mut payload = Vec::with_capacity(job.src.len() + 512);
    encode_worker_request(&req, &mut payload).ok()?;
    Some(payload)
}

fn send_supplied_chunks(handle: &JsValue, font_epoch: u64, supplied: &[SuppliedMeasure]) -> bool {
    let mut chunk_start = 0usize;
    while chunk_start < supplied.len() {
        let mut chunk_end = supplied.len();
        let mut encoded = Vec::new();
        loop {
            let req = WorkerRequest::SupplyMeasures {
                font_epoch,
                supplied: supplied[chunk_start..chunk_end].to_vec(),
            };
            if encode_worker_request(&req, &mut encoded).is_ok() {
                break;
            }
            if chunk_end - chunk_start <= 1 {
                return false;
            }
            chunk_end = chunk_start + (chunk_end - chunk_start) / 2;
        }
        let aux_id = BRIDGE.with(|cell| cell.borrow_mut().alloc_aux_req_id());
        let Some(frame) = encode_rw01_request(aux_id, &encoded) else {
            return false;
        };
        if !post_mermaid_worker_request_js(handle, &frame) {
            return false;
        }
        chunk_start = chunk_end;
    }
    true
}

fn dispatch_req(worker_id: u64, req_id: u32, supplied: Vec<SuppliedMeasure>) {
    let info = BRIDGE.with(|cell| {
        let st = cell.borrow();
        let live = st.live.as_ref().filter(|w| w.worker_id == worker_id)?;
        let (_, job) = st.coalescer.in_flight(req_id)?;
        Some((live.handle.clone(), job.clone()))
    });
    let Some((handle, job)) = info else {
        return;
    };

    let payload = match build_render_request(&job, supplied.clone()) {
        Some(p) => Some(p),
        None if !supplied.is_empty() => {
            if !send_supplied_chunks(&handle, job.font_epoch, &supplied) {
                None
            } else {
                build_render_request(&job, Vec::new())
            }
        }
        None => None,
    };

    let Some(frame) = payload.and_then(|p| encode_rw01_request(req_id, &p)) else {
        finish_job_with_result(worker_id, req_id, Err(MermaidError::InternalError));
        return;
    };

    let timer = ActiveTimer::arm(REQUEST_DEADLINE_MS, move || {
        step_machine(
            MermaidWorkerEvent::Faulted { worker_id },
            FaultCause::Timeout,
        );
    });

    let armed = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        let still_live = st.live.as_ref().is_some_and(|w| w.worker_id == worker_id)
            && st.coalescer.in_flight(req_id).is_some();
        if still_live {
            let old = st.req_timers.insert(req_id, timer);
            (true, old)
        } else {
            (false, Some(timer))
        }
    });
    drop(armed.1);
    if !armed.0 {
        return;
    }

    if !post_mermaid_worker_request_js(&handle, &frame) {
        step_machine(MermaidWorkerEvent::Faulted { worker_id }, FaultCause::Trap);
    }
}

fn handle_reply(worker_id: u64, frame: Uint8Array, fatal: bool) {
    let mut bytes = vec![0u8; frame.length() as usize];
    frame.copy_to(&mut bytes);
    let Some((kind, req_id, payload)) = decode_rw01_reply(&bytes, MAX_OUTPUT_BYTES) else {
        step_machine(MermaidWorkerEvent::Faulted { worker_id }, FaultCause::Trap);
        return;
    };

    // Ignore replies to fire-and-forget auxiliary messages (`OP_FORGET_FENCE`, `OP_SUPPLY_MEASURES`).
    if (req_id & 0x8000_0000) != 0 {
        if fatal
            || (kind == RW01_KIND_REPLY_ERR && payload.first().copied() == Some(WORKER_ERR_TRAPPED))
        {
            step_machine(MermaidWorkerEvent::Faulted { worker_id }, FaultCause::Trap);
        }
        return;
    }

    let (is_current, old_timer) = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        let current = st.live.as_ref().is_some_and(|w| w.worker_id == worker_id);
        let timer = if current {
            st.req_timers.remove(&req_id)
        } else {
            None
        };
        (current, timer)
    });
    drop(old_timer);
    if !is_current {
        return;
    }

    let trapped = fatal
        || (kind == RW01_KIND_REPLY_ERR && payload.first().copied() == Some(WORKER_ERR_TRAPPED));
    if trapped {
        step_machine(MermaidWorkerEvent::Faulted { worker_id }, FaultCause::Trap);
        return;
    }

    if kind != RW01_KIND_REPLY_OK {
        finish_job_with_result(worker_id, req_id, Err(MermaidError::InternalError));
        return;
    }

    let Ok(reply) = decode_worker_reply(payload) else {
        finish_job_with_result(worker_id, req_id, Err(MermaidError::InternalError));
        return;
    };

    match reply {
        WorkerReply::NeedMeasures(queries) => {
            let next = BRIDGE.with(|cell| {
                let mut st = cell.borrow_mut();
                let (_, job) = st.coalescer.in_flight_mut(req_id)?;
                if job.rounds >= MAX_MEASURE_ROUNDS {
                    return Some((None, job.style.font));
                }
                job.rounds += 1;
                let base_font = job.style.font;
                let new_id = st.coalescer.advance_req_id(req_id);
                Some((new_id, base_font))
            });
            match next {
                Some((Some(new_req_id), base_font)) => {
                    let supplied = measure_queries_on_main_thread(base_font, &queries);
                    dispatch_req(worker_id, new_req_id, supplied);
                }
                Some((None, _)) => {
                    finish_job_with_result(worker_id, req_id, Err(MermaidError::InternalError));
                }
                None => {}
            }
        }
        WorkerReply::Scene(md01) => {
            let base_font = BRIDGE.with(|cell| {
                cell.borrow()
                    .coalescer
                    .in_flight(req_id)
                    .map(|(_, job)| job.style.font)
            });
            let Some(base_font) = base_font else {
                return;
            };
            let decoded = match decode_scene_result(&md01, base_font) {
                Ok(resp) => resp.result,
                Err(_) => Err(MermaidError::InternalError),
            };
            finish_job_with_result(worker_id, req_id, decoded);
        }
        _ => {
            finish_job_with_result(worker_id, req_id, Err(MermaidError::InternalError));
        }
    }
}

fn finish_job_with_result(
    worker_id: u64,
    req_id: u32,
    result: Result<crate::canvas::Scene, MermaidError>,
) {
    let completed = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.live.as_ref().is_none_or(|w| w.worker_id != worker_id) {
            return None;
        }
        let timer = st.req_timers.remove(&req_id);
        let out = st.coalescer.complete(req_id);
        Some((timer, out))
    });
    let Some((old_timer, out)) = completed else {
        return;
    };
    drop(old_timer);
    let Some(done) = out else {
        return;
    };
    let ok = result.is_ok();
    settle_job_result(done.key, &done.finished, result);
    if let Some(next_req_id) = done.next_dispatch {
        if ok && matches!(done.key, JobKey::Fence(_)) {
            let prev_src = &done.finished.src;
            BRIDGE.with(|cell| {
                if let Some((_, next_job)) = cell.borrow_mut().coalescer.in_flight_mut(next_req_id)
                    && !prev_src.is_empty()
                    && next_job.src.starts_with(prev_src.as_str())
                    && matches!(
                        next_job.src.as_bytes().get(prev_src.len()),
                        Some(b'\n' | b'\r')
                    )
                {
                    next_job.reset_slot = false;
                }
            });
        }
        dispatch_req(worker_id, next_req_id, Vec::new());
    }
    crate::wasm_host::wake_for_result();
}

fn settle_job_result(
    key: JobKey,
    job: &PendingJob,
    result: Result<crate::canvas::Scene, MermaidError>,
) {
    match key {
        JobKey::Scene(_) => {
            crate::canvas::scenes::store_async_result(
                &job.src,
                &job.style,
                job.hover,
                job.growing,
                job.font_epoch,
                job.module_gen,
                result,
            );
        }
        JobKey::Fence(id) => {
            crate::canvas::fences::apply_async_fence_result(
                id,
                &job.src,
                &job.style,
                job.hover,
                job.font_epoch,
                job.module_gen,
                result,
            );
        }
    }
}
