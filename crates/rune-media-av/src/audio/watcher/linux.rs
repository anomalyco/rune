//! Linux runtime-`dlopen` PulseAudio (`libpulse.so.0`, including PipeWire via `pipewire-pulse`)
//! `pa_context_subscribe` backend for [`AudioDeviceWatcher`].
//!
//! Uses `pa_threaded_mainloop` with [`DlHandle`] cleanup if any required `dlsym` lookup fails.
//! Routes caller waker delivery and ordered unlock-before-stop teardown through a detached
//! coalescing [`WakeDispatcher`] so application wakers never execute under
//! `pa_threaded_mainloop_lock` and `Drop` never blocks on a synchronous `join()`.

#![allow(unsafe_code)]

use super::notify::WakeDispatcher;
use super::{
    AudioDeviceEvent, PA_SUBSCRIPTION_MASK_SERVER, PA_SUBSCRIPTION_MASK_SINK,
    PA_SUBSCRIPTION_MASK_SOURCE, PulseWatchAction, WatcherShared,
    classify_pulse_subscription_event,
};
use crate::audio::AudioOutputError;
use crate::audio::input::clean_device_string;
use crate::audio::input::linux::{PaServerInfo, PaServerInfoCb};
use crate::audio::linux::{DlHandle, dlsym_fn, dlsym_opt};
use crate::lock::lock;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::Duration;

const PA_CONTEXT_NOAUTOSPAWN: u32 = 0x1;
const PA_CONTEXT_READY: c_int = 4;
const PA_CONTEXT_FAILED: c_int = 5;
const PA_CONTEXT_TERMINATED: c_int = 6;

const PA_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const PA_WAIT_STEP: Duration = Duration::from_millis(50);

type PaContextNotifyCb = unsafe extern "C" fn(*mut c_void, *mut c_void);
type PaContextSuccessCb = unsafe extern "C" fn(*mut c_void, c_int, *mut c_void);
type PaContextSubscribeCb = unsafe extern "C" fn(*mut c_void, u32, u32, *mut c_void);
type PaStrerror = unsafe extern "C" fn(c_int) -> *const c_char;

#[derive(Clone, Copy)]
struct PulseWatchFns {
    threaded_mainloop_new: unsafe extern "C" fn() -> *mut c_void,
    threaded_mainloop_free: unsafe extern "C" fn(*mut c_void),
    threaded_mainloop_start: unsafe extern "C" fn(*mut c_void) -> c_int,
    threaded_mainloop_stop: unsafe extern "C" fn(*mut c_void),
    threaded_mainloop_lock: unsafe extern "C" fn(*mut c_void),
    threaded_mainloop_unlock: unsafe extern "C" fn(*mut c_void),
    threaded_mainloop_get_api: unsafe extern "C" fn(*mut c_void) -> *const c_void,
    context_new: unsafe extern "C" fn(*const c_void, *const c_char) -> *mut c_void,
    context_set_state_callback:
        unsafe extern "C" fn(*mut c_void, Option<PaContextNotifyCb>, *mut c_void),
    context_set_subscribe_callback:
        unsafe extern "C" fn(*mut c_void, Option<PaContextSubscribeCb>, *mut c_void),
    context_subscribe:
        unsafe extern "C" fn(*mut c_void, u32, Option<PaContextSuccessCb>, *mut c_void) -> *mut c_void,
    context_connect:
        unsafe extern "C" fn(*mut c_void, *const c_char, u32, *const c_void) -> c_int,
    context_get_state: unsafe extern "C" fn(*const c_void) -> c_int,
    context_errno: unsafe extern "C" fn(*const c_void) -> c_int,
    context_disconnect: unsafe extern "C" fn(*mut c_void),
    context_unref: unsafe extern "C" fn(*mut c_void),
    context_get_server_info:
        unsafe extern "C" fn(*mut c_void, PaServerInfoCb, *mut c_void) -> *mut c_void,
    operation_cancel: unsafe extern "C" fn(*mut c_void),
    operation_unref: unsafe extern "C" fn(*mut c_void),
    strerror: Option<PaStrerror>,
}

static PULSE_WATCH_API: OnceLock<Result<PulseWatchFns, String>> = OnceLock::new();

fn pulse_watch_fns() -> Result<PulseWatchFns, String> {
    PULSE_WATCH_API.get_or_init(load_pulse_watch_api).clone()
}

