//! Reusable browser Web Worker host for separately built `.wasm` modules.
//!
//! Instantiates a separately built zero-import `.wasm` module inside a dedicated, terminable
//! `Worker` created from an inline `Blob` URL (always revoking the `Blob` URL cleanly),
//! exchanges validated `RW01` binary frames over transferable `ArrayBuffer`s with monotonic
//! request IDs, enforces input/output byte caps and init/per-request deadlines, respawns with
//! exponential backoff after crashes or hangs, and deterministically terminates on `Drop`.

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use wasm_bindgen::{JsCast, JsValue, closure::Closure, prelude::wasm_bindgen};

use crate::Waker;
use crate::machine::Attempt;

pub use crate::platform::wasm_worker::{
    DEFAULT_FETCH_TIMEOUT_MS, DEFAULT_INIT_DEADLINE_MS, DEFAULT_MAX_BACKOFF_MS,
    DEFAULT_MAX_INPUT_BYTES, DEFAULT_MAX_OUTPUT_BYTES, DEFAULT_MAX_QUEUED,
    DEFAULT_MAX_WASM_BYTES, DEFAULT_REQUEST_DEADLINE_MS, MIN_WASM_BYTES, RW_ABI_EXPORT,
    RW_ABI_VERSION, WASM_MAGIC, WIRE_HEADER_BYTES, WIRE_MAGIC, WIRE_VERSION, WasmWorkerConfig,
    WasmWorkerError, WasmWorkerExports, WasmWorkerStatus, WireError, WireFrame, WireKind,
    decode_reply_frame, decode_request_frame, encode_reply_frame, encode_request_frame,
    validate_abi_version, validate_module_url, validate_wasm_bytes, verify_wasm_bytes,
};
use crate::platform::wasm_worker::{
    WorkerEffect, WorkerEvent, WorkerMachine, classify_fetched_wasm, drive_machine,
    invalid_module_reason,
};

#[wasm_bindgen(module = "/src/platform/web/wasm_worker.js")]
extern "C" {
    #[wasm_bindgen(js_name = fetchWasmModule)]
    fn fetch_wasm_module_js(
        url: &str,
        max_bytes: u32,
        timeout_ms: u32,
        on_done: &js_sys::Function,
        pinned: bool,
    ) -> JsValue;

    #[wasm_bindgen(js_name = abortFetchHandle)]
    fn abort_fetch_handle_js(handle: &JsValue);

    #[wasm_bindgen(js_name = spawnWorker)]
    fn spawn_worker_js(
        wasm_bytes: &[u8],
        alloc_name: &str,
        call_name: &str,
        out_ptr_name: &str,
        memory_name: &str,
        max_input_bytes: u32,
        max_output_bytes: u32,
        on_ready: &js_sys::Function,
        on_init_err: &js_sys::Function,
        on_reply: &js_sys::Function,
        on_error: &js_sys::Function,
        on_invalid_module: &js_sys::Function,
    ) -> JsValue;

    #[wasm_bindgen(js_name = postWorkerRequest)]
    fn post_worker_request_js(handle: &JsValue, frame: &[u8]) -> bool;

    #[wasm_bindgen(js_name = terminateWorkerHandle)]
    fn terminate_worker_handle_js(handle: &JsValue);

    #[wasm_bindgen(js_name = scheduleTimer)]
    fn schedule_timer_js(ms: i32, callback: &js_sys::Function) -> i32;

    #[wasm_bindgen(js_name = cancelTimer)]
    fn cancel_timer_js(handle: i32);

    #[wasm_bindgen(js_name = nowMs)]
    fn now_ms_js() -> f64;
}

type Completion = Box<dyn FnOnce(Result<Vec<u8>, WasmWorkerError>)>;

#[derive(Clone)]
struct PendingJob {
    payload: Arc<[u8]>,
    on_complete: Rc<RefCell<Option<Completion>>>,
}

