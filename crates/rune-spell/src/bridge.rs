//! Off-thread browser Web Worker client for zero-import `spell.wasm` using the `RW01`
//! transferable `ArrayBuffer` framing protocol.
//!
//! Runs Hunspell dictionary parsing (`load_dict`), batched word checking with inline suggestions
//! (`check_words`), on-demand suggestions (`suggest`), learned-word updates (`add_word`), and slot
//! frees (`free_dict`) inside a dedicated, terminable `Worker`. Routes browser `pagehide`
//! synchronously through [`SpellWorkerMachine`] so BFCache `pageshow` restores cleanly. When
//! `Worker`/`Blob` is unavailable or initialization fails, transitions to `Fallback` so `web.rs`
//! executes safely on the main-thread `wasm_host` instance.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::VecDeque;

use js_sys::{Uint8Array, WebAssembly};
use rune_core::fx::FxHashMap;
use wasm_bindgen::{JsCast, JsValue, closure::Closure, prelude::wasm_bindgen};

use crate::wasm_state::{
    CheckWordsReply, ERR_REJECTED, ERR_TRAPPED, SpellWorkerEffect, SpellWorkerEvent,
    SpellWorkerMachine, WIRE_KIND_REPLY_ERR, WIRE_KIND_REPLY_OK, decode_check_words_reply,
    decode_load_dict_reply, decode_rw01_reply, encode_add_word_payload, encode_check_words_payload,
    encode_free_dict_payload, encode_load_dict_payload, encode_rw01_request, encode_suggest_payload,
};
use crate::wire::{MAX_WIRE_BYTES, decode_suggestions};

use super::{DictHandle, GuestError, next_instance_gen};

const INIT_DEADLINE_MS: i32 = 5_000;
const LOAD_DICT_DEADLINE_MS: i32 = 10_000;
const OP_DEADLINE_MS: i32 = 2_000;
const MAX_QUEUED_REQUESTS: usize = 128;
const MAX_REPLY_PAYLOAD_BYTES: usize = 96 * 1024;

#[wasm_bindgen(module = "/src/web.js")]
extern "C" {
    #[wasm_bindgen(js_name = registerSpellPageHide)]
    fn register_spell_page_hide_js(on_page_hide: &js_sys::Function);

    #[wasm_bindgen(js_name = supportsSpellWorker)]
    fn supports_spell_worker_js() -> bool;

    #[wasm_bindgen(js_name = spawnSpellWorker)]
    fn spawn_spell_worker_js(
        module: &WebAssembly::Module,
        on_ready: &js_sys::Function,
        on_init_err: &js_sys::Function,
        on_reply: &js_sys::Function,
        on_error: &js_sys::Function,
    ) -> JsValue;

    #[wasm_bindgen(js_name = postSpellWorkerRequest)]
    fn post_spell_worker_request_js(handle: &JsValue, frame: &[u8]) -> bool;

    #[wasm_bindgen(js_name = terminateSpellWorker)]
    fn terminate_spell_worker_js(handle: &JsValue);

    #[wasm_bindgen(js_name = scheduleSpellTimer)]
    fn schedule_spell_timer_js(ms: i32, callback: &js_sys::Function) -> i32;

    #[wasm_bindgen(js_name = cancelSpellTimer)]
    fn cancel_spell_timer_js(id: i32);
}

type Completion = Box<dyn FnOnce(Result<Vec<u8>, GuestError>)>;

/// Defers dropping retired `wasm_bindgen::Closure` objects onto the next microtask so callbacks
/// that synchronously dispose or replace their owner never free their own active JS->Wasm frame.
fn defer_drop<T: 'static>(value: T) {
    rune_core::web_promise::spawn_local(async move {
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
        let id = schedule_spell_timer_js(ms, cb.as_ref().unchecked_ref());
        Self { id, cb: Some(cb) }
    }
}

impl Drop for ActiveTimer {
    fn drop(&mut self) {
        cancel_spell_timer_js(self.id);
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
        terminate_spell_worker_js(&self.handle);
        if let Some(closures) = self.closures.take() {
            defer_drop(closures);
        }
    }
}