fn load_pulse_watch_api() -> Result<PulseWatchFns, String> {
    let lib = DlHandle::open(c"libpulse.so.0")?;
    let h = lib.as_ptr();
    // SAFETY: `h` was loaded from `libpulse.so.0` and each symbol matches its documented
    // PulseAudio C ABI in `pulse/thread-mainloop.h`, `pulse/context.h`, `pulse/subscribe.h`,
    // `pulse/introspect.h`, `pulse/operation.h`, and `pulse/error.h`. `DlHandle` calls `dlclose`
    // automatically if any required lookup fails; `lib.leak()` runs only after all succeed.
    let api = unsafe {
        PulseWatchFns {
            threaded_mainloop_new: dlsym_fn(h, c"pa_threaded_mainloop_new")?,
            threaded_mainloop_free: dlsym_fn(h, c"pa_threaded_mainloop_free")?,
            threaded_mainloop_start: dlsym_fn(h, c"pa_threaded_mainloop_start")?,
            threaded_mainloop_stop: dlsym_fn(h, c"pa_threaded_mainloop_stop")?,
            threaded_mainloop_lock: dlsym_fn(h, c"pa_threaded_mainloop_lock")?,
            threaded_mainloop_unlock: dlsym_fn(h, c"pa_threaded_mainloop_unlock")?,
            threaded_mainloop_get_api: dlsym_fn(h, c"pa_threaded_mainloop_get_api")?,
            context_new: dlsym_fn(h, c"pa_context_new")?,
            context_set_state_callback: dlsym_fn(h, c"pa_context_set_state_callback")?,
            context_set_subscribe_callback: dlsym_fn(h, c"pa_context_set_subscribe_callback")?,
            context_subscribe: dlsym_fn(h, c"pa_context_subscribe")?,
            context_connect: dlsym_fn(h, c"pa_context_connect")?,
            context_get_state: dlsym_fn(h, c"pa_context_get_state")?,
            context_errno: dlsym_fn(h, c"pa_context_errno")?,
            context_disconnect: dlsym_fn(h, c"pa_context_disconnect")?,
            context_unref: dlsym_fn(h, c"pa_context_unref")?,
            context_get_server_info: dlsym_fn(h, c"pa_context_get_server_info")?,
            operation_cancel: dlsym_fn(h, c"pa_operation_cancel")?,
            operation_unref: dlsym_fn(h, c"pa_operation_unref")?,
            strerror: dlsym_opt(h, c"pa_strerror"),
        }
    };
    lib.leak();
    Ok(api)
}

fn pa_error_text(strerror: Option<PaStrerror>, code: c_int) -> String {
    if let Some(f) = strerror {
        // SAFETY: `pa_strerror` returns NULL or a static NUL-terminated error string.
        let ptr = unsafe { f(code) };
        if !ptr.is_null() {
            // SAFETY: `ptr` is non-null and NUL-terminated for the lifetime of the library.
            return unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned();
        }
    }
    format!("PulseAudio error {code}")
}

/// # Safety
/// Caller must hold `pa_threaded_mainloop_lock` and pass a live `pa_context*`.
unsafe fn context_error_locked(api: PulseWatchFns, context: *const c_void) -> String {
    // SAFETY: Caller guarantees `context` is live under the mainloop lock.
    let code = unsafe { (api.context_errno)(context) };
    pa_error_text(api.strerror, code)
}

/// # Safety
/// If non-null, `ptr` must point to a valid NUL-terminated C string for this call.
unsafe fn read_opt_cstr(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees `ptr` is valid and NUL-terminated.
    let raw = unsafe { CStr::from_ptr(ptr) }.to_string_lossy();
    let cleaned = clean_device_string(&raw);
    (!cleaned.is_empty()).then_some(cleaned)
}

struct MlLockGuard {
    unlock: unsafe extern "C" fn(*mut c_void),
    mainloop: *mut c_void,
}

impl Drop for MlLockGuard {
    fn drop(&mut self) {
        // SAFETY: Pairs with `pa_threaded_mainloop_lock` acquired in `lock_ml`.
        unsafe { (self.unlock)(self.mainloop) };
    }
}

fn lock_ml(api: PulseWatchFns, mainloop: *mut c_void) -> MlLockGuard {
    // SAFETY: `mainloop` is live until `PulseWatcher::drop` frees it after stopping.
    unsafe { (api.threaded_mainloop_lock)(mainloop) };
    MlLockGuard {
        unlock: api.threaded_mainloop_unlock,
        mainloop,
    }
}

#[derive(Default)]
struct PulseWatchInner {
    context_ready: bool,
    subscribe_done: bool,
    server_info_done: bool,
    failed: Option<String>,
    default_input: Option<String>,
    default_output: Option<String>,
}

/// Shared callback state. Lock order: `pa_threaded_mainloop_lock` -> `mu` (dropped before
/// queuing into `WatcherShared` or `WakeDispatcher`; caller wakers never run on the PulseAudio
/// mainloop thread).
struct PulseWatchState {
    api: PulseWatchFns,
    closed: AtomicBool,
    pending_subscribe: AtomicPtr<c_void>,
    pending_server_info: AtomicPtr<c_void>,
    mu: Mutex<PulseWatchInner>,
    cv: Condvar,
    shared: Arc<WatcherShared>,
    notifier: Arc<WakeDispatcher>,
}

/// # Safety
/// `userdata` must remain valid for the duration of the callback invocation.
unsafe fn with_state(userdata: *mut c_void, f: impl FnOnce(&PulseWatchState)) {
    if userdata.is_null() {
        return;
    }
    let _ok = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: Caller guarantees `userdata` is a live `Arc<PulseWatchState>` raw pointer.
        f(unsafe { &*(userdata.cast::<PulseWatchState>()) });
    }))
    .is_ok();
}