/// Defers dropping retired `wasm_bindgen::Closure` containers onto the next microtask.
///
/// A JS->Wasm callback (`on_done`, timer `cb`, `on_ready`, `on_init_err`, `on_invalid_module`,
/// `on_reply`, `on_error`)
/// can synchronously dispose, abort, kill, or replace its own owner. Dropping a `Closure` while
/// its own frame is still on the JS->Wasm call stack frees the closure underneath the running
/// invocation; cancelling the JS handle immediately and deferring only the `Closure` drop
/// prevents further callbacks without freeing the active frame.
fn defer_drop<T: 'static>(value: T) {
    rune_core::web_promise::spawn_local(async move {
        drop(value);
    });
}

struct LiveWorkerClosures {
    _on_ready: Closure<dyn FnMut()>,
    _on_init_err: Closure<dyn FnMut()>,
    _on_invalid_module: Closure<dyn FnMut(String)>,
    _on_reply: Closure<dyn FnMut(js_sys::Uint8Array, bool)>,
    _on_error: Closure<dyn FnMut()>,
}

struct LiveWorker {
    id: Attempt,
    handle: JsValue,
    _panic_cleanup: super::panic_hook::CleanupGuard,
    closures: Option<LiveWorkerClosures>,
}

impl Drop for LiveWorker {
    fn drop(&mut self) {
        terminate_worker_handle_js(&self.handle);
        if let Some(closures) = self.closures.take() {
            defer_drop(closures);
        }
    }
}

struct ActiveTimer {
    id: i32,
    _panic_cleanup: super::panic_hook::CleanupGuard,
    cb: Option<Closure<dyn FnMut()>>,
}

impl Drop for ActiveTimer {
    fn drop(&mut self) {
        cancel_timer_js(self.id);
        if let Some(cb) = self.cb.take() {
            defer_drop(cb);
        }
    }
}

struct ActiveFetch {
    attempt: Attempt,
    handle: JsValue,
    _panic_cleanup: super::panic_hook::CleanupGuard,
    on_done: Option<Closure<dyn FnMut(JsValue)>>,
}

impl Drop for ActiveFetch {
    fn drop(&mut self) {
        abort_fetch_handle_js(&self.handle);
        if let Some(on_done) = self.on_done.take() {
            defer_drop(on_done);
        }
    }
}

enum ModuleSource {
    Url(String),
    Ready(Arc<[u8]>),
}

struct Inner {
    machine: WorkerMachine<PendingJob>,
    source: ModuleSource,
    waker: Option<Waker>,
    live: Option<LiveWorker>,
    timer: Option<ActiveTimer>,
    fetch: Option<ActiveFetch>,
}

/// Reusable browser Web Worker host for a separately built `.wasm` module.
///
/// Dropping a `WasmWorker` deterministically terminates any live Web `Worker`, revokes its
/// `Blob` URL, aborts any in-flight `.wasm` fetch, cancels pending timers, and completes any
/// queued callbacks with [`WasmWorkerError::Disposed`].
pub struct WasmWorker {
    inner: Rc<RefCell<Inner>>,
}

impl WasmWorker {
    /// Creates a worker host that lazily fetches and validates the `.wasm` module at `url`
    /// (including optional `config.expected_size` and `config.blake3` checks, zero-import
    /// validation, required exports, and optional `rw_abi()` compatibility) on the first
    /// [`WasmWorker::request`], failing without retry with [`WasmWorkerError::Integrity`] on
    /// size or digest mismatch or [`WasmWorkerError::InvalidModule`] on contract violations.
    pub fn from_url(
        url: impl AsRef<str>,
        config: WasmWorkerConfig,
    ) -> Result<Self, WasmWorkerError> {
        config.validate()?;
        let validated_url = validate_module_url(url.as_ref())?;
        Ok(Self {
            inner: Rc::new(RefCell::new(Inner {
                machine: WorkerMachine::new_lazy(config),
                source: ModuleSource::Url(validated_url),
                waker: None,
                live: None,
                timer: None,
                fetch: None,
            })),
        })
    }

