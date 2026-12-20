//! Off-thread browser Web Worker client for zero-import `mermaid.wasm` using the `RW01`
//! transferable `ArrayBuffer` framing protocol.
//!
//! Runs Mermaid parsing, Sugiyama layout, edge routing, and vector canvas assembly inside a
//! dedicated, terminable inline `Blob` `Worker`. Worker replies (`REPLY_NEED_MEASURES` and
//! completed scenes) are queued into an inbox and woken via `set_web_waker`; the originating
//! runtime drains the inbox during its view-build scope so text measurements run against the
//! live `TextSystem` + `font_epoch()` and settled scenes commit into the originating runtime's
//! `scenes`/`fences` slot. Enforces at most 1 in-flight + 1 latest-source slot per [`JobKey`],
//! one absolute 500 ms per-job deadline (kept active as a watchdog even on `forget_fence`),
//! synchronous `pagehide` termination + `Blob` URL revocation with BFCache `pageshow` lazy
//! respawn, and automatic main-thread fallback if `Worker`/`Blob` is blocked by CSP.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};

use js_sys::{Uint8Array, WebAssembly};
use rune_core::fx::{FxHashMap, FxHashSet};
use wasm_bindgen::{JsCast, closure::Closure};

use crate::FenceId;
use crate::canvas::Scene;
use crate::canvas::scenes::settled_epoch;
use crate::error::MermaidError;
use crate::measure::measure_queries_on_main_thread;
use crate::web_state::{
    INIT_DEADLINE_MS, JobKey, LatestCoalescer, MAX_MEASURE_ROUNDS, MAX_OUTPUT_BYTES,
    MermaidWorkerEffect, MermaidWorkerEvent, MermaidWorkerMachine, MermaidWorkerState,
    REQUEST_DEADLINE_MS, SubmitOutcome,
};
use crate::wire::decode_scene_result;
use crate::wire::worker::{
    FenceKey, RW01_KIND_REPLY_ERR, RW01_KIND_REPLY_OK, SuppliedMeasure, WORKER_ERR_TRAPPED,
    WorkerReply, WorkerRequest, decode_rw01_reply, decode_worker_reply, encode_rw01_request,
    encode_worker_request,
};
pub(crate) use crate::worker::PendingJob;
use crate::worker::{
    ActiveTimer, CompletedJob, LiveWorker, PendingMeasureTask, WorkerClosures,
    build_render_request, defer_drop, extends_lines, now_mermaid_ms_js,
    post_mermaid_worker_request_js, queries_signature, register_page_lifecycle_js,
    send_supplied_chunks, spawn_mermaid_worker_js, supports_mermaid_worker_js,
};

const MAX_INBOX_ITEMS: usize = 128;

static NEXT_INSTANCE_GEN: AtomicU64 = AtomicU64::new(1);

fn next_instance_gen() -> u64 {
    NEXT_INSTANCE_GEN.fetch_add(1, Ordering::Relaxed)
}

#[derive(Default)]
struct BridgeState {
    machine: MermaidWorkerMachine,
    module: Option<WebAssembly::Module>,
    zero_import: bool,
    live: Option<LiveWorker>,
    init_timer: Option<ActiveTimer>,
    req_timers: FxHashMap<u32, ActiveTimer>,
    forgotten_reqs: FxHashSet<u32>,
    coalescer: LatestCoalescer<PendingJob>,
    last_guest_good_src: FxHashMap<FenceId, String>,
    pending_measures: Vec<PendingMeasureTask>,
    completed_inbox: VecDeque<CompletedJob>,
    aux_req_id: u32,
    had_interrupted_on_hide: bool,
    lifecycle_cbs: Option<(Closure<dyn FnMut()>, Closure<dyn FnMut()>)>,
}

impl BridgeState {
    fn alloc_aux_req_id(&mut self) -> u32 {
        self.aux_req_id = self.aux_req_id.wrapping_add(1);
        0x8000_0000 | (self.aux_req_id & 0x7fff_ffff).max(1)
    }

    fn take_timers(&mut self) -> (Option<ActiveTimer>, Vec<ActiveTimer>) {
        let init = self.init_timer.take();
        let reqs: Vec<ActiveTimer> = self.req_timers.drain().map(|(_, t)| t).collect();
        (init, reqs)
    }

