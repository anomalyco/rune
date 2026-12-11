//! `wasm32-unknown-unknown` browser WebAssembly sandbox using a lazy, terminable Web Worker and
//! lazy network fetching of `ratex-math.wasm.deflate` and `katex-fonts.pack.deflate`.
//!
//! - Zero `wasmi` linked and zero math asset bytes embedded in `app_bg.wasm`: the deflated
//!   `ratex-math.wasm` module and KaTeX font pack are fetched lazily on the first math render
//!   from `<base_url>ratex-math.wasm.deflate` and `<base_url>katex-fonts.pack.deflate` (default
//!   `"math/"`, configurable via [`super::set_web_math_base_url`]) via [`super::web_assets`].
//! - Uses the browser's own `WebAssembly.instantiate` inside a dedicated `Worker` created from an
//!   inline `Blob` URL once both assets are ready, falling back cleanly to plain-text math
//!   rendering if offline, 404, timed out, or corrupt.
//! - Hard host limits: 16 KiB input cap, 250 ms `setTimeout` watchdog that calls
//!   `worker.terminate()` on hangs or stalls, a 5 s deadline for the worker to come up,
//!   `onerror` recovery with restarts that back off when crashes repeat, and full host `RM01`
//!   wire validation + `skrifa`/`tiny-skia` rasterisation with `<= 4096 × 4096` WebGL2 texture
//!   caps.
//! - The lifecycles are [`super::web_assets`] and [`super::worker_machine`]; this file carries
//!   their effects out.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;

use js_sys::{Array, ArrayBuffer, Object, Reflect, Uint8Array};
use rune::Color;
use rune::machine::Attempt;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{
    AbortController, Blob, BlobPropertyBag, ErrorEvent, Headers, MessageEvent, RequestInit, Response, Url, Worker,
};

use super::cache::MATH_GAUGE;
use super::raster;
use super::web_assets::{
    ASSET_FETCH_TIMEOUT_MS, AssetEffect, AssetEvent, AssetMachine, BundleStatus, MAX_ASSET_FETCH_BYTES, MathAsset,
    normalize_base_url,
};
use super::wire::{self, MAX_WIRE_BYTES};
use super::worker_machine::{Effect, Event, MAX_QUEUED, Machine};
use super::{MathKey, fail_waiting, finish_job, notify_clients, pump_waiting};

pub(super) const MAX_INPUT_BYTES: usize = 16 * 1024;
const MAX_WASM_INFLATE_BYTES: usize = 4 * 1024 * 1024;

const WORKER_JS: &str = r#"
let inst = null;
self.onmessage = async (ev) => {
  const msg = ev.data;
  if (msg.kind === 'init') {
    try {
      const { instance } = await WebAssembly.instantiate(msg.wasm, {});
      inst = instance;
      self.postMessage({ kind: 'ready' });
    } catch (_) {
      self.postMessage({ kind: 'init_err' });
    }
    return;
  }
  if (msg.kind === 'eval') {
    if (!inst) { self.postMessage({ kind: 'res', id: msg.id, bytes: null }); return; }
    try {
      const { alloc_input, render_tex, out_ptr, memory } = inst.exports;
      const input = new Uint8Array(msg.tex);
      const ptr = alloc_input(input.length) >>> 0;
      if (!ptr) { self.postMessage({ kind: 'res', id: msg.id, bytes: null }); return; }
      new Uint8Array(memory.buffer, ptr, input.length).set(input);
      const len = render_tex(input.length) >>> 0;
      if (!len || len > 1048576) { self.postMessage({ kind: 'res', id: msg.id, bytes: null }); return; }
      const op = out_ptr() >>> 0;
      const copy = new Uint8Array(memory.buffer, op, len).slice();
      self.postMessage({ kind: 'res', id: msg.id, bytes: copy.buffer }, [copy.buffer]);
    } catch (_) {
      inst = null;
      self.postMessage({ kind: 'res', id: msg.id, bytes: null });
    }
  }
};
"#;

#[derive(Clone)]
struct Job {
    key: MathKey,
    em_pt: f32,
    ink: Color,
    scale: f32,
}

/// A started worker and the handlers it calls.
struct Live {
    id: Attempt,
    worker: Worker,
    blob_url: String,
    _on_msg: Closure<dyn FnMut(MessageEvent)>,
    _on_err: Closure<dyn FnMut(ErrorEvent)>,
}

