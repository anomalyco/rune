//! Cross-target handle for a bytes-in, bytes-out compute module without caller-side `#[cfg]` forks.
//!
//! - On native targets, [`ComputeModule`] runs requests sequentially on a lazily spawned
//!   [`rune_core::task::serve`] thread, enforcing `max_input_bytes`, `max_output_bytes`,
//!   `max_queued`, and `request_deadline_ms`. A request that exceeds its deadline settles with
//!   [`ModuleError::RequestTimedOut`]; if the deadline fires while a handler is still running, the
//!   wedged worker thread is retired so its late result is discarded and queued or later requests
//!   run on a fresh worker thread.
//! - On `wasm32`, [`ComputeModule`] delegates directly to `rune::web::WasmWorker`, executing a
//!   zero-import `.wasm` binary inside an isolated `Blob` `Worker` over `RW01` transferable frames
//!   (no `SharedArrayBuffer` or COOP/COEP headers required).
//!
//! Use [`ComputeModuleSpec`] to register both a native Rust handler and a web `.wasm` source in
//! one shared call site. Callers that need to sandbox untrusted third-party `.wasm` binaries on
//! native targets can wrap their own runtime inside the `.native(...)` closure so `rune` stays
//! free of a native bytecode-VM dependency.

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
use std::collections::VecDeque;
use std::fmt;
#[cfg(not(target_arch = "wasm32"))]
use std::ops::ControlFlow;
#[cfg(not(target_arch = "wasm32"))]
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Weak, mpsc};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use rune_core::Waker;
#[cfg(not(target_arch = "wasm32"))]
use rune_core::sync::Mutex;
use rune_core::task::Reply;
#[cfg(not(target_arch = "wasm32"))]
use rune_core::task::ReplySender;
#[cfg(not(target_arch = "wasm32"))]
use rune_core::time::Instant;

pub use crate::platform::wasm_worker::{
    WasmWorkerConfig as ModuleConfig, WasmWorkerError as ModuleError,
    WasmWorkerExports as ModuleExports, WasmWorkerStatus as ModuleStatus, WireError,
};

const MAX_MODULE_NAME_LEN: usize = 128;

#[cfg(not(target_arch = "wasm32"))]
type NativeHandler = Arc<dyn Fn(&[u8]) -> Result<Vec<u8>, Vec<u8>> + Send + Sync>;

#[cfg(target_arch = "wasm32")]
enum WebSource {
    Url(String),
    Bytes(Arc<[u8]>),
}

/// Dual-target builder for [`ComputeModule`].
///
/// Configure a native handler with [`Self::native`] and a browser `.wasm` module with
/// [`Self::web_wasm_url`] or [`Self::web_wasm_bytes`] so one `#[cfg]`-free call site builds on
/// every target.
pub struct ComputeModuleSpec {
    name: String,
    config: ModuleConfig,
    #[cfg(not(target_arch = "wasm32"))]
    native: Option<NativeHandler>,
    #[cfg(target_arch = "wasm32")]
    web: Option<WebSource>,
}

impl ComputeModuleSpec {
    /// Creates a new specification with `name` (also used as the native worker thread name) and
    /// default [`ModuleConfig`] limits.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            config: ModuleConfig::default(),
            #[cfg(not(target_arch = "wasm32"))]
            native: None,
            #[cfg(target_arch = "wasm32")]
            web: None,
        }
    }

    /// Replaces the [`ModuleConfig`] limits, deadlines, and web guest export names.
    pub fn config(mut self, config: ModuleConfig) -> Self {
        self.config = config;
        self
    }

    /// Registers the native Rust handler executed on a lazy [`rune_core::task::serve`] thread.
    ///
    /// Ignored on `wasm32` so the native implementation can be dead-code-stripped from web
    /// bundles. Returning `Err(_)` settles the call with [`ModuleError::GuestFailed`], and a
    /// panic is caught and reported as [`ModuleError::WorkerCrashed`].
    pub fn native(
        #[cfg_attr(target_arch = "wasm32", allow(unused_mut))] mut self,
        handler: impl Fn(&[u8]) -> Result<Vec<u8>, Vec<u8>> + Send + Sync + 'static,
    ) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.native = Some(Arc::new(handler));
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = handler;
        }
        self
    }

    /// Registers a `.wasm` module URL lazily fetched and run by `WasmWorker` on `wasm32`.
    ///
    /// Ignored on native targets.
    pub fn web_wasm_url(
        #[cfg_attr(not(target_arch = "wasm32"), allow(unused_mut))] mut self,
        url: impl Into<String>,
    ) -> Self {
        #[cfg(target_arch = "wasm32")]
        {
            self.web = Some(WebSource::Url(url.into()));
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = url;
        }
        self
    }

    /// Registers pre-loaded `.wasm` bytes validated and run by `WasmWorker` on `wasm32`.
    ///
    /// Ignored on native targets.
    pub fn web_wasm_bytes(
        #[cfg_attr(not(target_arch = "wasm32"), allow(unused_mut))] mut self,
        bytes: impl Into<Arc<[u8]>>,
    ) -> Self {
        #[cfg(target_arch = "wasm32")]
        {
            self.web = Some(WebSource::Bytes(bytes.into()));
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = bytes;
        }
        self
    }

    /// Validates the specification and constructs a [`ComputeModule`].
    pub fn build(self) -> Result<ComputeModule, ModuleError> {
        ComputeModule::new(self)
    }
}