struct QueuedReq {
    payload: Vec<u8>,
    deadline_ms: i32,
    on_done: Completion,
}

struct InFlightReq {
    _timer: ActiveTimer,
    on_done: Completion,
}

#[derive(Default)]
struct BridgeState {
    machine: SpellWorkerMachine,
    module: Option<WebAssembly::Module>,
    live: Option<LiveWorker>,
    init_timer: Option<ActiveTimer>,
    page_hide_cb: Option<Closure<dyn FnMut()>>,
    next_req_id: u32,
    queued: VecDeque<QueuedReq>,
    in_flight: FxHashMap<u32, InFlightReq>,
}

impl BridgeState {
    fn alloc_req_id(&mut self) -> u32 {
        self.next_req_id = self.next_req_id.wrapping_add(1);
        if self.next_req_id == 0 {
            self.next_req_id = 1;
        }
        self.next_req_id
    }

    fn drain_all_completions(&mut self) -> Vec<Completion> {
        let mut out = Vec::with_capacity(self.queued.len() + self.in_flight.len());
        while let Some(q) = self.queued.pop_front() {
            out.push(q.on_done);
        }
        for (_, req) in self.in_flight.drain() {
            out.push(req.on_done);
        }
        out
    }
}

rune_core::tls::thread_local! {
    static BRIDGE: RefCell<BridgeState> = RefCell::new(BridgeState::default());
}

fn ensure_page_hide_registered() {
    let cb_ref = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.page_hide_cb.is_some() {
            return None;
        }
        let cb = Closure::<dyn FnMut()>::new(|| {
            on_page_hide();
        });
        let func: js_sys::Function = cb.as_ref().unchecked_ref::<js_sys::Function>().clone();
        st.page_hide_cb = Some(cb);
        Some(func)
    });
    if let Some(func) = cb_ref {
        register_spell_page_hide_js(&func);
    }
}

fn on_page_hide() {
    let effect = BRIDGE.with(|cell| cell.borrow_mut().machine.step(SpellWorkerEvent::PageHide));
    apply_effect(effect);
}

pub(crate) fn is_worker_active() -> bool {
    BRIDGE.with(|cell| cell.borrow().machine.is_worker_active())
}

pub(crate) fn is_fallback() -> bool {
    BRIDGE.with(|cell| cell.borrow().machine.is_fallback())
}

pub(crate) fn can_use_worker() -> bool {
    BRIDGE.with(|cell| {
        let st = cell.borrow();
        !st.machine.is_fallback() && !st.machine.is_disposed() && st.module.is_some()
    })
}

/// Registers the compiled `spell.wasm` module and starts the off-thread Web Worker if supported,
/// or enters `SpellWorkerState::Fallback` when `Worker`/`Blob` is unavailable.
pub(crate) fn start_with_module(module: WebAssembly::Module) {
    ensure_page_hide_registered();
    let supports = supports_spell_worker_js();
    let effect = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.module = Some(module);
        st.machine.step(SpellWorkerEvent::Start { supports_worker: supports })
    });
    apply_effect(effect);
}

fn ensure_started() {
    let supports = supports_spell_worker_js();
    let effect = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.module.is_none() {
            return None;
        }
        st.machine.step(SpellWorkerEvent::Start { supports_worker: supports })
    });
    apply_effect(effect);
}

/// Deterministically terminates any running Web Worker, cancels all timers, and rejects every
/// queued or in-flight request with [`GuestError::Unavailable`].
pub(crate) fn dispose() {
    let effect = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.module = None;
        st.machine.step(SpellWorkerEvent::Dispose)
    });
    apply_effect(effect);
}

/// Terminates any running Web Worker and returns the machine to `Idle` for a new `spell.wasm` URL.
pub(crate) fn reset() {
    let effect = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.module = None;
        st.machine.step(SpellWorkerEvent::Reset)
    });
    apply_effect(effect);
}