    /// Creates a worker host backed by pre-loaded `.wasm` bytes (validated immediately against
    /// `config.max_wasm_bytes`, optional `config.expected_size`, optional `config.blake3`,
    /// `\0asm` v1 framing, and zero declared imports; required exports and optional `rw_abi()`
    /// version compatibility are checked before serving requests).
    pub fn from_bytes(
        wasm_bytes: impl Into<Arc<[u8]>>,
        config: WasmWorkerConfig,
    ) -> Result<Self, WasmWorkerError> {
        config.validate()?;
        let bytes = wasm_bytes.into();
        verify_wasm_bytes(&bytes, &config)?;
        Ok(Self {
            inner: Rc::new(RefCell::new(Inner {
                machine: WorkerMachine::new_ready(config),
                source: ModuleSource::Ready(bytes),
                waker: None,
                live: None,
                timer: None,
                fetch: None,
            })),
        })
    }

    /// Registers a Rune [`Waker`] called whenever a worker request completes.
    ///
    /// Ignored once the worker has been terminated.
    pub fn set_waker(&self, waker: Waker) {
        let prev = {
            let mut st = self.inner.borrow_mut();
            if st.machine.is_disposed() {
                Some(waker)
            } else {
                st.waker.replace(waker)
            }
        };
        drop(prev);
    }

    /// Current lifecycle status of this worker host.
    pub fn status(&self) -> WasmWorkerStatus {
        self.inner.borrow().machine.status()
    }

    /// Number of queued plus in-flight requests.
    pub fn pending_count(&self) -> usize {
        self.inner.borrow().machine.pending_count()
    }

    /// Submits a raw byte request to the isolated `.wasm` worker, invoking `on_complete` when
    /// a validated reply arrives or an error/timeout occurs.
    pub fn request(
        &self,
        payload: Vec<u8>,
        on_complete: impl FnOnce(Result<Vec<u8>, WasmWorkerError>) + 'static,
    ) -> Result<(), WasmWorkerError> {
        let input_len = payload.len();
        self.inner.borrow().machine.check_admit(input_len)?;
        let job = PendingJob {
            payload: Arc::from(payload),
            on_complete: Rc::new(RefCell::new(Some(Box::new(on_complete)))),
        };
        drive(&self.inner, WorkerEvent::Enqueue { job, input_len, now: now_ms_js() });
        Ok(())
    }

    /// Deterministically terminates any running Web Worker, revokes its `Blob` URL, aborts any
    /// in-flight fetch, cancels timers, and fails pending requests with [`WasmWorkerError::Disposed`].
    pub fn terminate(&self) {
        drive(&self.inner, WorkerEvent::Dispose);
        // Clear after draining Dispose completions so pending callers using the worker waker still wake.
        let prev = self.inner.borrow_mut().waker.take();
        drop(prev);
    }
}

impl Drop for WasmWorker {
    fn drop(&mut self) {
        self.terminate();
    }
}