    fn push_completed(&mut self, item: CompletedJob) {
        if self.completed_inbox.len() >= MAX_INBOX_ITEMS {
            self.completed_inbox.pop_front();
        }
        self.completed_inbox.push_back(item);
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
        let on_hide = Closure::<dyn FnMut()>::new(on_page_hide);
        let on_show = Closure::<dyn FnMut()>::new(on_page_show);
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

#[derive(Clone, Copy)]
enum FaultCause {
    Timeout(Option<u32>),
    Trap(Option<u32>),
}

fn step_machine(event: MermaidWorkerEvent, cause: FaultCause) {
    let eff = BRIDGE.with(|cell| cell.borrow_mut().machine.step(event));
    apply_effect(eff, cause);
}

fn on_page_hide() {
    step_machine(MermaidWorkerEvent::PageHide, FaultCause::Trap(None));
}

fn on_page_show() {
    step_machine(MermaidWorkerEvent::PageShow, FaultCause::Trap(None));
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
        st.completed_inbox.clear();
        st.machine.step(MermaidWorkerEvent::Reset)
    });
    apply_effect(reset_eff, FaultCause::Trap(None));
    if !zero_import {
        step_machine(
            MermaidWorkerEvent::Start {
                supports_worker: false,
                zero_import: false,
            },
            FaultCause::Trap(None),
        );
    }
}

pub(crate) fn reset() {
    let effect = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.module = None;
        st.zero_import = false;
        st.completed_inbox.clear();
        st.machine.step(MermaidWorkerEvent::Reset)
    });
    apply_effect(effect, FaultCause::Trap(None));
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
    apply_effect(effect, FaultCause::Trap(None));
}

/// Drains completed Worker scenes and pending `REPLY_NEED_MEASURES` tasks inside the originating
/// Rune runtime's active view-build scope so `runtime_slot_with_trim` and `rune::text::{measure,
/// font_epoch}` always observe the live runtime.
pub(crate) fn drain_inbox() {
    let (completed, measures) = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        (
            std::mem::take(&mut st.completed_inbox),
            std::mem::take(&mut st.pending_measures),
        )
    });

    for item in completed {
        match item.key {
            JobKey::Scene(_) => crate::canvas::scenes::store_async_result(
                &item.src,
                &item.style,
                item.hover,
                item.growing,
                item.font_epoch,
                item.module_gen,
                item.result,
            ),
            JobKey::Fence(id) => crate::canvas::fences::apply_async_fence_result(
                id,
                &item.src,
                &item.style,
                item.hover,
                item.font_epoch,
                item.module_gen,
                item.result,
            ),
        }
    }

    for task in measures {
        let still_active = BRIDGE.with(|cell| {
            let st = cell.borrow();
            st.live
                .as_ref()
                .is_some_and(|w| w.worker_id == task.worker_id)
                && st.coalescer.in_flight(task.req_id).is_some()
        });
        if !still_active {
            continue;
        }
        let pre_epoch = rune::text::font_epoch();
        if settled_epoch(task.expected_font_epoch, pre_epoch).is_none() {
            cancel_stale_job(task.req_id);
            continue;
        }
        let supplied = measure_queries_on_main_thread(task.base_font, &task.queries);
        let post_epoch = rune::text::font_epoch();
        let Some(next_epoch) = settled_epoch(task.expected_font_epoch, post_epoch) else {
            cancel_stale_job(task.req_id);
            continue;
        };
        if next_epoch != task.expected_font_epoch {
            BRIDGE.with(|cell| {
                if let Some((_, job)) = cell.borrow_mut().coalescer.in_flight_mut(task.req_id) {
                    job.font_epoch = next_epoch;
                }
            });
        }
        dispatch_req(task.worker_id, task.req_id, supplied);
    }
}

fn cancel_stale_job(req_id: u32) {
    let old_timer = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        drop(st.coalescer.take_by_req_id(req_id));
        st.req_timers.remove(&req_id)
    });
    drop(old_timer);
    crate::wasm_host::wake_for_result();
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
    let to_send = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.last_guest_good_src.remove(&id);
        st.completed_inbox.retain(|c| c.key != JobKey::Fence(id));
        if let Some(req_id) = st.coalescer.forget(JobKey::Fence(id)) {
            // Keep any active request watchdog timer armed until the Worker finishes or traps.
            st.forgotten_reqs.insert(req_id);
            st.pending_measures.retain(|m| m.req_id != req_id);
        }
        if st.machine.ready_gen().is_none() {
            return None;
        }
        let handle = st.live.as_ref().map(|w| w.handle.clone());
        handle.map(|h| (h, st.alloc_aux_req_id()))
    });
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
            let _ = post_mermaid_worker_request_js(&handle, &frame);
        }
    }
}