fn fail_completions(completions: Vec<Completion>, err: GuestError) {
    for cb in completions {
        cb(Err(err));
    }
}

fn take_live_and_pending() -> (Option<LiveWorker>, Option<ActiveTimer>, Vec<Completion>) {
    BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        (st.live.take(), st.init_timer.take(), st.drain_all_completions())
    })
}

fn apply_effect(effect: Option<SpellWorkerEffect>) {
    match effect {
        None => {}
        Some(SpellWorkerEffect::SpawnWorker { worker_id }) => spawn_worker(worker_id),
        Some(SpellWorkerEffect::FlushQueued { .. }) => flush_queued(),
        Some(SpellWorkerEffect::TerminateAndFallback { .. }) => {
            let (old_live, old_timer, pending) = take_live_and_pending();
            drop(old_timer);
            drop(old_live);
            fail_completions(pending, GuestError::Unavailable);
        }
        Some(SpellWorkerEffect::TerminateAndTrap { instance_gen, .. }) => {
            let (old_live, old_timer, pending) = take_live_and_pending();
            drop(old_timer);
            drop(old_live);
            fail_completions(pending, GuestError::Trapped(instance_gen));
            crate::web::on_worker_trapped(instance_gen);
        }
        Some(SpellWorkerEffect::TerminateForPageHide { .. }) => {
            let (old_live, old_timer, pending) = take_live_and_pending();
            drop(old_timer);
            drop(old_live);
            fail_completions(pending, GuestError::Unavailable);
            crate::web::on_worker_page_hide();
        }
        Some(SpellWorkerEffect::TerminateAndDispose { .. }) => {
            let (old_live, old_timer, pending) = take_live_and_pending();
            drop(old_timer);
            drop(old_live);
            fail_completions(pending, GuestError::Unavailable);
        }
        Some(SpellWorkerEffect::RejectPendingUnavailable) => {
            let (old_timer, pending) = BRIDGE.with(|cell| {
                let mut st = cell.borrow_mut();
                (st.init_timer.take(), st.drain_all_completions())
            });
            drop(old_timer);
            fail_completions(pending, GuestError::Unavailable);
        }
    }
}

fn spawn_worker(worker_id: u64) {
    let Some(module) = BRIDGE.with(|cell| cell.borrow().module.clone()) else {
        let eff = BRIDGE.with(|cell| cell.borrow_mut().machine.step(SpellWorkerEvent::InitFailed { worker_id }));
        apply_effect(eff);
        return;
    };

    let on_ready = Closure::<dyn FnMut()>::new(move || {
        let gen_id = next_instance_gen();
        let (old_timer, eff) = BRIDGE.with(|cell| {
            let mut st = cell.borrow_mut();
            let timer = st.init_timer.take();
            let eff = st.machine.step(SpellWorkerEvent::Ready { worker_id, instance_gen: gen_id });
            (timer, eff)
        });
        drop(old_timer);
        apply_effect(eff);
    });

    let on_init_err = Closure::<dyn FnMut()>::new(move || {
        let eff = BRIDGE.with(|cell| cell.borrow_mut().machine.step(SpellWorkerEvent::InitFailed { worker_id }));
        apply_effect(eff);
    });

    let on_reply = Closure::<dyn FnMut(Uint8Array, bool)>::new(move |frame: Uint8Array, fatal: bool| {
        handle_reply(worker_id, frame, fatal);
    });

    let on_error = Closure::<dyn FnMut()>::new(move || {
        let eff = BRIDGE.with(|cell| cell.borrow_mut().machine.step(SpellWorkerEvent::Faulted { worker_id }));
        apply_effect(eff);
    });

    let handle = spawn_spell_worker_js(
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
        let eff = BRIDGE.with(|cell| cell.borrow_mut().machine.step(SpellWorkerEvent::InitFailed { worker_id }));
        apply_effect(eff);
        return;
    }

    let timer = ActiveTimer::arm(INIT_DEADLINE_MS, move || {
        let eff = BRIDGE.with(|cell| cell.borrow_mut().machine.step(SpellWorkerEvent::InitFailed { worker_id }));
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
        if matches!(st.machine.state(), crate::wasm_state::SpellWorkerState::Starting { worker_id: cur } if cur == worker_id) {
            (st.live.replace(live), st.init_timer.replace(timer))
        } else {
            (Some(live), Some(timer))
        }
    });
    drop(old_timer);
    drop(old_live);
}

