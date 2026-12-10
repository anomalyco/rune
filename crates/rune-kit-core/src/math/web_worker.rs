//! `wasm32-unknown-unknown` browser WebAssembly sandbox using a lazy, terminable Web Worker.
//!
//! - Zero `wasmi` linked into the web bundle: uses the browser's own `WebAssembly.instantiate`
//!   inside a dedicated `Worker` created from an inline `Blob` URL on the first closed math fence.
//! - Hard host limits: 16 KiB input cap, 250 ms `setTimeout` watchdog that calls
//!   `worker.terminate()` on hangs or stalls, a 5 s deadline for the worker to come up,
//!   `onerror` recovery with restarts that back off when crashes repeat, and full host `RM01`
//!   wire validation + `skrifa`/`tiny-skia` rasterisation with `<= 4096 × 4096` WebGL2 texture
//!   caps.
//! - The lifecycle is [`super::worker_machine`]; this file carries its effects out.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use js_sys::{Array, ArrayBuffer, Object, Reflect, Uint8Array};
use rune::Color;
use rune::machine::Attempt;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{Blob, BlobPropertyBag, ErrorEvent, MessageEvent, Url, Worker};

use super::raster;
use super::wire::{self, MAX_WIRE_BYTES};
use super::worker_machine::{Effect, Event, Machine};
use super::{MathKey, finish_job};

pub(super) const MAX_INPUT_BYTES: usize = 16 * 1024;
const MAX_WASM_INFLATE_BYTES: usize = 4 * 1024 * 1024;

static RATEX_WASM_DEFLATE: &[u8] = include_bytes!("../../assets/math/ratex-math.wasm.deflate");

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

#[derive(Default)]
struct WebSandbox {
    machine: Machine<Job>,
    wasm_bytes: Option<Box<[u8]>>,
    live: Option<Live>,
}

thread_local! {
    // Process-level wasm32 single-threaded Web Worker client singleton for math rendering.
    static SANDBOX: Rc<RefCell<WebSandbox>> = Rc::new(RefCell::new(WebSandbox::default()));
}

fn now() -> f64 {
    js_sys::Date::now()
}

/// Steps the machine with `first` and carries out its effects, feeding back the failures they
/// report, with no borrow held while a render finishes.
fn drive(cell: &Rc<RefCell<WebSandbox>>, first: Event<Job>) {
    let mut events = VecDeque::from([first]);
    while let Some(event) = events.pop_front() {
        let effects = cell.borrow_mut().machine.step(event);
        for effect in effects {
            match effect {
                Effect::Spawn { worker } => {
                    if !spawn(cell, worker) {
                        events.push_back(Event::SpawnFailed { worker, now: now() });
                    }
                }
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

/// Makes worker `id` and sends it the module; false when any step fails.
fn spawn(cell: &Rc<RefCell<WebSandbox>>, id: Attempt) -> bool {
    let mut st = cell.borrow_mut();
    if st.wasm_bytes.is_none() {
        let Ok(b) = miniz_oxide::inflate::decompress_to_vec_with_limit(
            RATEX_WASM_DEFLATE,
            MAX_WASM_INFLATE_BYTES,
        ) else {
            return false;
        };
        st.wasm_bytes = Some(b.into_boxed_slice());
    }
    let parts = Array::new();
    parts.push(&JsValue::from_str(WORKER_JS));
    let bag = BlobPropertyBag::new();
    bag.set_type("application/javascript");
    let Ok(blob) = Blob::new_with_str_sequence_and_options(&parts, &bag) else {
        return false;
    };
    let Ok(url) = Url::create_object_url_with_blob(&blob) else {
        return false;
    };
    let Ok(worker) = Worker::new(&url) else {
        Url::revoke_object_url(&url).ok();
        return false;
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
    let Some(wasm) = st.wasm_bytes.as_deref() else {
        worker.terminate();
        Url::revoke_object_url(&url).ok();
        return false;
    };
    let buf = Uint8Array::from(wasm).buffer();
    Reflect::set(&init, &JsValue::from_str("wasm"), &buf).ok();
    let transfer = Array::new();
    transfer.push(&buf);
    if worker.post_message_with_transfer(&init, &transfer).is_err() {
        worker.terminate();
        Url::revoke_object_url(&url).ok();
        return false;
    }
    st.live = Some(Live { id, worker, blob_url: url, _on_msg: on_msg, _on_err: on_err });
    true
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

pub(super) fn enqueue(key: MathKey, em_pt: f32, ink: Color, scale: f32) -> bool {
    SANDBOX.with(|cell| {
        if cell.borrow().machine.full() {
            return false;
        }
        drive(cell, Event::Enqueue { job: Job { key, em_pt, ink, scale }, now: now() });
        true
    })
}