/// # Safety
/// Must be called with `pa_threaded_mainloop_lock` held (or from the PulseAudio mainloop thread),
/// a live connected `context`, and a `userdata` pointer that outlives `teardown_pulse`.
unsafe fn request_server_info_locked(
    context: *mut c_void,
    state: &PulseWatchState,
    userdata: *mut c_void,
) -> bool {
    let prev = state.pending_server_info.swap(ptr::null_mut(), Ordering::AcqRel);
    if !prev.is_null() {
        // SAFETY: Mainloop lock is held; cancelling suppresses the previous callback before unref.
        unsafe {
            (state.api.operation_cancel)(prev);
            (state.api.operation_unref)(prev);
        }
    }
    // SAFETY: Mainloop lock is held, `context` is live, and `userdata` outlives teardown.
    let op = unsafe { (state.api.context_get_server_info)(context, server_info_cb, userdata) };
    if op.is_null() {
        false
    } else {
        state.pending_server_info.store(op, Ordering::Release);
        true
    }
}

/// # Safety
/// Must be called with `pa_threaded_mainloop_lock` held (or from the PulseAudio mainloop thread).
unsafe fn clear_pending_and_callbacks(
    api: PulseWatchFns,
    context: *mut c_void,
    connected: bool,
    state: &PulseWatchState,
) {
    let sub_op = state.pending_subscribe.swap(ptr::null_mut(), Ordering::AcqRel);
    if !sub_op.is_null() {
        // SAFETY: Mainloop lock is held; cancel suppresses callback delivery before unref.
        unsafe {
            (api.operation_cancel)(sub_op);
            (api.operation_unref)(sub_op);
        }
    }
    let info_op = state.pending_server_info.swap(ptr::null_mut(), Ordering::AcqRel);
    if !info_op.is_null() {
        // SAFETY: Mainloop lock is held; cancel suppresses callback delivery before unref.
        unsafe {
            (api.operation_cancel)(info_op);
            (api.operation_unref)(info_op);
        }
    }
    if !context.is_null() {
        // SAFETY: Mainloop lock is held and `context` is live; clear callbacks before disconnect.
        unsafe {
            (api.context_set_subscribe_callback)(context, None, ptr::null_mut());
            (api.context_set_state_callback)(context, None, ptr::null_mut());
            if connected {
                (api.context_disconnect)(context);
            }
        }
    }
}

/// # Safety
/// Must NOT be called on `mainloop`'s own thread. Caller transfers exclusive ownership of
/// `mainloop`, `context` (if non-null), and `state_ptr` (if non-null).
unsafe fn teardown_pulse(
    api: PulseWatchFns,
    mainloop: *mut c_void,
    context: *mut c_void,
    connected: bool,
    started: bool,
    state: &PulseWatchState,
    state_ptr: *const PulseWatchState,
) {
    // SAFETY: Executes `lock` -> cancel pending operations -> clear callbacks -> disconnect and
    // unref `context` -> `unlock` -> `stop` (strictly after `unlock` to avoid deadlocking
    // PulseAudio's thread exit) -> `free` -> reclaim `Arc<PulseWatchState>`.
    unsafe {
        (api.threaded_mainloop_lock)(mainloop);
        clear_pending_and_callbacks(api, context, connected, state);
        if !context.is_null() {
            (api.context_unref)(context);
        }
        (api.threaded_mainloop_unlock)(mainloop);
        if started {
            (api.threaded_mainloop_stop)(mainloop);
        }
        (api.threaded_mainloop_free)(mainloop);
        if !state_ptr.is_null() {
            drop(Arc::from_raw(state_ptr));
        }
    }
}

struct PulseTeardown {
    api: PulseWatchFns,
    mainloop: *mut c_void,
    context: *mut c_void,
    connected: bool,
    started: bool,
    state: Arc<PulseWatchState>,
    state_ptr: *const PulseWatchState,
}

// SAFETY: Transfers exclusive ownership of the PulseAudio mainloop, context, and
// `Arc<PulseWatchState>` raw pointer from `PulseWatcher::drop` to the dedicated notifier thread
// (never the PulseAudio mainloop thread) for ordered teardown.
unsafe impl Send for PulseTeardown {}

impl PulseTeardown {
    fn run(self) {
        // SAFETY: Runs exclusively on the dedicated notifier thread (never the PulseAudio mainloop
        // thread) and holds exclusive ownership of `mainloop`, `context`, and `state_ptr`.
        unsafe {
            teardown_pulse(
                self.api,
                self.mainloop,
                self.context,
                self.connected,
                self.started,
                &self.state,
                self.state_ptr,
            );
        }
    }
}

unsafe extern "C" fn context_state_cb(c: *mut c_void, userdata: *mut c_void) {
    if c.is_null() {
        return;
    }
    // SAFETY: `userdata` remains valid until `teardown_pulse` clears callbacks and stops the loop.
    unsafe {
        with_state(userdata, |state| {
            if state.closed.load(Ordering::Acquire) {
                return;
            }
            // SAFETY: `c` is a live `pa_context` under PulseAudio's mainloop lock.
            match (state.api.context_get_state)(c) {
                PA_CONTEXT_READY => {
                    lock(&state.mu).context_ready = true;
                    state.cv.notify_all();
                }
                PA_CONTEXT_FAILED | PA_CONTEXT_TERMINATED => {
                    // SAFETY: `c` is a live `pa_context` under PulseAudio's mainloop lock.
                    let msg = context_error_locked(state.api, c);
                    let mut inner = lock(&state.mu);
                    if inner.failed.is_none() {
                        inner.failed = Some(msg);
                    }
                    state.cv.notify_all();
                }
                _ => {}
            }
        });
    }
}