fn handle_reply(worker_id: u64, frame: Uint8Array, fatal: bool) {
    let mut bytes = vec![0u8; frame.length() as usize];
    frame.copy_to(&mut bytes);
    let Some((kind, req_id, payload)) = decode_rw01_reply(&bytes, MAX_REPLY_PAYLOAD_BYTES) else {
        let eff = BRIDGE.with(|cell| cell.borrow_mut().machine.step(SpellWorkerEvent::Faulted { worker_id }));
        apply_effect(eff);
        return;
    };

    let (req, ready_gen, is_current) = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        let current = st.live.as_ref().is_some_and(|w| w.worker_id == worker_id);
        if !current {
            return (None, None, false);
        }
        (st.in_flight.remove(&req_id), st.machine.ready_gen(), true)
    });
    if !is_current {
        return;
    }

    let trapped = fatal || (kind == WIRE_KIND_REPLY_ERR && payload.first().copied() == Some(ERR_TRAPPED));
    if trapped {
        if let Some(in_flight) = req {
            let gen_id = ready_gen.unwrap_or(0);
            drop(in_flight._timer);
            (in_flight.on_done)(Err(GuestError::Trapped(gen_id)));
        }
        let eff = BRIDGE.with(|cell| cell.borrow_mut().machine.step(SpellWorkerEvent::Faulted { worker_id }));
        apply_effect(eff);
        return;
    }

    let Some(in_flight) = req else {
        return;
    };
    drop(in_flight._timer);
    match kind {
        WIRE_KIND_REPLY_OK => (in_flight.on_done)(Ok(payload.to_vec())),
        WIRE_KIND_REPLY_ERR => {
            let err = match payload.first().copied() {
                Some(ERR_REJECTED) => GuestError::Rejected,
                _ => GuestError::Unavailable,
            };
            (in_flight.on_done)(Err(err));
        }
        _ => (in_flight.on_done)(Err(GuestError::Unavailable)),
    }
}

fn flush_queued() {
    loop {
        let next = BRIDGE.with(|cell| {
            let mut st = cell.borrow_mut();
            let live_id = st.live.as_ref()?.worker_id;
            if st.machine.ready_gen().is_none() {
                return None;
            }
            let req = st.queued.pop_front()?;
            Some((live_id, req))
        });
        let Some((worker_id, req)) = next else {
            break;
        };
        send_live(worker_id, req.payload, req.deadline_ms, req.on_done);
    }
}

fn send_live(worker_id: u64, payload: Vec<u8>, deadline_ms: i32, on_done: Completion) {
    let (req_id, frame, handle) = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        let Some(live) = st.live.as_ref().filter(|w| w.worker_id == worker_id) else {
            return (0, None, JsValue::NULL);
        };
        let handle = live.handle.clone();
        let req_id = st.alloc_req_id();
        let frame = encode_rw01_request(req_id, &payload);
        (req_id, frame, handle)
    });

    let Some(frame) = frame else {
        on_done(Err(GuestError::Rejected));
        return;
    };

    let timer = ActiveTimer::arm(deadline_ms, move || {
        let eff = BRIDGE.with(|cell| cell.borrow_mut().machine.step(SpellWorkerEvent::Faulted { worker_id }));
        apply_effect(eff);
    });

    let rejected = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.live.as_ref().is_some_and(|w| w.worker_id == worker_id) {
            st.in_flight.insert(req_id, InFlightReq { _timer: timer, on_done });
            None
        } else {
            drop(timer);
            Some(on_done)
        }
    });
    if let Some(cb) = rejected {
        cb(Err(GuestError::Unavailable));
        return;
    }

    if !post_spell_worker_request_js(&handle, &frame) {
        let eff = BRIDGE.with(|cell| cell.borrow_mut().machine.step(SpellWorkerEvent::Faulted { worker_id }));
        apply_effect(eff);
    }
}