struct WebSandbox {
    assets: AssetMachine,
    awaiting_assets: VecDeque<Job>,
    assets_lease: procwatch::Lease,
    machine: Machine<Job>,
    live: Option<Live>,
}

impl Default for WebSandbox {
    fn default() -> Self {
        Self {
            assets: AssetMachine::default(),
            awaiting_assets: VecDeque::new(),
            assets_lease: procwatch::Lease::empty(&MATH_GAUGE),
            machine: Machine::default(),
            live: None,
        }
    }
}

thread_local! {
    // Process-level wasm32 single-threaded Web Worker client singleton for math rendering.
    static SANDBOX: Rc<RefCell<WebSandbox>> = Rc::new(RefCell::new(WebSandbox::default()));
}

fn now() -> f64 {
    js_sys::Date::now()
}

/// Attaches one-shot resolve/reject callbacks to `promise` without leaking closures: whichever
/// handler fires first drops both closures (safe in `wasm-bindgen`, which refcounts active
/// invocations until the JS trampoline returns).
fn settle_promise(promise: &js_sys::Promise, on_ok: impl FnOnce(JsValue) + 'static, on_err: impl FnOnce() + 'static) {
    type Pair = (Closure<dyn FnMut(JsValue)>, Closure<dyn FnMut(JsValue)>);
    let slot: Rc<RefCell<Option<Pair>>> = Rc::new(RefCell::new(None));
    let slot_ok = Rc::clone(&slot);
    let mut on_ok = Some(on_ok);
    let resolve = Closure::<dyn FnMut(JsValue)>::new(move |val: JsValue| {
        let held = slot_ok.borrow_mut().take();
        if let Some(f) = on_ok.take() {
            f(val);
        }
        drop(held);
    });
    let slot_err = Rc::clone(&slot);
    let mut on_err = Some(on_err);
    let reject = Closure::<dyn FnMut(JsValue)>::new(move |_err: JsValue| {
        let held = slot_err.borrow_mut().take();
        if let Some(f) = on_err.take() {
            f();
        }
        drop(held);
    });
    drop(promise.then2(&resolve, &reject));
    *slot.borrow_mut() = Some((resolve, reject));
}

fn is_html_content_type(headers: &Headers) -> bool {
    let Ok(Some(raw)) = headers.get("content-type") else {
        return false;
    };
    let mime = raw.split_once(';').map_or(raw.as_str(), |(head, _)| head).trim();
    mime.eq_ignore_ascii_case("text/html") || mime.eq_ignore_ascii_case("application/xhtml+xml")
}

fn exceeds_declared_content_length(headers: &Headers, cap: usize) -> bool {
    let Ok(Some(raw)) = headers.get("content-length") else {
        return false;
    };
    raw.split(',').filter_map(|part| part.trim().parse::<u64>().ok()).any(|len| len > cap as u64)
}

struct FetchGuard {
    controller: Option<AbortController>,
    timeout_handle: Option<i32>,
    _timeout_cb: Option<Closure<dyn FnMut()>>,
}

impl FetchGuard {
    fn arm(
        controller: Option<AbortController>,
        cell: Rc<RefCell<WebSandbox>>,
        asset: MathAsset,
        attempt: Attempt,
    ) -> Self {
        let Some(win) = web_sys::window() else {
            return Self { controller, timeout_handle: None, _timeout_cb: None };
        };
        let abort_ctrl = controller.clone();
        let cb = Closure::<dyn FnMut()>::new(move || {
            if let Some(ctrl) = abort_ctrl.as_ref() {
                ctrl.abort();
            }
            drive_assets(&cell, AssetEvent::Fetched { asset, attempt, bytes: None });
        });
        let handle = win
            .set_timeout_with_callback_and_timeout_and_arguments_0(cb.as_ref().unchecked_ref(), ASSET_FETCH_TIMEOUT_MS)
            .ok();
        Self { controller, timeout_handle: handle, _timeout_cb: Some(cb) }
    }

    fn cancel(&mut self) {
        if let Some(handle) = self.timeout_handle.take()
            && let Some(win) = web_sys::window()
        {
            win.clear_timeout_with_handle(handle);
        }
        self._timeout_cb = None;
    }

    fn abort(&mut self) {
        if let Some(ctrl) = self.controller.take() {
            ctrl.abort();
        }
        self.cancel();
    }
}