fn drive(cell: &Rc<RefCell<Inner>>, first: WorkerEvent<PendingJob>) {
    drive_machine(
        first,
        |event| cell.borrow_mut().machine.step(event),
        || cell.borrow().machine.is_disposed(),
        || {
            let (old_timer, old_fetch, old_live) = {
                let mut st = cell.borrow_mut();
                (st.timer.take(), st.fetch.take(), st.live.take())
            };
            drop(old_timer);
            drop(old_fetch);
            drop(old_live);
        },
        |effect, events| match effect {
            WorkerEffect::FetchModule { attempt } => {
                start_fetch(cell, attempt);
            }
            WorkerEffect::AbortFetch { attempt } => {
                let old_fetch = {
                    let mut st = cell.borrow_mut();
                    if st.fetch.as_ref().is_some_and(|f| f.attempt == attempt) {
                        st.fetch.take()
                    } else {
                        None
                    }
                };
                drop(old_fetch);
            }
            WorkerEffect::Spawn { worker } => {
                if !spawn(cell, worker) {
                    events.push_back(WorkerEvent::SpawnFailed { worker, now: now_ms_js() });
                }
            }
            WorkerEffect::Kill { worker } => {
                let (old_live, old_timer) = {
                    let mut st = cell.borrow_mut();
                    let live = if st.live.as_ref().is_some_and(|l| l.id == worker) {
                        st.live.take()
                    } else {
                        None
                    };
                    (live, st.timer.take())
                };
                drop(old_timer);
                drop(old_live);
            }
            WorkerEffect::Post { worker, request_id, job } => {
                let (handle, max_input_bytes) = {
                    let st = cell.borrow();
                    let handle = st
                        .live
                        .as_ref()
                        .filter(|l| l.id == worker)
                        .map(|l| l.handle.clone());
                    (handle, st.machine.config().max_input_bytes)
                };
                let posted = match (handle, encode_request_frame(request_id.0, &job.payload, max_input_bytes)) {
                    (Some(h), Ok(frame)) => post_worker_request_js(&h, &frame),
                    _ => false,
                };
                if !posted {
                    events.push_back(WorkerEvent::PostFailed { request_id, now: now_ms_js() });
                }
            }
            WorkerEffect::Timer { attempt, due } => {
                arm_timer(cell, attempt, due);
            }
            WorkerEffect::Complete { job, result } => {
                let cb = job.on_complete.borrow_mut().take();
                if let Some(f) = cb {
                    f(result);
                }
                let waker = cell.borrow().waker.clone();
                if let Some(wake) = waker {
                    wake();
                }
            }
        },
    );
}

fn start_fetch(cell: &Rc<RefCell<Inner>>, attempt: Attempt) {
    let (url, max_bytes, timeout_ms, pinned) = {
        let st = cell.borrow();
        let ModuleSource::Url(ref u) = st.source else { return };
        let cfg = st.machine.config();
        (u.clone(), cfg.max_wasm_bytes as u32, cfg.fetch_timeout_ms, cfg.has_integrity_pin())
    };
    let weak: Weak<RefCell<Inner>> = Rc::downgrade(cell);
    let on_done = Closure::<dyn FnMut(JsValue)>::new(move |val: JsValue| {
        let Some(strong) = weak.upgrade() else { return };
        let bytes = if val.is_null() || val.is_undefined() {
            None
        } else {
            val.dyn_into::<js_sys::Uint8Array>().ok().map(|arr| Arc::<[u8]>::from(arr.to_vec()))
        };
        let (result, old_fetch) = {
            let mut st = strong.borrow_mut();
            let old = if st.fetch.as_ref().is_some_and(|f| f.attempt == attempt) {
                st.fetch.take()
            } else {
                None
            };
            let result = if !matches!(st.machine.status(), WasmWorkerStatus::Loading) {
                Err(WasmWorkerError::FetchFailed)
            } else {
                let check = classify_fetched_wasm(bytes.as_deref(), st.machine.config());
                if let (Ok(()), Some(b)) = (check, bytes) {
                    st.source = ModuleSource::Ready(b);
                }
                check
            };
            (result, old)
        };
        drop(old_fetch);
        drive(&strong, WorkerEvent::ModuleFetched { attempt, result, now: now_ms_js() });
    });
    let handle = fetch_wasm_module_js(
        &url,
        max_bytes,
        timeout_ms,
        on_done.as_ref().unchecked_ref(),
        pinned,
    );
    let cleanup_handle = handle.clone();
    let _panic_cleanup = super::panic_hook::register_cleanup(move || {
        abort_fetch_handle_js(&cleanup_handle);
    });
    let active = ActiveFetch { attempt, handle, _panic_cleanup, on_done: Some(on_done) };
    if matches!(cell.borrow().machine.status(), WasmWorkerStatus::Loading) {
        let prev = cell.borrow_mut().fetch.replace(active);
        drop(prev);
    } else {
        drop(active);
    }
}