fn submit_raw(payload: Vec<u8>, deadline_ms: i32, on_done: Completion) {
    ensure_started();
    enum Dispatch {
        Live(u64),
        Queued,
        Reject(GuestError),
    }
    let mut cb_slot = Some(on_done);
    let mut payload_slot = Some(payload);
    let mode = BRIDGE.with(|cell| {
        let mut st = cell.borrow_mut();
        if let Some(live) = st.live.as_ref()
            && st.machine.ready_gen().is_some()
        {
            return Dispatch::Live(live.worker_id);
        }
        if st.machine.is_worker_active() {
            if st.queued.len() >= MAX_QUEUED_REQUESTS {
                return Dispatch::Reject(GuestError::Rejected);
            }
            if let (Some(payload), Some(on_done)) = (payload_slot.take(), cb_slot.take()) {
                st.queued.push_back(QueuedReq { payload, deadline_ms, on_done });
            }
            return Dispatch::Queued;
        }
        Dispatch::Reject(GuestError::Unavailable)
    });
    match mode {
        Dispatch::Live(worker_id) => {
            if let (Some(payload), Some(on_done)) = (payload_slot, cb_slot) {
                send_live(worker_id, payload, deadline_ms, on_done);
            }
        }
        Dispatch::Queued => {}
        Dispatch::Reject(err) => {
            if let Some(on_done) = cb_slot {
                on_done(Err(err));
            }
        }
    }
}

fn filter_ready_dict_ids(handles: &[DictHandle]) -> Option<Vec<i32>> {
    let gen_id = BRIDGE.with(|cell| cell.borrow().machine.ready_gen())?;
    let ids: Vec<i32> = handles
        .iter()
        .filter(|h| h.instance_gen == gen_id)
        .map(|h| h.dict_id)
        .collect();
    (!ids.is_empty()).then_some(ids)
}

pub(crate) fn encode_load_dict(aff: &str, dic: &str, learned: &[String]) -> Option<Vec<u8>> {
    encode_load_dict_payload(aff, dic, learned)
}

pub(crate) fn load_dict_encoded(
    payload: Vec<u8>,
    on_done: impl FnOnce(Result<DictHandle, GuestError>) + 'static,
) {
    submit_raw(
        payload,
        LOAD_DICT_DEADLINE_MS,
        Box::new(move |res| match res {
            Ok(bytes) => {
                let gen_id = BRIDGE.with(|cell| cell.borrow().machine.ready_gen());
                match (gen_id, decode_load_dict_reply(&bytes)) {
                    (Some(instance_gen), Some(dict_id)) => on_done(Ok(DictHandle { instance_gen, dict_id })),
                    _ => on_done(Err(GuestError::Rejected)),
                }
            }
            Err(err) => on_done(Err(err)),
        }),
    );
}

pub(crate) fn free_dict(handle: DictHandle) {
    let current = BRIDGE.with(|cell| cell.borrow().machine.ready_gen() == Some(handle.instance_gen));
    if !current {
        return;
    }
    submit_raw(encode_free_dict_payload(handle.dict_id), OP_DEADLINE_MS, Box::new(|_| {}));
}

pub(crate) fn check_words(
    handles: &[DictHandle],
    words: &[String],
    max_per_dict_suggest: u32,
    on_done: impl FnOnce(Result<CheckWordsReply, GuestError>) + 'static,
) {
    let Some(dict_ids) = filter_ready_dict_ids(handles) else {
        on_done(Err(GuestError::Unavailable));
        return;
    };
    let expected = words.len();
    let Some(payload) = encode_check_words_payload(&dict_ids, words, max_per_dict_suggest) else {
        on_done(Err(GuestError::Rejected));
        return;
    };
    submit_raw(
        payload,
        OP_DEADLINE_MS,
        Box::new(move |res| match res {
            Ok(bytes) => match decode_check_words_reply(&bytes, expected) {
                Some(reply) => on_done(Ok(reply)),
                None => on_done(Err(GuestError::Rejected)),
            },
            Err(err) => on_done(Err(err)),
        }),
    );
}