unsafe extern "C" fn subscribe_success_cb(
    _c: *mut c_void,
    success: c_int,
    userdata: *mut c_void,
) {
    // SAFETY: `userdata` remains valid until `teardown_pulse` cancels ops and stops the loop.
    unsafe {
        with_state(userdata, |state| {
            let op = state.pending_subscribe.swap(ptr::null_mut(), Ordering::AcqRel);
            if !op.is_null() {
                // SAFETY: Mainloop lock is held; `op` completed so unref balances creation.
                (state.api.operation_unref)(op);
            }
            if state.closed.load(Ordering::Acquire) {
                return;
            }
            let mut inner = lock(&state.mu);
            inner.subscribe_done = true;
            if success == 0 && inner.failed.is_none() {
                inner.failed = Some("PulseAudio rejected device subscription".to_owned());
            }
            state.cv.notify_all();
        });
    }
}

unsafe extern "C" fn server_info_cb(
    _c: *mut c_void,
    info: *const PaServerInfo,
    userdata: *mut c_void,
) {
    // SAFETY: `userdata` remains valid until `teardown_pulse` cancels ops and stops the loop.
    unsafe {
        with_state(userdata, |state| {
            let op = state.pending_server_info.swap(ptr::null_mut(), Ordering::AcqRel);
            if !op.is_null() {
                // SAFETY: Mainloop lock is held; `op` completed so unref balances creation.
                (state.api.operation_unref)(op);
            }
            if state.closed.load(Ordering::Acquire) {
                return;
            }
            let (next_in, next_out) = if info.is_null() {
                (None, None)
            } else {
                // SAFETY: `info` is a live `pa_server_info` populated by PulseAudio for this call.
                let info_ref = &*info;
                (
                    read_opt_cstr(info_ref.default_source_name),
                    read_opt_cstr(info_ref.default_sink_name),
                )
            };
            let events = {
                let mut inner = lock(&state.mu);
                if !inner.server_info_done {
                    inner.default_input = next_in;
                    inner.default_output = next_out;
                    inner.server_info_done = true;
                    state.cv.notify_all();
                    Vec::new()
                } else {
                    let mut out = Vec::new();
                    if inner.default_input != next_in {
                        inner.default_input = next_in.clone();
                        out.push(AudioDeviceEvent::DefaultInputChanged(next_in));
                    }
                    if inner.default_output != next_out {
                        inner.default_output = next_out.clone();
                        out.push(AudioDeviceEvent::DefaultOutputChanged(next_out));
                    }
                    out
                }
            };
            if !events.is_empty()
                && !state.closed.load(Ordering::Acquire)
                && let Some(gen_id) = state.shared.push_many_quiet(events)
            {
                state.notifier.notify(gen_id);
            }
        });
    }
}

unsafe extern "C" fn subscribe_cb(
    c: *mut c_void,
    event_type: u32,
    _idx: u32,
    userdata: *mut c_void,
) {
    if c.is_null() {
        return;
    }
    // SAFETY: `userdata` remains valid until `teardown_pulse` clears callbacks and stops the loop.
    unsafe {
        with_state(userdata, |state| {
            if state.closed.load(Ordering::Acquire) {
                return;
            }
            let Some(action) = classify_pulse_subscription_event(event_type) else {
                return;
            };
            // Queue the async server-info refresh before signaling `WakeDispatcher`; the caller's
            // waker always runs asynchronously off the PulseAudio mainloop thread.
            // SAFETY: `subscribe_cb` runs on PulseAudio's mainloop thread under its lock.
            let _queued = request_server_info_locked(c, state, userdata);
            let event = match action {
                PulseWatchAction::InputDevicesChanged => AudioDeviceEvent::InputDevicesChanged,
                PulseWatchAction::OutputDevicesChanged => AudioDeviceEvent::OutputDevicesChanged,
                PulseWatchAction::ServerChanged => return,
            };
            if !state.closed.load(Ordering::Acquire)
                && let Some(gen_id) = state.shared.push_quiet(event)
            {
                state.notifier.notify(gen_id);
            }
        });
    }
}

fn wait_until(
    state: &PulseWatchState,
    deadline: rune_core::time::Instant,
    timeout_msg: &str,
    done: impl Fn(&PulseWatchInner) -> bool,
) -> Result<(), AudioOutputError> {
    let mut guard = state.mu.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        if let Some(err) = &guard.failed {
            return Err(AudioOutputError::OpenFailed(err.clone()));
        }
        if done(&guard) {
            return Ok(());
        }
        let now = rune_core::time::now();
        if now >= deadline {
            return Err(AudioOutputError::OpenFailed(timeout_msg.to_owned()));
        }
        let step = deadline.saturating_duration_since(now).min(PA_WAIT_STEP);
        let (next, _) = state
            .cv
            .wait_timeout(guard, step)
            .unwrap_or_else(PoisonError::into_inner);
        guard = next;
    }
}