impl fmt::Debug for ComputeModuleSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut ds = f.debug_struct("ComputeModuleSpec");
        ds.field("name", &self.name).field("config", &self.config);
        #[cfg(not(target_arch = "wasm32"))]
        ds.field("has_native", &self.native.is_some());
        #[cfg(target_arch = "wasm32")]
        ds.field("has_web", &self.web.is_some());
        ds.finish()
    }
}

/// Cross-target handle for an isolated, bytes-in/bytes-out compute module.
///
/// Dropping a `ComputeModule` calls [`Self::terminate`], failing all queued and in-flight replies
/// with [`ModuleError::Disposed`] and shutting down the underlying worker.
pub struct ComputeModule {
    name: String,
    #[cfg(not(target_arch = "wasm32"))]
    shared: Arc<NativeShared>,
    #[cfg(target_arch = "wasm32")]
    worker: crate::platform::web::WasmWorker,
}

impl ComputeModule {
    /// Creates a new [`ComputeModule`] from `spec`.
    ///
    /// Returns [`ModuleError::InvalidConfig`] when the name or config is invalid, and
    /// [`ModuleError::Unsupported`] when no backend was supplied for the active target.
    pub fn new(spec: ComputeModuleSpec) -> Result<Self, ModuleError> {
        validate_module_name(&spec.name)?;
        spec.config.validate()?;
        #[cfg(not(target_arch = "wasm32"))]
        {
            let handler = spec.native.ok_or(ModuleError::Unsupported)?;
            let shared_name = spec.name.clone();
            Ok(Self {
                name: spec.name,
                shared: Arc::new(NativeShared {
                    name: shared_name,
                    config: spec.config,
                    handler,
                    state: Mutex::new(NativeState::new()),
                }),
            })
        }
        #[cfg(target_arch = "wasm32")]
        {
            use crate::platform::web::WasmWorker;
            let worker = match spec.web {
                Some(WebSource::Url(url)) => WasmWorker::from_url(url, spec.config)?,
                Some(WebSource::Bytes(bytes)) => WasmWorker::from_bytes(bytes, spec.config)?,
                None => return Err(ModuleError::Unsupported),
            };
            Ok(Self { name: spec.name, worker })
        }
    }