pub(crate) fn suggest(
    handles: &[DictHandle],
    word: &str,
    max_per_dict: u32,
    on_done: impl FnOnce(Result<Vec<String>, GuestError>) + 'static,
) {
    let Some(dict_ids) = filter_ready_dict_ids(handles) else {
        on_done(Err(GuestError::Unavailable));
        return;
    };
    let Some(payload) = encode_suggest_payload(&dict_ids, max_per_dict, word) else {
        on_done(Err(GuestError::Rejected));
        return;
    };
    submit_raw(
        payload,
        OP_DEADLINE_MS,
        Box::new(move |res| match res {
            Ok(bytes) => {
                if bytes.is_empty() {
                    on_done(Ok(Vec::new()));
                } else if bytes.len() > MAX_WIRE_BYTES {
                    on_done(Err(GuestError::Rejected));
                } else {
                    match decode_suggestions(&bytes) {
                        Ok(items) => on_done(Ok(items)),
                        Err(_) => on_done(Err(GuestError::Rejected)),
                    }
                }
            }
            Err(err) => on_done(Err(err)),
        }),
    );
}

pub(crate) fn add_word(handles: &[DictHandle], word: &str) {
    let Some(dict_ids) = filter_ready_dict_ids(handles) else {
        return;
    };
    let Some(payload) = encode_add_word_payload(&dict_ids, word) else {
        return;
    };
    submit_raw(payload, OP_DEADLINE_MS, Box::new(|_| {}));
}

pub(crate) fn suggest_fallback(handles: &[DictHandle], word: &str, per_dict_limit: u32) -> Result<Vec<String>, u64> {
    let mut out = Vec::new();
    for &handle in handles {
        match super::suggest(handle, word, per_dict_limit) {
            Ok(found) => {
                for s in found {
                    if !out.contains(&s) {
                        out.push(s);
                    }
                }
            }
            Err(GuestError::Trapped(gen_id)) => return Err(gen_id),
            Err(GuestError::Rejected | GuestError::Unavailable) => {}
        }
    }
    Ok(out)
}

pub(crate) fn load_dict_fallback(
    aff: &str,
    dic: &str,
    learned: &[String],
) -> Result<DictHandle, GuestError> {
    let handle = super::load_dict(aff, dic)?;
    for word in learned {
        if let Err(GuestError::Trapped(gen_id)) = super::add_word(handle, word) {
            return Err(GuestError::Trapped(gen_id));
        }
    }
    Ok(handle)
}

pub(crate) fn read_stamped_spell_url() -> Option<String> {
    let window = web_sys::window()?;
    let map = js_sys::Reflect::get(&window, &JsValue::from_str("__runeAssetUrls")).ok()?;
    if !map.is_object() {
        return None;
    }
    js_sys::Reflect::get(&map, &JsValue::from_str("spell.wasm"))
        .ok()
        .and_then(|v| v.as_string())
}

pub(crate) fn browser_preferred_languages() -> Vec<String> {
    let navigator = js_sys::Reflect::get(&js_sys::global(), &"navigator".into()).ok();
    let languages = navigator.and_then(|n| js_sys::Reflect::get(&n, &"languages".into()).ok());
    languages
        .filter(js_sys::Array::is_array)
        .map(|l| js_sys::Array::from(&l).iter().filter_map(|v| v.as_string()).collect())
        .unwrap_or_default()
}

#[cold]
#[inline(never)]
pub(crate) fn warn_dict_failed(tag: &str, error: Option<&dyn std::fmt::Display>) {
    let message = match error {
        Some(e) => format!("rune: the {tag} dictionary didn't parse: {e}"),
        None => format!("rune: the {tag} dictionary didn't load"),
    };
    web_sys::console::warn_1(&message.into());
}