pub(super) struct PulseWatcher {
    api: PulseWatchFns,
    mainloop: *mut c_void,
    context: *mut c_void,
    connected: bool,
    started: bool,
    state: Arc<PulseWatchState>,
    state_ptr: *const PulseWatchState,
}

// SAFETY: `PulseWatcher` owns its `pa_threaded_mainloop`, `pa_context`, and `Arc<PulseWatchState>`
// raw pointer exclusively and synchronizes teardown through `pa_threaded_mainloop_lock`.
unsafe impl Send for PulseWatcher {}

impl PulseWatcher {
    pub(super) fn open(shared: Arc<WatcherShared>) -> Result<Self, AudioOutputError> {
        let api = pulse_watch_fns().map_err(AudioOutputError::OpenFailed)?;
        Self::open_with_api(api, shared, PA_CONNECT_TIMEOUT)
    }

    fn open_with_api(
        api: PulseWatchFns,
        shared: Arc<WatcherShared>,
        timeout: Duration,
    ) -> Result<Self, AudioOutputError> {
        let notifier = Arc::new(WakeDispatcher::spawn(Arc::clone(&shared)).map_err(|err| {
            AudioOutputError::OpenFailed(format!(
                "failed to spawn PulseAudio device watcher notifier thread: {err}"
            ))
        })?);
        let state = Arc::new(PulseWatchState {
            api,
            closed: AtomicBool::new(false),
            pending_subscribe: AtomicPtr::new(ptr::null_mut()),
            pending_server_info: AtomicPtr::new(ptr::null_mut()),
            mu: Mutex::new(PulseWatchInner::default()),
            cv: Condvar::new(),
            shared,
            notifier,
        });
        let state_ptr = Arc::into_raw(Arc::clone(&state));
        // SAFETY: Allocates a fresh `pa_threaded_mainloop` owned exclusively by `watcher`.
        let mainloop = unsafe { (api.threaded_mainloop_new)() };
        if mainloop.is_null() {
            state.notifier.close();
            // SAFETY: Allocation failed so `state_ptr` was never handed to PulseAudio.
            unsafe { drop(Arc::from_raw(state_ptr)) };
            return Err(AudioOutputError::OpenFailed(
                "pa_threaded_mainloop_new returned NULL".to_owned(),
            ));
        }
        let mut watcher = Self {
            api,
            mainloop,
            context: ptr::null_mut(),
            connected: false,
            started: false,
            state,
            state_ptr,
        };
        // SAFETY: `watcher.mainloop` is live until `Drop`.
        let ml_api = unsafe { (api.threaded_mainloop_get_api)(watcher.mainloop) };
        if ml_api.is_null() {
            return Err(AudioOutputError::OpenFailed(
                "pa_threaded_mainloop_get_api returned NULL".to_owned(),
            ));
        }
        // SAFETY: `ml_api` outlives `context` and `c"Rune"` is NUL-terminated.
        watcher.context = unsafe { (api.context_new)(ml_api, c"Rune".as_ptr()) };
        if watcher.context.is_null() {
            return Err(AudioOutputError::OpenFailed(
                "pa_context_new returned NULL".to_owned(),
            ));
        }
        let ud = watcher.state_ptr.cast_mut().cast::<c_void>();
        // SAFETY: Mainloop thread has not started yet; `ud` remains valid until `teardown_pulse`.
        unsafe {
            (api.context_set_state_callback)(watcher.context, Some(context_state_cb), ud);
            (api.context_set_subscribe_callback)(watcher.context, Some(subscribe_cb), ud);
        }

        let deadline = rune_core::time::now() + timeout;
        {
            let _ml = lock_ml(api, watcher.mainloop);
            // SAFETY: Mainloop lock is held and `watcher.mainloop` has not been started.
            if unsafe { (api.threaded_mainloop_start)(watcher.mainloop) } < 0 {
                return Err(AudioOutputError::OpenFailed(
                    "pa_threaded_mainloop_start failed".to_owned(),
                ));
            }
            watcher.started = true;
            // SAFETY: Mainloop lock is held and `watcher.context` is unconnected.
            let rc = unsafe {
                (api.context_connect)(
                    watcher.context,
                    ptr::null(),
                    PA_CONTEXT_NOAUTOSPAWN,
                    ptr::null(),
                )
            };
            if rc < 0 {
                // SAFETY: Mainloop lock is held and `watcher.context` is live.
                let msg = unsafe { context_error_locked(api, watcher.context) };
                return Err(AudioOutputError::OpenFailed(msg));
            }
            watcher.connected = true;
        }

        wait_until(
            &watcher.state,
            deadline,
            "timed out connecting to PulseAudio daemon",
            |inner| inner.context_ready,
        )?;

        {
            let _ml = lock_ml(api, watcher.mainloop);
            // SAFETY: Mainloop lock is held, `watcher.context` is ready, and `ud` outlives `Drop`.
            let sub_op = unsafe {
                (api.context_subscribe)(
                    watcher.context,
                    PA_SUBSCRIPTION_MASK_SINK
                        | PA_SUBSCRIPTION_MASK_SOURCE
                        | PA_SUBSCRIPTION_MASK_SERVER,
                    Some(subscribe_success_cb),
                    ud,
                )
            };
            if sub_op.is_null() {
                // SAFETY: Mainloop lock is held and `watcher.context` is live.
                let msg = unsafe { context_error_locked(api, watcher.context) };
                return Err(AudioOutputError::OpenFailed(msg));
            }
            watcher
                .state
                .pending_subscribe
                .store(sub_op, Ordering::Release);
            // SAFETY: Mainloop lock is held and `watcher.context` is ready.
            if !unsafe { request_server_info_locked(watcher.context, &watcher.state, ud) } {
                lock(&watcher.state.mu).server_info_done = true;
            }
        }

        wait_until(
            &watcher.state,
            deadline,
            "timed out subscribing to PulseAudio device events",
            |inner| inner.subscribe_done && inner.server_info_done,
        )?;

        Ok(watcher)
    }
}