    /// Logical name configured for this compute module.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Registers a module-wide [`Waker`] invoked whenever a call settles.
    ///
    /// Ignored once the module has been terminated.
    pub fn set_waker(&self, waker: Waker) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let prev = {
                let mut state = self.shared.state.lock();
                if state.disposed {
                    Some(waker)
                } else {
                    state.waker.replace(waker)
                }
            };
            drop(prev);
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.worker.set_waker(waker);
        }
    }

    /// Current lifecycle status of this compute module.
    pub fn status(&self) -> ModuleStatus {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.shared.state.lock().status()
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.worker.status()
        }
    }

    /// Number of queued plus currently unsettled in-flight requests.
    pub fn pending_count(&self) -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.shared.state.lock().pending_count()
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.worker.pending_count()
        }
    }

    /// Submits `input` to the module and returns a one-shot [`Reply`] handle for its outcome.
    ///
    /// Admission failures ([`ModuleError::Disposed`], [`ModuleError::InputTooLarge`],
    /// [`ModuleError::QueueFull`], [`ModuleError::FetchFailed`], [`ModuleError::Integrity`],
    /// and [`ModuleError::InvalidModule`]) are returned immediately
    /// without invoking `wake`.
    pub fn call(
        &self,
        input: Vec<u8>,
        wake: Option<Waker>,
    ) -> Result<Reply<Result<Vec<u8>, ModuleError>>, ModuleError> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.call_native(input, wake)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let (tx, reply) = rune_core::task::reply_channel(wake);
            self.worker.request(input, move |res| {
                tx.send(res);
            })?;
            reply.mark_submitted();
            Ok(reply)
        }
    }

    /// Terminates the module, failing all queued and in-flight replies with
    /// [`ModuleError::Disposed`] and rejecting subsequent calls. Idempotent.
    pub fn terminate(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (pending, waker, tx) = {
                let mut state = self.shared.state.lock();
                if state.disposed {
                    return;
                }
                state.disposed = true;
                let tx = state.worker.take().map(|worker| {
                    worker.retired.store(true, Ordering::Release);
                    worker.tx
                });
                let waker = state.waker.take();
                let mut pending = Vec::with_capacity(
                    state.queue.len() + usize::from(state.active.is_some()),
                );
                if let Some(active) = state.active.take() {
                    pending.push(active.reply);
                }
                for job in state.queue.drain(..) {
                    pending.push(job.reply);
                }
                (pending, waker, tx)
            };
            drop(tx);
            for reply in pending {
                deliver_with_waker(reply, Err(ModuleError::Disposed), waker.clone());
            }
            drop(waker);
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.worker.terminate();
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn call_native(
        &self,
        input: Vec<u8>,
        wake: Option<Waker>,
    ) -> Result<Reply<Result<Vec<u8>, ModuleError>>, ModuleError> {
        let mut state = self.shared.state.lock();
        if state.disposed {
            return Err(ModuleError::Disposed);
        }
        if input.len() > self.shared.config.max_input_bytes {
            return Err(ModuleError::InputTooLarge {
                len: input.len(),
                max: self.shared.config.max_input_bytes,
            });
        }
        if state.queue.len() >= self.shared.config.max_queued {
            return Err(ModuleError::QueueFull {
                capacity: self.shared.config.max_queued,
            });
        }
        let (reply_tx, reply) = rune_core::task::reply_channel(wake);
        let id = state.next_id;
        state.next_id = state.next_id.wrapping_add(1);
        state.queue.push_back(NativeJob { id, input, reply: reply_tx });
        if let Err(err) = ensure_worker_woken(&self.shared, &mut state) {
            let dropped = state.queue.pop_back();
            drop(state);
            drop(dropped);
            return Err(err);
        }
        drop(state);
        reply.mark_submitted();
        Ok(reply)
    }
}

impl fmt::Debug for ComputeModule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ComputeModule")
            .field("name", &self.name)
            .field("status", &self.status())
            .field("pending_count", &self.pending_count())
            .finish()
    }
}

impl Drop for ComputeModule {
    fn drop(&mut self) {
        self.terminate();
    }
}