impl Drop for FetchGuard {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn abort_guard(guard: &Rc<RefCell<Option<FetchGuard>>>) {
    if let Some(mut g) = guard.borrow_mut().take() {
        g.abort();
    }
}

fn start_fetch(cell: &Rc<RefCell<WebSandbox>>, asset: MathAsset, attempt: Attempt, url: &str) -> bool {
    let Some(win) = web_sys::window() else {
        return false;
    };
    let controller = AbortController::new().ok();
    let fetch_promise = match controller.as_ref() {
        Some(ctrl) => {
            let init = RequestInit::new();
            init.set_signal(Some(&ctrl.signal()));
            win.fetch_with_str_and_init(url, &init)
        }
        None => win.fetch_with_str(url),
    };
    let guard = Rc::new(RefCell::new(Some(FetchGuard::arm(controller, Rc::clone(cell), asset, attempt))));

    let cell_ok = Rc::clone(cell);
    let guard_ok = Rc::clone(&guard);
    let cell_err = Rc::clone(cell);

    settle_promise(
        &fetch_promise,
        move |val| {
            let Ok(resp) = val.dyn_into::<Response>() else {
                abort_guard(&guard_ok);
                drive_assets(&cell_ok, AssetEvent::Fetched { asset, attempt, bytes: None });
                return;
            };
            let headers = resp.headers();
            if !resp.ok()
                || is_html_content_type(&headers)
                || exceeds_declared_content_length(&headers, MAX_ASSET_FETCH_BYTES)
            {
                abort_guard(&guard_ok);
                drive_assets(&cell_ok, AssetEvent::Fetched { asset, attempt, bytes: None });
                return;
            }
            let Ok(buf_promise) = resp.array_buffer() else {
                abort_guard(&guard_ok);
                drive_assets(&cell_ok, AssetEvent::Fetched { asset, attempt, bytes: None });
                return;
            };
            let cell_buf_ok = Rc::clone(&cell_ok);
            let guard_buf_ok = Rc::clone(&guard_ok);
            settle_promise(
                &buf_promise,
                move |buf_val| {
                    drop(guard_buf_ok.borrow_mut().take());
                    let bytes = buf_val
                        .dyn_into::<ArrayBuffer>()
                        .ok()
                        .filter(|ab| (ab.byte_length() as usize) <= MAX_ASSET_FETCH_BYTES)
                        .map(|ab| Arc::<[u8]>::from(Uint8Array::new(&ab).to_vec()));
                    drive_assets(&cell_buf_ok, AssetEvent::Fetched { asset, attempt, bytes });
                },
                move || {
                    abort_guard(&guard_ok);
                    drive_assets(&cell_ok, AssetEvent::Fetched { asset, attempt, bytes: None });
                },
            );
        },
        move || {
            abort_guard(&guard);
            drive_assets(&cell_err, AssetEvent::Fetched { asset, attempt, bytes: None });
        },
    );
    true
}

/// Steps the lazy-fetch asset machine with `first` and executes its effects without holding any
/// `RefCell` borrow across wakes or callbacks.
fn drive_assets(cell: &Rc<RefCell<WebSandbox>>, first: AssetEvent) {
    let mut events = VecDeque::from([first]);
    while let Some(event) = events.pop_front() {
        let effects = {
            let mut st = cell.borrow_mut();
            let effects = st.assets.step(event);
            let loaded = st.assets.loaded_bytes();
            st.assets_lease.set(loaded);
            effects
        };
        for effect in effects {
            match effect {
                AssetEffect::Fetch { asset, attempt, url } => {
                    if !start_fetch(cell, asset, attempt, &url) {
                        events.push_back(AssetEvent::Fetched { asset, attempt, bytes: None });
                    }
                }
                AssetEffect::AssetsReady => {
                    let pending: Vec<Job> = cell.borrow_mut().awaiting_assets.drain(..).collect();
                    if pending.is_empty() {
                        notify_clients();
                    } else {
                        for job in pending {
                            if cell.borrow().assets.is_failed() {
                                finish_job(job.key, None);
                            } else {
                                drive(cell, Event::Enqueue { job, now: now() });
                            }
                        }
                        if !cell.borrow().assets.is_failed() {
                            pump_waiting();
                        }
                    }
                }
                AssetEffect::AssetsFailed => {
                    let pending: Vec<Job> = cell.borrow_mut().awaiting_assets.drain(..).collect();
                    for job in pending {
                        finish_job(job.key, None);
                    }
                    fail_waiting();
                }
            }
        }
    }
}

/// Steps the worker machine with `first` and carries out its effects, feeding back the failures
/// they report, with no borrow held while a render finishes.
fn drive(cell: &Rc<RefCell<WebSandbox>>, first: Event<Job>) {
    let mut events = VecDeque::from([first]);
    while let Some(event) = events.pop_front() {
        let effects = cell.borrow_mut().machine.step(event);
        for effect in effects {
            match effect {
                Effect::Spawn { worker } => match spawn(cell, worker) {
                    SpawnResult::Started => {}
                    SpawnResult::Failed => {
                        events.push_back(Event::SpawnFailed { worker, now: now() });
                    }
                    SpawnResult::CorruptWasm => {
                        drive_assets(cell, AssetEvent::DecodeFailed { asset: MathAsset::Wasm });
                        events.push_back(Event::SpawnFailed { worker, now: now() });
                    }
                },
                Effect::Kill { worker } => kill(&mut cell.borrow_mut(), worker),
                Effect::Post { worker, attempt, job } => {
                    if !post(&cell.borrow(), worker, attempt, &job) {
                        events.push_back(Event::PostFailed { attempt, now: now() });
                    }
                }
                Effect::Timer { attempt, due } => arm_timer(cell, attempt, due),
                Effect::Finish { job, bytes } => {
                    let rendered = bytes
                        .as_deref()
                        .and_then(wire::decode)
                        .and_then(|dl| raster::rasterize(&dl, job.em_pt, job.ink, job.scale));
                    finish_job(job.key, rendered);
                }
            }
        }
    }
}

fn arm_timer(cell: &Rc<RefCell<WebSandbox>>, attempt: Attempt, due: f64) {
    let Some(win) = web_sys::window() else { return };
    let cell = cell.clone();
    let cb = Closure::once_into_js(move || drive(&cell, Event::Due { attempt, now: now() }));
    let ms = (due - now()).ceil().clamp(0.0, f64::from(i32::MAX)) as i32;
    win.set_timeout_with_callback_and_timeout_and_arguments_0(cb.unchecked_ref(), ms).ok();
}

fn kill(st: &mut WebSandbox, id: Attempt) {
    if st.live.as_ref().is_some_and(|l| l.id == id)
        && let Some(live) = st.live.take()
    {
        live.worker.terminate();
        Url::revoke_object_url(&live.blob_url).ok();
    }
}

enum SpawnResult {
    Started,
    Failed,
    CorruptWasm,
}

/// Makes worker `id` and sends it the inflated module; distinguishes transient Blob/Worker
/// errors from corrupt fetched `.wasm.deflate` payloads.
fn spawn(cell: &Rc<RefCell<WebSandbox>>, id: Attempt) -> SpawnResult {
    let Some(deflated) = cell.borrow().assets.wasm_bytes() else {
        return SpawnResult::Failed;
    };
    let Ok(wasm) = miniz_oxide::inflate::decompress_to_vec_with_limit(&deflated, MAX_WASM_INFLATE_BYTES) else {
        return SpawnResult::CorruptWasm;
    };
    if !wasm.starts_with(b"\0asm") {
        return SpawnResult::CorruptWasm;
    }

    let parts = Array::new();
    parts.push(&JsValue::from_str(WORKER_JS));
    let bag = BlobPropertyBag::new();
    bag.set_type("application/javascript");
    let Ok(blob) = Blob::new_with_str_sequence_and_options(&parts, &bag) else {
        return SpawnResult::Failed;
    };
    let Ok(url) = Url::create_object_url_with_blob(&blob) else {
        return SpawnResult::Failed;
    };
    let Ok(worker) = Worker::new(&url) else {
        Url::revoke_object_url(&url).ok();
        return SpawnResult::Failed;
    };

    let cell_msg = cell.clone();
    let on_msg = Closure::<dyn FnMut(MessageEvent)>::new(move |ev: MessageEvent| {
        if let Some(event) = message_event(id, &ev) {
            drive(&cell_msg, event);
        }
    });
    worker.set_onmessage(Some(on_msg.as_ref().unchecked_ref()));

    let cell_err = cell.clone();
    let on_err = Closure::<dyn FnMut(ErrorEvent)>::new(move |_ev: ErrorEvent| {
        drive(&cell_err, Event::Crashed { worker: id, now: now() });
    });
    worker.set_onerror(Some(on_err.as_ref().unchecked_ref()));

    let init = Object::new();
    Reflect::set(&init, &JsValue::from_str("kind"), &JsValue::from_str("init")).ok();
    let buf = Uint8Array::from(wasm.as_slice()).buffer();
    drop(wasm);
    Reflect::set(&init, &JsValue::from_str("wasm"), &buf).ok();
    let transfer = Array::new();
    transfer.push(&buf);
    if worker.post_message_with_transfer(&init, &transfer).is_err() {
        worker.terminate();
        Url::revoke_object_url(&url).ok();
        return SpawnResult::Failed;
    }
    cell.borrow_mut().live = Some(Live { id, worker, blob_url: url, _on_msg: on_msg, _on_err: on_err });
    SpawnResult::Started
}

/// Sends `job` to worker `id` as render `attempt`; false when it can't.
fn post(st: &WebSandbox, id: Attempt, attempt: Attempt, job: &Job) -> bool {
    let Some(live) = st.live.as_ref().filter(|l| l.id == id) else { return false };
    let msg = Object::new();
    Reflect::set(&msg, &JsValue::from_str("kind"), &JsValue::from_str("eval")).ok();
    Reflect::set(&msg, &JsValue::from_str("id"), &JsValue::from_f64(f64::from(attempt.0))).ok();
    let tex_buf = Uint8Array::from(job.key.src.as_bytes()).buffer();
    Reflect::set(&msg, &JsValue::from_str("tex"), &tex_buf).ok();
    let transfer = Array::new();
    transfer.push(&tex_buf);
    live.worker.post_message_with_transfer(&msg, &transfer).is_ok()
}

/// What worker `id`'s message says, as a machine event.
fn message_event(id: Attempt, ev: &MessageEvent) -> Option<Event<Job>> {
    let data = ev.data();
    let kind = Reflect::get(&data, &JsValue::from_str("kind")).ok().and_then(|v| v.as_string()).unwrap_or_default();
    match kind.as_str() {
        "ready" => Some(Event::Ready { worker: id, now: now() }),
        "init_err" => Some(Event::InitFailed { worker: id, now: now() }),
        "res" => {
            let attempt = Reflect::get(&data, &JsValue::from_str("id"))
                .ok()
                .and_then(|v| v.as_f64())
                .map(|n| n as u32)
                .unwrap_or(0);
            let bytes = Reflect::get(&data, &JsValue::from_str("bytes"))
                .ok()
                .and_then(|v| v.dyn_into::<ArrayBuffer>().ok())
                .filter(|ab| ab.byte_length() as usize <= MAX_WIRE_BYTES)
                .map(|ab| Uint8Array::new(&ab).to_vec());
            Some(Event::Answer { attempt: Attempt(attempt), bytes, now: now() })
        }
        _ => None,
    }
}

pub(super) fn assets_failed() -> bool {
    SANDBOX.with(|cell| cell.borrow().assets.is_failed())
}

pub(super) fn fonts_pack_deflate() -> Option<Arc<[u8]>> {
    SANDBOX.with(|cell| cell.borrow().assets.fonts_bytes())
}

pub(super) fn note_fonts_decode_failed() {
    SANDBOX.with(|cell| {
        drive_assets(cell, AssetEvent::DecodeFailed { asset: MathAsset::Fonts });
    });
}

pub(super) fn set_base_url(base_url: &str) -> bool {
    let normalized = normalize_base_url(base_url);
    SANDBOX.with(|cell| {
        let changed = cell.borrow().assets.base_url() != normalized.as_str();
        if changed {
            drive_assets(cell, AssetEvent::SetBaseUrl(normalized));
        }
        changed
    })
}

pub(super) fn enqueue(key: MathKey, em_pt: f32, ink: Color, scale: f32) -> bool {
    SANDBOX.with(|cell| {
        let status = {
            let st = cell.borrow();
            let status = st.assets.status();
            match status {
                BundleStatus::Ready if st.machine.full() => return false,
                BundleStatus::Pending if st.awaiting_assets.len() >= MAX_QUEUED => return false,
                _ => status,
            }
        };
        let job = Job { key, em_pt, ink, scale };
        match status {
            BundleStatus::Ready => {
                drive(cell, Event::Enqueue { job, now: now() });
                true
            }
            BundleStatus::Pending => {
                cell.borrow_mut().awaiting_assets.push_back(job);
                drive_assets(cell, AssetEvent::EnsureLoaded);
                true
            }
            BundleStatus::Failed => {
                finish_job(job.key, None);
                true
            }
        }
    })
}