impl Drop for PulseWatcher {
    fn drop(&mut self) {
        self.state.closed.store(true, Ordering::Release);
        let mainloop = self.mainloop;
        let context = self.context;
        let connected = self.connected;
        let started = self.started;
        let state_ptr = self.state_ptr;
        self.mainloop = ptr::null_mut();
        self.context = ptr::null_mut();
        self.state_ptr = ptr::null();
        if mainloop.is_null() {
            self.state.notifier.close();
            if !state_ptr.is_null() {
                // SAFETY: Mainloop was never created so no C callback holds `state_ptr`.
                unsafe { drop(Arc::from_raw(state_ptr)) };
            }
            return;
        }
        let teardown = PulseTeardown {
            api: self.api,
            mainloop,
            context,
            connected,
            started,
            state: Arc::clone(&self.state),
            state_ptr,
        };
        // Never call `pa_threaded_mainloop_stop` or join the notifier thread synchronously in
        // `Drop`: the caller may hold an app mutex also taken by the waker, or drop the watcher
        // re-entrantly from the notifier thread. Transfer teardown to the already-running notifier
        // thread so it runs strictly off the PulseAudio mainloop thread once any in-flight waker
        // call returns.
        let rejected = self.state.notifier.close_with(Box::new(move || teardown.run()));
        debug_assert!(rejected.is_none(), "PulseWatcher notifier closed before Drop");
    }
}

#[cfg(test)]
mod linux_tests {
    use super::*;
    use crate::audio::input::linux::PaChannelMap;
    use crate::audio::linux::PaSampleSpec;

    const ML_PTR: *mut c_void = ptr::without_provenance_mut(0x10);
    const API_PTR: *const c_void = ptr::without_provenance(0x20);
    const CTX_PTR: *mut c_void = ptr::without_provenance_mut(0x30);
    const SUB_OP_PTR: *mut c_void = ptr::without_provenance_mut(0x40);
    const INFO_OP_1_PTR: *mut c_void = ptr::without_provenance_mut(0x50);
    const INFO_OP_2_PTR: *mut c_void = ptr::without_provenance_mut(0x60);
    const INFO_OP_3_PTR: *mut c_void = ptr::without_provenance_mut(0x70);

    #[derive(Default)]
    struct FakePa {
        log: Vec<&'static str>,
        locked: bool,
        state_cb: Option<(PaContextNotifyCb, usize)>,
        sub_cb: Option<(PaContextSubscribeCb, usize)>,
        sub_ok_cb: Option<(PaContextSuccessCb, usize)>,
        info_cb: Option<(PaServerInfoCb, usize)>,
        pending_ready: bool,
        pending_sub_ok: bool,
        pending_info: bool,
        next_info_op: usize,
        default_source: Option<&'static CStr>,
        default_sink: Option<&'static CStr>,
        cancelled: Vec<usize>,
        unreffed: Vec<usize>,
        freed: bool,
    }

    static FAKE_LOCK: Mutex<()> = Mutex::new(());
    static FAKE_STATE: Mutex<Option<FakePa>> = Mutex::new(None);
    static FAKE_CV: Condvar = Condvar::new();

    fn with_fake<R>(f: impl FnOnce(&mut FakePa) -> R) -> R {
        let mut g = lock(&FAKE_STATE);
        f(g.as_mut().expect("fake PA state installed"))
    }