fn teardown_worker(mark_hidden: bool) -> usize {
    let (old_live, init_t, req_ts, dropped) = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        let (init_t, req_ts) = st.take_timers();
        let dropped = st.coalescer.clear();
        st.forgotten_reqs.clear();
        st.last_guest_good_src.clear();
        st.pending_measures.clear();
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
            let (old_live, init_t, req_ts, woke) = BRIDGE.with(|cell| {
                let mut st = cell.borrow_mut();
                let (init_t, req_ts) = st.take_timers();
                let offending = match cause {
                    FaultCause::Timeout(id) | FaultCause::Trap(id) => id,
                };
                let culprit = offending.and_then(|id| st.coalescer.take_by_req_id(id));
                let had_other = st.coalescer.clear() > 0;
                st.forgotten_reqs.clear();
                st.last_guest_good_src.clear();
                st.pending_measures.clear();
                let mut woke = had_other;
                if let Some((key, job)) = culprit {
                    let err = match cause {
                        FaultCause::Timeout(_) => MermaidError::LayoutLimitExceeded {
                            diagram: job.diagram_hint.clone(),
                        },
                        FaultCause::Trap(_) => MermaidError::InternalError,
                    };
                    st.push_completed(CompletedJob {
                        key,
                        src: job.src,
                        style: job.style,
                        hover: job.hover,
                        growing: job.growing,
                        font_epoch: job.font_epoch,
                        module_gen: job.module_gen,
                        result: Err(err),
                    });
                    woke = true;
                }
                (st.live.take(), init_t, req_ts, woke)
            });
            drop((init_t, req_ts, old_live));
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
            FaultCause::Trap(None),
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
        apply_effect(eff, FaultCause::Trap(None));
    });

    let on_init_err = Closure::<dyn FnMut()>::new(move || {
        step_machine(
            MermaidWorkerEvent::InitFailed { worker_id },
            FaultCause::Trap(None),
        );
    });

    let on_reply =
        Closure::<dyn FnMut(Uint8Array, bool)>::new(move |frame: Uint8Array, fatal: bool| {
            handle_reply(worker_id, frame, fatal);
        });

    let on_error = Closure::<dyn FnMut()>::new(move || {
        step_machine(
            MermaidWorkerEvent::Faulted { worker_id },
            FaultCause::Trap(None),
        );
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
            FaultCause::Trap(None),
        );
        return;
    }

    let timer = ActiveTimer::arm(INIT_DEADLINE_MS, move || {
        step_machine(
            MermaidWorkerEvent::InitFailed { worker_id },
            FaultCause::Timeout(None),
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
    drop((old_timer, old_live));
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

fn dispatch_req(worker_id: u64, req_id: u32, supplied: Vec<SuppliedMeasure>) {
    let now = now_mermaid_ms_js();
    let info = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        let handle = st
            .live
            .as_ref()
            .filter(|w| w.worker_id == worker_id)?
            .handle
            .clone();
        let (key, job_ref) = st.coalescer.in_flight_mut(req_id)?;
        let deadline = *job_ref
            .deadline_ms
            .get_or_insert_with(|| now + f64::from(REQUEST_DEADLINE_MS));
        let remaining = (deadline - now).ceil() as i32;
        let mut job = job_ref.clone();
        if let JobKey::Fence(fid) = key {
            job.reset_slot = match st.last_guest_good_src.get(&fid) {
                Some(prev) => !extends_lines(prev, &job.src),
                None => true,
            };
            if let Some((_, j)) = st.coalescer.in_flight_mut(req_id) {
                j.reset_slot = job.reset_slot;
            }
        }
        Some((handle, job, remaining))
    });
    let Some((handle, job, remaining_ms)) = info else {
        return;
    };

    if remaining_ms <= 0 {
        finish_job_with_result(
            worker_id,
            req_id,
            Err(MermaidError::LayoutLimitExceeded {
                diagram: job.diagram_hint,
            }),
        );
        return;
    }

    let payload = match build_render_request(&job, supplied.clone()) {
        Some(p) => Some(p),
        None if !supplied.is_empty() => {
            if !send_supplied_chunks(&handle, job.font_epoch, &supplied, || {
                BRIDGE.with(|c| c.borrow_mut().alloc_aux_req_id())
            }) {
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

    let timer = ActiveTimer::arm(remaining_ms.max(1), move || {
        step_machine(
            MermaidWorkerEvent::Faulted { worker_id },
            FaultCause::Timeout(Some(req_id)),
        );
    });

    let armed = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        let still_live = st.live.as_ref().is_some_and(|w| w.worker_id == worker_id)
            && st.coalescer.in_flight(req_id).is_some();
        if still_live {
            (true, st.req_timers.insert(req_id, timer))
        } else {
            (false, Some(timer))
        }
    });
    drop(armed.1);
    if !armed.0 {
        return;
    }

    if !post_mermaid_worker_request_js(&handle, &frame) {
        step_machine(
            MermaidWorkerEvent::Faulted { worker_id },
            FaultCause::Trap(Some(req_id)),
        );
    }
}

fn handle_reply(worker_id: u64, frame: Uint8Array, fatal: bool) {
    let mut bytes = vec![0u8; frame.length() as usize];
    frame.copy_to(&mut bytes);
    let Some((kind, req_id, payload)) = decode_rw01_reply(&bytes, MAX_OUTPUT_BYTES) else {
        step_machine(
            MermaidWorkerEvent::Faulted { worker_id },
            FaultCause::Trap(None),
        );
        return;
    };

    if (req_id & 0x8000_0000) != 0 {
        if fatal
            || (kind == RW01_KIND_REPLY_ERR && payload.first().copied() == Some(WORKER_ERR_TRAPPED))
        {
            step_machine(
                MermaidWorkerEvent::Faulted { worker_id },
                FaultCause::Trap(None),
            );
        }
        return;
    }

    let (is_current, was_forgotten, old_timer) = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        let current = st.live.as_ref().is_some_and(|w| w.worker_id == worker_id);
        let timer = if current {
            st.req_timers.remove(&req_id)
        } else {
            None
        };
        let forgotten = current && st.forgotten_reqs.remove(&req_id);
        (current, forgotten, timer)
    });
    drop(old_timer);
    if !is_current {
        return;
    }

    let trapped = fatal
        || (kind == RW01_KIND_REPLY_ERR && payload.first().copied() == Some(WORKER_ERR_TRAPPED));
    if trapped {
        step_machine(
            MermaidWorkerEvent::Faulted { worker_id },
            FaultCause::Trap((!was_forgotten).then_some(req_id)),
        );
        return;
    }

    if was_forgotten {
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
            let sig = queries_signature(&queries);
            enum NextMeasure {
                Queued,
                NoProgress,
                Missing,
            }
            let next = BRIDGE.with(|cell| {
                let mut st = cell.borrow_mut();
                let Some((_, job)) = st.coalescer.in_flight_mut(req_id) else {
                    return NextMeasure::Missing;
                };
                if job.rounds >= MAX_MEASURE_ROUNDS || job.last_missing_sig == Some(sig) {
                    return NextMeasure::NoProgress;
                }
                job.rounds += 1;
                job.last_missing_sig = Some(sig);
                let base_font = job.style.font;
                let expected_font_epoch = job.font_epoch;
                let Some(new_req_id) = st.coalescer.advance_req_id(req_id) else {
                    return NextMeasure::Missing;
                };
                st.pending_measures.push(PendingMeasureTask {
                    worker_id,
                    req_id: new_req_id,
                    base_font,
                    expected_font_epoch,
                    queries,
                });
                NextMeasure::Queued
            });
            match next {
                NextMeasure::Queued => crate::wasm_host::wake_for_result(),
                NextMeasure::NoProgress => {
                    finish_job_with_result(worker_id, req_id, Err(MermaidError::InternalError));
                }
                NextMeasure::Missing => {}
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
        _ => finish_job_with_result(worker_id, req_id, Err(MermaidError::InternalError)),
    }
}

fn finish_job_with_result(worker_id: u64, req_id: u32, result: Result<Scene, MermaidError>) {
    let completed = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.live.as_ref().is_none_or(|w| w.worker_id != worker_id) {
            return None;
        }
        let timer = st.req_timers.remove(&req_id);
        let out = st.coalescer.complete(req_id)?;
        if let JobKey::Fence(fid) = out.key {
            match &result {
                Ok(_) => {
                    st.last_guest_good_src.insert(fid, out.finished.src.clone());
                }
                Err(err) if !err.recoverable() || out.finished.reset_slot => {
                    st.last_guest_good_src.remove(&fid);
                }
                Err(_) => {}
            }
        }
        st.push_completed(CompletedJob {
            key: out.key,
            src: out.finished.src,
            style: out.finished.style,
            hover: out.finished.hover,
            growing: out.finished.growing,
            font_epoch: out.finished.font_epoch,
            module_gen: out.finished.module_gen,
            result,
        });
        Some((timer, out.next_dispatch))
    });
    let Some((old_timer, next_dispatch)) = completed else {
        return;
    };
    drop(old_timer);
    if let Some(next_req_id) = next_dispatch {
        dispatch_req(worker_id, next_req_id, Vec::new());
    }
    crate::wasm_host::wake_for_result();
}