fn spawn(cell: &Rc<RefCell<Inner>>, id: Attempt) -> bool {
    let (wasm, cfg) = {
        let st = cell.borrow();
        let ModuleSource::Ready(ref bytes) = st.source else {
            return false;
        };
        (Arc::clone(bytes), st.machine.config().clone())
    };

    let weak_ready = Rc::downgrade(cell);
    let on_ready = Closure::<dyn FnMut()>::new(move || {
        if let Some(strong) = weak_ready.upgrade() {
            drive(&strong, WorkerEvent::Ready { worker: id, now: now_ms_js() });
        }
    });

    let weak_init_err = Rc::downgrade(cell);
    let on_init_err = Closure::<dyn FnMut()>::new(move || {
        if let Some(strong) = weak_init_err.upgrade() {
            drive(&strong, WorkerEvent::InitFailed { worker: id, now: now_ms_js() });
        }
    });

    let weak_invalid = Rc::downgrade(cell);
    let on_invalid_module = Closure::<dyn FnMut(String)>::new(move |reason: String| {
        if let Some(strong) = weak_invalid.upgrade() {
            drive(
                &strong,
                WorkerEvent::InvalidModule { worker: id, reason: invalid_module_reason(&reason) },
            );
        }
    });

    let weak_reply = Rc::downgrade(cell);
    let on_reply = Closure::<dyn FnMut(js_sys::Uint8Array, bool)>::new(
        move |arr: js_sys::Uint8Array, fatal: bool| {
            if let Some(strong) = weak_reply.upgrade() {
                drive(
                    &strong,
                    WorkerEvent::ReplyFrame { worker: id, frame: arr.to_vec(), fatal, now: now_ms_js() },
                );
            }
        },
    );

    let weak_err = Rc::downgrade(cell);
    let on_error = Closure::<dyn FnMut()>::new(move || {
        if let Some(strong) = weak_err.upgrade() {
            drive(&strong, WorkerEvent::Crashed { worker: id, now: now_ms_js() });
        }
    });

    let handle = spawn_worker_js(
        &wasm,
        &cfg.exports.alloc,
        &cfg.exports.call,
        &cfg.exports.out_ptr,
        &cfg.exports.memory,
        cfg.max_input_bytes as u32,
        cfg.max_output_bytes as u32,
        on_ready.as_ref().unchecked_ref(),
        on_init_err.as_ref().unchecked_ref(),
        on_reply.as_ref().unchecked_ref(),
        on_error.as_ref().unchecked_ref(),
        on_invalid_module.as_ref().unchecked_ref(),
    );
    if handle.is_null() || handle.is_undefined() {
        return false;
    }

    let cleanup_handle = handle.clone();
    let _panic_cleanup = super::panic_hook::register_cleanup(move || {
        terminate_worker_handle_js(&cleanup_handle);
    });
    let prev = cell.borrow_mut().live.replace(LiveWorker {
        id,
        handle,
        _panic_cleanup,
        closures: Some(LiveWorkerClosures {
            _on_ready: on_ready,
            _on_init_err: on_init_err,
            _on_invalid_module: on_invalid_module,
            _on_reply: on_reply,
            _on_error: on_error,
        }),
    });
    drop(prev);
    true
}

fn arm_timer(cell: &Rc<RefCell<Inner>>, attempt: Attempt, due: f64) {
    let weak = Rc::downgrade(cell);
    let cb = Closure::<dyn FnMut()>::new(move || {
        if let Some(strong) = weak.upgrade() {
            let old_timer = strong.borrow_mut().timer.take();
            drop(old_timer);
            drive(&strong, WorkerEvent::Due { attempt, now: now_ms_js() });
        }
    });
    let ms = (due - now_ms_js()).ceil().clamp(0.0, f64::from(i32::MAX)) as i32;
    let id = schedule_timer_js(ms, cb.as_ref().unchecked_ref());
    let _panic_cleanup = super::panic_hook::register_cleanup(move || {
        cancel_timer_js(id);
    });
    let prev = cell.borrow_mut().timer.replace(ActiveTimer { id, _panic_cleanup, cb: Some(cb) });
    drop(prev);
}