    unsafe extern "C" fn fake_ml_new() -> *mut c_void {
        with_fake(|s| s.log.push("ml_new"));
        ML_PTR
    }
    unsafe extern "C" fn fake_ml_free(_: *mut c_void) {
        with_fake(|s| {
            s.log.push("ml_free");
            s.freed = true;
        });
        FAKE_CV.notify_all();
    }
    unsafe extern "C" fn fake_ml_start(_: *mut c_void) -> c_int {
        with_fake(|s| s.log.push("ml_start"));
        0
    }
    unsafe extern "C" fn fake_ml_stop(_: *mut c_void) {
        with_fake(|s| {
            assert!(!s.locked, "pa_threaded_mainloop_stop called while locked");
            s.log.push("ml_stop");
        });
    }
    unsafe extern "C" fn fake_ml_lock(_: *mut c_void) {
        with_fake(|s| {
            assert!(!s.locked, "double mainloop lock");
            s.locked = true;
            s.log.push("ml_lock");
        });
    }
    unsafe extern "C" fn fake_ml_unlock(_: *mut c_void) {
        let (ready_cb, sub_ok_cb, info_cb, src, sink) = with_fake(|s| {
            assert!(s.locked, "unlock without lock");
            s.locked = false;
            s.log.push("ml_unlock");
            let ready = if std::mem::take(&mut s.pending_ready) { s.state_cb } else { None };
            let sub = if std::mem::take(&mut s.pending_sub_ok) { s.sub_ok_cb } else { None };
            let info = if std::mem::take(&mut s.pending_info) { s.info_cb } else { None };
            (ready, sub, info, s.default_source, s.default_sink)
        });
        if let Some((cb, ud)) = ready_cb {
            // SAFETY: Dispatches registered callback with matching `userdata`.
            unsafe { cb(CTX_PTR, ud as *mut c_void) };
        }
        if let Some((cb, ud)) = sub_ok_cb {
            // SAFETY: Dispatches registered callback with matching `userdata`.
            unsafe { cb(CTX_PTR, 1, ud as *mut c_void) };
        }
        if let Some((cb, ud)) = info_cb {
            let info = dummy_server_info(src, sink);
            // SAFETY: `info` is stack-live for this callback invocation.
            unsafe { cb(CTX_PTR, &info, ud as *mut c_void) };
        }
    }
    unsafe extern "C" fn fake_ml_get_api(_: *mut c_void) -> *const c_void {
        API_PTR
    }
    unsafe extern "C" fn fake_ctx_new(_: *const c_void, _: *const c_char) -> *mut c_void {
        CTX_PTR
    }
    unsafe extern "C" fn fake_ctx_set_state(
        _: *mut c_void,
        cb: Option<PaContextNotifyCb>,
        ud: *mut c_void,
    ) {
        with_fake(|s| {
            if cb.is_none() {
                s.log.push("clear_state_cb");
            }
            s.state_cb = cb.map(|f| (f, ud as usize));
        });
    }
    unsafe extern "C" fn fake_ctx_set_sub(
        _: *mut c_void,
        cb: Option<PaContextSubscribeCb>,
        ud: *mut c_void,
    ) {
        with_fake(|s| {
            if cb.is_none() {
                s.log.push("clear_sub_cb");
            }
            s.sub_cb = cb.map(|f| (f, ud as usize));
        });
    }
    unsafe extern "C" fn fake_ctx_sub(
        _: *mut c_void,
        _mask: u32,
        cb: Option<PaContextSuccessCb>,
        ud: *mut c_void,
    ) -> *mut c_void {
        with_fake(|s| {
            s.sub_ok_cb = cb.map(|f| (f, ud as usize));
            s.pending_sub_ok = true;
        });
        SUB_OP_PTR
    }
    unsafe extern "C" fn fake_ctx_connect(
        _: *mut c_void,
        _: *const c_char,
        _: u32,
        _: *const c_void,
    ) -> c_int {
        with_fake(|s| s.pending_ready = true);
        0
    }
    unsafe extern "C" fn fake_ctx_get_state(_: *const c_void) -> c_int {
        PA_CONTEXT_READY
    }
    unsafe extern "C" fn fake_ctx_errno(_: *const c_void) -> c_int {
        0
    }
    unsafe extern "C" fn fake_ctx_disconnect(_: *mut c_void) {
        with_fake(|s| s.log.push("ctx_disconnect"));
    }
    unsafe extern "C" fn fake_ctx_unref(_: *mut c_void) {
        with_fake(|s| s.log.push("ctx_unref"));
    }
    unsafe extern "C" fn fake_ctx_get_server_info(
        _: *mut c_void,
        cb: PaServerInfoCb,
        ud: *mut c_void,
    ) -> *mut c_void {
        with_fake(|s| {
            s.info_cb = Some((cb, ud as usize));
            s.next_info_op += 1;
            match s.next_info_op {
                1 => {
                    s.pending_info = true;
                    INFO_OP_1_PTR
                }
                2 => INFO_OP_2_PTR,
                _ => INFO_OP_3_PTR,
            }
        })
    }
    unsafe extern "C" fn fake_op_cancel(op: *mut c_void) {
        with_fake(|s| s.cancelled.push(op as usize));
    }
    unsafe extern "C" fn fake_op_unref(op: *mut c_void) {
        with_fake(|s| s.unreffed.push(op as usize));
    }

    fn dummy_server_info(source: Option<&'static CStr>, sink: Option<&'static CStr>) -> PaServerInfo {
        PaServerInfo {
            user_name: ptr::null(),
            host_name: ptr::null(),
            server_version: ptr::null(),
            server_name: ptr::null(),
            sample_spec: PaSampleSpec { format: 0, rate: 48_000, channels: 2 },
            default_sink_name: sink.map_or(ptr::null(), CStr::as_ptr),
            default_source_name: source.map_or(ptr::null(), CStr::as_ptr),
            cookie: 0,
            channel_map: PaChannelMap { channels: 2, map: [0; 32] },
        }
    }