fn validate_module_name(name: &str) -> Result<(), ModuleError> {
    if name.is_empty() || name.len() > MAX_MODULE_NAME_LEN || name.contains('\0') {
        return Err(ModuleError::InvalidConfig(
            "module name must be non-empty, <= 128 bytes, and contain no NUL",
        ));
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
struct NativeShared {
    name: String,
    config: ModuleConfig,
    handler: NativeHandler,
    state: Mutex<NativeState>,
}

#[cfg(not(target_arch = "wasm32"))]
struct NativeWorker {
    tx: mpsc::Sender<()>,
    retired: Arc<AtomicBool>,
    wake_pending: bool,
}

#[cfg(not(target_arch = "wasm32"))]
struct NativeJob {
    id: u64,
    input: Vec<u8>,
    reply: ReplySender<Result<Vec<u8>, ModuleError>>,
}

#[cfg(not(target_arch = "wasm32"))]
struct ActiveJob {
    id: u64,
    deadline: Instant,
    reply: ReplySender<Result<Vec<u8>, ModuleError>>,
    worker_retired: Arc<AtomicBool>,
}

#[cfg(not(target_arch = "wasm32"))]
struct NativeState {
    disposed: bool,
    worker: Option<NativeWorker>,
    next_id: u64,
    queue: VecDeque<NativeJob>,
    active: Option<ActiveJob>,
    waker: Option<Waker>,
}

#[cfg(not(target_arch = "wasm32"))]
impl NativeState {
    fn new() -> Self {
        Self {
            disposed: false,
            worker: None,
            next_id: 1,
            queue: VecDeque::new(),
            active: None,
            waker: None,
        }
    }

    fn status(&self) -> ModuleStatus {
        if self.disposed {
            ModuleStatus::Disposed
        } else if self.active.is_some() || !self.queue.is_empty() {
            ModuleStatus::Busy
        } else if self.worker.is_some() {
            ModuleStatus::Ready
        } else {
            ModuleStatus::Idle
        }
    }

    fn pending_count(&self) -> usize {
        self.queue.len() + usize::from(self.active.is_some())
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_native_worker(shared: &Arc<NativeShared>) -> Result<NativeWorker, ModuleError> {
    let (tx, rx) = mpsc::channel();
    let retired = Arc::new(AtomicBool::new(false));
    let worker_retired = Arc::clone(&retired);
    let weak = Arc::downgrade(shared);
    rune_core::task::serve(shared.name.clone(), rx, move |()| {
        run_native_worker(&weak, &worker_retired)
    })
    .map_err(|_| ModuleError::InitFailed)?;
    Ok(NativeWorker { tx, retired, wake_pending: false })
}

#[cfg(not(target_arch = "wasm32"))]
fn ensure_worker_woken(
    shared: &Arc<NativeShared>,
    state: &mut NativeState,
) -> Result<(), ModuleError> {
    if state.worker.is_none() {
        state.worker = Some(spawn_native_worker(shared)?);
    }
    if let Some(worker) = state.worker.as_mut() {
        if !worker.wake_pending {
            worker.wake_pending = true;
            if worker.tx.send(()).is_err() {
                worker.retired.store(true, Ordering::Release);
                let dead = state.worker.take();
                drop(dead);
                return Err(ModuleError::WorkerCrashed);
            }
        }
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn run_native_worker(weak: &Weak<NativeShared>, retired: &Arc<AtomicBool>) -> ControlFlow<()> {
    loop {
        let Some(shared) = weak.upgrade() else {
            return ControlFlow::Break(());
        };
        let timeout = Duration::from_millis(u64::from(shared.config.request_deadline_ms));
        let (id, input) = {
            let mut state = shared.state.lock();
            if retired.load(Ordering::Acquire) || state.disposed {
                return ControlFlow::Break(());
            }
            let Some(job) = state.queue.pop_front() else {
                if let Some(worker) =
                    state.worker.as_mut().filter(|w| Arc::ptr_eq(&w.retired, retired))
                {
                    worker.wake_pending = false;
                }
                return ControlFlow::Continue(());
            };
            let Some(deadline) = rune_core::time::now().checked_add(timeout) else {
                let waker = state.waker.clone();
                drop(state);
                drop(job.input);
                deliver_with_waker(job.reply, Err(ModuleError::WorkerCrashed), waker);
                continue;
            };
            state.active = Some(ActiveJob {
                id: job.id,
                deadline,
                reply: job.reply,
                worker_retired: Arc::clone(retired),
            });
            (job.id, job.input)
        };

        let deadline_weak = Weak::clone(weak);
        let scheduled =
            rune_core::task::spawn_after("compute-module-deadline", timeout, move || {
                expire_native_job(&deadline_weak, id);
            });
        if scheduled.is_err() {
            drop(input);
            if fail_active_native_job(&shared, retired, id, ModuleError::WorkerCrashed) {
                return ControlFlow::Break(());
            }
            continue;
        }
        if retired.load(Ordering::Acquire) {
            drop(input);
            return ControlFlow::Break(());
        }

        let outcome =
            execute_native_handler(&shared.handler, &input, shared.config.max_output_bytes);
        drop(input);
        if retired.load(Ordering::Acquire) {
            drop(outcome);
            return ControlFlow::Break(());
        }
        let finished_at = rune_core::time::now();
        if finish_active_native_job(&shared, retired, id, finished_at, outcome) {
            return ControlFlow::Break(());
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn fail_active_native_job(
    shared: &NativeShared,
    retired: &AtomicBool,
    id: u64,
    err: ModuleError,
) -> bool {
    let (reply, waker, should_exit) = {
        let mut state = shared.state.lock();
        if retired.load(Ordering::Acquire) || state.disposed {
            (None, None, true)
        } else {
            let reply = state.active.take_if(|a| a.id == id).map(|a| a.reply);
            let waker = if reply.is_some() { state.waker.clone() } else { None };
            (reply, waker, false)
        }
    };
    if let Some(reply) = reply {
        deliver_with_waker(reply, Err(err), waker);
    }
    should_exit
}

#[cfg(not(target_arch = "wasm32"))]
fn finish_active_native_job(
    shared: &NativeShared,
    retired: &AtomicBool,
    id: u64,
    finished_at: Instant,
    outcome: Result<Vec<u8>, ModuleError>,
) -> bool {
    let (completion, should_exit) = {
        let mut state = shared.state.lock();
        if retired.load(Ordering::Acquire) || state.disposed {
            (None, true)
        } else {
            let completion = state.active.take_if(|a| a.id == id).map(|active| {
                let overdue = finished_at >= active.deadline;
                (active.reply, overdue, state.waker.clone())
            });
            (completion, false)
        }
    };
    if let Some((reply, overdue, waker)) = completion {
        let delivered = if overdue {
            drop(outcome);
            Err(ModuleError::RequestTimedOut)
        } else {
            outcome
        };
        deliver_with_waker(reply, delivered, waker);
    } else {
        drop(outcome);
    }
    should_exit
}

#[cfg(not(target_arch = "wasm32"))]
fn execute_native_handler(
    handler: &NativeHandler,
    input: &[u8],
    max_output_bytes: usize,
) -> Result<Vec<u8>, ModuleError> {
    match catch_unwind(AssertUnwindSafe(|| handler(input))) {
        Ok(Ok(output)) if output.len() <= max_output_bytes => Ok(output),
        Ok(Ok(output)) => Err(ModuleError::OutputTooLarge {
            len: output.len(),
            max: max_output_bytes,
        }),
        Ok(Err(_)) => Err(ModuleError::GuestFailed),
        Err(_) => Err(ModuleError::WorkerCrashed),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn expire_native_job(weak: &Weak<NativeShared>, id: u64) {
    let Some(shared) = weak.upgrade() else {
        return;
    };
    let (reply, failed_queued, waker, old_tx) = {
        let mut state = shared.state.lock();
        if state.disposed {
            return;
        }
        let Some(active) = state.active.take_if(|a| a.id == id) else {
            return;
        };
        // Retire the timed-out worker so its eventual exit ignores `state.queue` and `state.active`.
        active.worker_retired.store(true, Ordering::Release);
        let old_tx = state
            .worker
            .take_if(|w| Arc::ptr_eq(&w.retired, &active.worker_retired))
            .map(|w| w.tx);
        let failed_queued = if state.queue.is_empty() {
            None
        } else {
            match ensure_worker_woken(&shared, &mut state) {
                Ok(()) => None,
                Err(err) => {
                    let replies = state.queue.drain(..).map(|job| job.reply).collect::<Vec<_>>();
                    Some((err, replies))
                }
            }
        };
        let waker = state.waker.clone();
        (active.reply, failed_queued, waker, old_tx)
    };
    drop(old_tx);
    deliver_with_waker(reply, Err(ModuleError::RequestTimedOut), waker.clone());
    if let Some((err, queued_replies)) = failed_queued {
        for queued in queued_replies {
            deliver_with_waker(queued, Err(err), waker.clone());
        }
    }
    drop(waker);
}

#[cfg(not(target_arch = "wasm32"))]
fn deliver_with_waker(
    reply: ReplySender<Result<Vec<u8>, ModuleError>>,
    outcome: Result<Vec<u8>, ModuleError>,
    waker: Option<Waker>,
) {
    reply.send(outcome);
    if let Some(waker) = waker {
        catch_unwind(AssertUnwindSafe(|| waker())).ok();
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "compute_module_tests.rs"]
mod tests;