    #[test]
    fn pulse_watcher_unlocks_before_stop_cancels_pending_op_and_emits_events() {
        let _serial = lock(&FAKE_LOCK);
        *lock(&FAKE_STATE) = Some(FakePa {
            default_source: Some(c"mic-1"),
            default_sink: Some(c"spk-1"),
            ..Default::default()
        });
        let api = PulseWatchFns {
            threaded_mainloop_new: fake_ml_new,
            threaded_mainloop_free: fake_ml_free,
            threaded_mainloop_start: fake_ml_start,
            threaded_mainloop_stop: fake_ml_stop,
            threaded_mainloop_lock: fake_ml_lock,
            threaded_mainloop_unlock: fake_ml_unlock,
            threaded_mainloop_get_api: fake_ml_get_api,
            context_new: fake_ctx_new,
            context_set_state_callback: fake_ctx_set_state,
            context_set_subscribe_callback: fake_ctx_set_sub,
            context_subscribe: fake_ctx_sub,
            context_connect: fake_ctx_connect,
            context_get_state: fake_ctx_get_state,
            context_errno: fake_ctx_errno,
            context_disconnect: fake_ctx_disconnect,
            context_unref: fake_ctx_unref,
            context_get_server_info: fake_ctx_get_server_info,
            operation_cancel: fake_op_cancel,
            operation_unref: fake_op_unref,
            strerror: None,
        };
        let wake_state =
            Arc::new((Mutex::new((0usize, None::<std::thread::ThreadId>)), Condvar::new()));
        let shared = Arc::new(WatcherShared::default());
        let ws = Arc::clone(&wake_state);
        shared.waker.set(Arc::new(move || {
            let mut g = lock(&ws.0);
            g.0 += 1;
            g.1 = Some(std::thread::current().id());
            ws.1.notify_all();
        }));

        let watcher = PulseWatcher::open_with_api(api, Arc::clone(&shared), Duration::from_secs(1))
            .expect("fake PulseWatcher opens");
        assert!(shared.take_events().is_empty(), "baseline server info emits no event");

        // Trigger a sink arrival (`PA_SUBSCRIPTION_EVENT_SINK | PA_SUBSCRIPTION_EVENT_NEW`).
        let (sub_cb, sub_ud) = with_fake(|s| s.sub_cb.unwrap());
        // SAFETY: Invokes registered callback while `watcher` is alive.
        unsafe { sub_cb(CTX_PTR, 0x0000, 1, sub_ud as *mut c_void) };
        assert_eq!(shared.take_events(), vec![AudioDeviceEvent::OutputDevicesChanged]);
        let (wakes_guard, _) = wake_state
            .1
            .wait_timeout_while(lock(&wake_state.0), Duration::from_secs(2), |g| g.0 == 0)
            .unwrap_or_else(PoisonError::into_inner);
        assert!(wakes_guard.0 >= 1);
        assert_ne!(
            wakes_guard.1,
            Some(std::thread::current().id()),
            "waker must run off the PulseAudio callback thread"
        );
        drop(wakes_guard);

        // Deliver updated server info with a new default sink.
        let (info_cb, info_ud) = with_fake(|s| s.info_cb.unwrap());
        let updated = dummy_server_info(Some(c"mic-1"), Some(c"spk-2"));
        // SAFETY: `updated` is live for this callback invocation.
        unsafe { info_cb(CTX_PTR, &updated, info_ud as *mut c_void) };
        assert_eq!(
            shared.take_events(),
            vec![AudioDeviceEvent::DefaultOutputChanged(Some("spk-2".to_owned()))]
        );

        // Queue another server-info op and drop `watcher` before it completes to verify cancel.
        // SAFETY: Invokes registered callback while `watcher` is alive.
        unsafe { sub_cb(CTX_PTR, 0x0017, 0, sub_ud as *mut c_void) };
        drop(watcher);

        let (mut state_guard, _) = FAKE_CV
            .wait_timeout_while(lock(&FAKE_STATE), Duration::from_secs(2), |g| {
                g.as_ref().is_some_and(|s| !s.freed)
            })
            .unwrap_or_else(PoisonError::into_inner);
        let final_state = state_guard.take().unwrap();
        assert!(final_state.freed, "notifier thread must finish PulseAudio teardown");
        drop(state_guard);
        let unlock_pos = final_state.log.iter().rposition(|&e| e == "ml_unlock").unwrap();
        let stop_pos = final_state.log.iter().position(|&e| e == "ml_stop").unwrap();
        let free_pos = final_state.log.iter().position(|&e| e == "ml_free").unwrap();
        assert!(unlock_pos < stop_pos, "unlock must strictly precede stop: {:?}", final_state.log);
        assert!(stop_pos < free_pos, "stop must strictly precede free: {:?}", final_state.log);
        assert!(final_state.log.contains(&"clear_sub_cb"));
        assert!(final_state.log.contains(&"clear_state_cb"));
        assert!(final_state.log.contains(&"ctx_disconnect"));
        assert!(final_state.log.contains(&"ctx_unref"));
        assert_eq!(final_state.cancelled, vec![INFO_OP_3_PTR as usize]);
        assert!(final_state.unreffed.contains(&(SUB_OP_PTR as usize)));
        assert!(final_state.unreffed.contains(&(INFO_OP_1_PTR as usize)));
        assert!(final_state.unreffed.contains(&(INFO_OP_2_PTR as usize)));
        assert!(final_state.unreffed.contains(&(INFO_OP_3_PTR as usize)));
    }
}
