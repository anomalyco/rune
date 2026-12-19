//! Async PulseAudio (`libpulse.so.0`) `pa_stream` playback sink for pinned output devices.
//!
//! `pa_simple_new` cannot pass `PA_STREAM_DONT_MOVE`, so unplugging a pinned sink lets PulseAudio
//! or PipeWire silently migrate playback to another sink. This sink uses `pa_threaded_mainloop`
//! and `pa_stream` with `PA_STREAM_DONT_MOVE`, watching stream state, moved, and context state
//! callbacks so pinned streams emit [`SinkError::Lost`] (waking even a parked worker via
//! [`SinkWaker`]) instead of migrating.

#![allow(unsafe_code)]

use super::pulse::{
    PaBufferAttr, PaSampleSpec, PaStrerror, TARGET_LATENCY_MS, buffer_attr_with_latency,
    pa_format, pa_strerror, usec_to_frames,
};
use super::{DlHandle, dlsym_fn, dlsym_opt, sanitize_c_string};
use crate::audio::input::linux_sources::PA_ERR_NOENTITY;
use crate::audio::{AudioBackend, SinkDevice, SinkError, SinkWaker, ValidatedSpec};
use crate::lock::lock;
use rune_core::time::Instant;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering, fence};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::Duration;

const PA_CONTEXT_NOAUTOSPAWN: u32 = 0x1;
pub(super) const PA_CONTEXT_READY: c_int = 4;
const PA_CONTEXT_FAILED: c_int = 5;
const PA_CONTEXT_TERMINATED: c_int = 6;

const PA_STREAM_CREATING: c_int = 1;
pub(super) const PA_STREAM_READY: c_int = 2;
pub(super) const PA_STREAM_FAILED: c_int = 3;
const PA_STREAM_TERMINATED: c_int = 4;

const PA_STREAM_INTERPOLATE_TIMING: u32 = 0x0002;
const PA_STREAM_AUTO_TIMING_UPDATE: u32 = 0x0008;
pub(super) const PA_STREAM_DONT_MOVE: u32 = 0x0200;
const PA_STREAM_ADJUST_LATENCY: u32 = 0x2000;
const PA_PINNED_STREAM_FLAGS: u32 = PA_STREAM_INTERPOLATE_TIMING
    | PA_STREAM_AUTO_TIMING_UPDATE
    | PA_STREAM_DONT_MOVE
    | PA_STREAM_ADJUST_LATENCY;

const PA_SEEK_RELATIVE: c_int = 0;
const PA_OPERATION_RUNNING: c_int = 0;
const PA_OPERATION_DONE: c_int = 1;
const PA_OPERATION_CANCELLED: c_int = 2;
pub(super) const PA_ERR_NODATA: c_int = 16;

const PA_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const PA_OP_TIMEOUT: Duration = Duration::from_secs(1);
const PA_WAIT_STEP: Duration = Duration::from_millis(50);
const PA_FULL_PACE: Duration = Duration::from_millis(5);

pub(super) type PaContextNotifyCb = unsafe extern "C" fn(*mut c_void, *mut c_void);
pub(super) type PaStreamNotifyCb = unsafe extern "C" fn(*mut c_void, *mut c_void);
pub(super) type PaStreamRequestCb = unsafe extern "C" fn(*mut c_void, usize, *mut c_void);
pub(super) type PaStreamSuccessCb = unsafe extern "C" fn(*mut c_void, c_int, *mut c_void);
pub(super) type PaFreeCb = unsafe extern "C" fn(*mut c_void);

/// Resolved `libpulse.so.0` async mainloop and stream table cached for process lifetime.
#[derive(Clone, Copy)]
pub(super) struct PulseAsyncFns {
    pub(super) threaded_mainloop_new: unsafe extern "C" fn() -> *mut c_void,
    pub(super) threaded_mainloop_free: unsafe extern "C" fn(*mut c_void),
    pub(super) threaded_mainloop_start: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub(super) threaded_mainloop_stop: unsafe extern "C" fn(*mut c_void),
    pub(super) threaded_mainloop_lock: unsafe extern "C" fn(*mut c_void),
    pub(super) threaded_mainloop_unlock: unsafe extern "C" fn(*mut c_void),
    pub(super) threaded_mainloop_get_api: unsafe extern "C" fn(*mut c_void) -> *const c_void,
    pub(super) context_new: unsafe extern "C" fn(*const c_void, *const c_char) -> *mut c_void,
    pub(super) context_set_state_callback:
        unsafe extern "C" fn(*mut c_void, Option<PaContextNotifyCb>, *mut c_void),
    pub(super) context_connect:
        unsafe extern "C" fn(*mut c_void, *const c_char, u32, *const c_void) -> c_int,
    pub(super) context_get_state: unsafe extern "C" fn(*const c_void) -> c_int,
    pub(super) context_errno: unsafe extern "C" fn(*const c_void) -> c_int,
    pub(super) context_disconnect: unsafe extern "C" fn(*mut c_void),
    pub(super) context_unref: unsafe extern "C" fn(*mut c_void),
    pub(super) stream_new: unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        *const PaSampleSpec,
        *const c_void,
    ) -> *mut c_void,
    pub(super) stream_set_state_callback:
        unsafe extern "C" fn(*mut c_void, Option<PaStreamNotifyCb>, *mut c_void),
    pub(super) stream_set_moved_callback:
        unsafe extern "C" fn(*mut c_void, Option<PaStreamNotifyCb>, *mut c_void),
    pub(super) stream_set_write_callback:
        unsafe extern "C" fn(*mut c_void, Option<PaStreamRequestCb>, *mut c_void),
    pub(super) stream_connect_playback: unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        *const PaBufferAttr,
        u32,
        *const c_void,
        *mut c_void,
    ) -> c_int,
    pub(super) stream_get_state: unsafe extern "C" fn(*const c_void) -> c_int,
    pub(super) stream_get_device_name: unsafe extern "C" fn(*const c_void) -> *const c_char,
    pub(super) stream_writable_size: unsafe extern "C" fn(*const c_void) -> usize,
    pub(super) stream_write: unsafe extern "C" fn(
        *mut c_void,
        *const c_void,
        usize,
        Option<PaFreeCb>,
        i64,
        c_int,
    ) -> c_int,
    pub(super) stream_get_latency:
        unsafe extern "C" fn(*mut c_void, *mut u64, *mut c_int) -> c_int,
    pub(super) stream_flush:
        unsafe extern "C" fn(*mut c_void, Option<PaStreamSuccessCb>, *mut c_void) -> *mut c_void,
    pub(super) stream_disconnect: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub(super) stream_unref: unsafe extern "C" fn(*mut c_void),
    pub(super) operation_get_state: unsafe extern "C" fn(*const c_void) -> c_int,
    pub(super) operation_cancel: unsafe extern "C" fn(*mut c_void),
    pub(super) operation_unref: unsafe extern "C" fn(*mut c_void),
    pub(super) strerror: Option<PaStrerror>,
}

static PULSE_ASYNC_API: OnceLock<Result<PulseAsyncFns, String>> = OnceLock::new();

fn pulse_async_fns() -> Result<PulseAsyncFns, String> {
    PULSE_ASYNC_API.get_or_init(load_async_api).clone()
}

fn load_async_api() -> Result<PulseAsyncFns, String> {
    let lib = DlHandle::open(c"libpulse.so.0")?;
    let h = lib.as_ptr();
    // SAFETY: `h` was loaded from `libpulse.so.0` and each symbol matches its PulseAudio C ABI in
    // `pulse/thread-mainloop.h`, `pulse/context.h`, `pulse/stream.h`, `pulse/operation.h`, and
    // `pulse/error.h`.
    let api = unsafe {
        PulseAsyncFns {
            threaded_mainloop_new: dlsym_fn(h, c"pa_threaded_mainloop_new")?,
            threaded_mainloop_free: dlsym_fn(h, c"pa_threaded_mainloop_free")?,
            threaded_mainloop_start: dlsym_fn(h, c"pa_threaded_mainloop_start")?,
            threaded_mainloop_stop: dlsym_fn(h, c"pa_threaded_mainloop_stop")?,
            threaded_mainloop_lock: dlsym_fn(h, c"pa_threaded_mainloop_lock")?,
            threaded_mainloop_unlock: dlsym_fn(h, c"pa_threaded_mainloop_unlock")?,
            threaded_mainloop_get_api: dlsym_fn(h, c"pa_threaded_mainloop_get_api")?,
            context_new: dlsym_fn(h, c"pa_context_new")?,
            context_set_state_callback: dlsym_fn(h, c"pa_context_set_state_callback")?,
            context_connect: dlsym_fn(h, c"pa_context_connect")?,
            context_get_state: dlsym_fn(h, c"pa_context_get_state")?,
            context_errno: dlsym_fn(h, c"pa_context_errno")?,
            context_disconnect: dlsym_fn(h, c"pa_context_disconnect")?,
            context_unref: dlsym_fn(h, c"pa_context_unref")?,
            stream_new: dlsym_fn(h, c"pa_stream_new")?,
            stream_set_state_callback: dlsym_fn(h, c"pa_stream_set_state_callback")?,
            stream_set_moved_callback: dlsym_fn(h, c"pa_stream_set_moved_callback")?,
            stream_set_write_callback: dlsym_fn(h, c"pa_stream_set_write_callback")?,
            stream_connect_playback: dlsym_fn(h, c"pa_stream_connect_playback")?,
            stream_get_state: dlsym_fn(h, c"pa_stream_get_state")?,
            stream_get_device_name: dlsym_fn(h, c"pa_stream_get_device_name")?,
            stream_writable_size: dlsym_fn(h, c"pa_stream_writable_size")?,
            stream_write: dlsym_fn(h, c"pa_stream_write")?,
            stream_get_latency: dlsym_fn(h, c"pa_stream_get_latency")?,
            stream_flush: dlsym_fn(h, c"pa_stream_flush")?,
            stream_disconnect: dlsym_fn(h, c"pa_stream_disconnect")?,
            stream_unref: dlsym_fn(h, c"pa_stream_unref")?,
            operation_get_state: dlsym_fn(h, c"pa_operation_get_state")?,
            operation_cancel: dlsym_fn(h, c"pa_operation_cancel")?,
            operation_unref: dlsym_fn(h, c"pa_operation_unref")?,
            strerror: dlsym_opt(h, c"pa_strerror"),
        }
    };
    lib.leak();
    Ok(api)
}

#[derive(Default)]
struct PinnedInner {
    context_ready: bool,
    stream_ready: bool,
    flush_seq: u64,
    flush_ok: bool,
    lost: Option<(i32, String)>,
}

/// Shared callback state. Lock order: `pa_threaded_mainloop_lock` -> `mu` -> `SinkWaker`.
struct PinnedStreamState {
    api: PulseAsyncFns,
    pinned_id: String,
    lost: AtomicBool,
    wake_on_write: AtomicBool,
    waker: OnceLock<SinkWaker>,
    mu: Mutex<PinnedInner>,
    cv: Condvar,
}

impl PinnedStreamState {
    fn wake_worker(&self) {
        fence(Ordering::SeqCst);
        if let Some(waker) = self.waker.get() {
            waker.wake();
        }
    }

    fn mark_lost(&self, code: i32, reason: String) {
        lock(&self.mu).lost.get_or_insert((code, reason));
        self.lost.store(true, Ordering::Release);
        self.cv.notify_all();
        self.wake_worker();
    }
}

/// # Safety
/// If non-null, `ptr` must point to a valid NUL-terminated C string for this call.
unsafe fn cstr_to_string(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees `ptr` is non-null and NUL-terminated for this read.
    Some(unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned())
}

/// # Safety
/// If non-null, `userdata` must be a live `Arc<PinnedStreamState>` pointer from `Arc::into_raw`.
unsafe fn with_cb_state(userdata: *mut c_void, f: impl FnOnce(&PinnedStreamState)) {
    if userdata.is_null() {
        return;
    }
    let _res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: Caller guarantees `userdata` remains valid for the duration of this callback.
        f(unsafe { &*(userdata.cast::<PinnedStreamState>()) });
    }));
}

unsafe extern "C" fn context_state_cb(c: *mut c_void, userdata: *mut c_void) {
    if c.is_null() {
        return;
    }
    // SAFETY: `userdata` is owned until `Drop` clears callbacks and stops the mainloop thread.
    unsafe {
        with_cb_state(userdata, |state| {
            // SAFETY: `c` is a live `pa_context` under PulseAudio's mainloop lock.
            match (state.api.context_get_state)(c) {
                PA_CONTEXT_READY => {
                    lock(&state.mu).context_ready = true;
                    state.cv.notify_all();
                }
                PA_CONTEXT_FAILED | PA_CONTEXT_TERMINATED => {
                    // SAFETY: `c` is a live `pa_context` under PulseAudio's mainloop lock.
                    let code = (state.api.context_errno)(c);
                    state.mark_lost(code, pa_strerror(state.api.strerror, code));
                }
                _ => {}
            }
        });
    }
}

unsafe extern "C" fn stream_state_cb(s: *mut c_void, userdata: *mut c_void) {
    if s.is_null() {
        return;
    }
    // SAFETY: `userdata` is owned until `Drop` clears callbacks and stops the mainloop thread.
    unsafe {
        with_cb_state(userdata, |state| {
            // SAFETY: `s` is a live `pa_stream` under PulseAudio's mainloop lock.
            match (state.api.stream_get_state)(s) {
                PA_STREAM_READY => {
                    lock(&state.mu).stream_ready = true;
                    state.cv.notify_all();
                }
                PA_STREAM_FAILED | PA_STREAM_TERMINATED => {
                    state.mark_lost(0, format!("audio output device '{}' disconnected", state.pinned_id));
                }
                _ => {}
            }
        });
    }
}

unsafe extern "C" fn stream_moved_cb(s: *mut c_void, userdata: *mut c_void) {
    if s.is_null() {
        return;
    }
    // SAFETY: `userdata` is owned until `Drop` clears callbacks and stops the mainloop thread.
    unsafe {
        with_cb_state(userdata, |state| {
            // SAFETY: `s` is a live `pa_stream` under PulseAudio's mainloop lock.
            let moved_to = cstr_to_string((state.api.stream_get_device_name)(s));
            if moved_to.as_deref() != Some(state.pinned_id.as_str()) {
                let reason = match moved_to {
                    Some(dest) => format!("audio output device '{}' moved to '{dest}'", state.pinned_id),
                    None => format!("audio output device '{}' moved", state.pinned_id),
                };
                state.mark_lost(0, reason);
            }
        });
    }
}

unsafe extern "C" fn stream_write_cb(_s: *mut c_void, _nbytes: usize, userdata: *mut c_void) {
    // SAFETY: `userdata` is owned until `Drop` clears callbacks and stops the mainloop thread.
    unsafe {
        with_cb_state(userdata, |state| {
            if state.wake_on_write.load(Ordering::Acquire)
                && state.wake_on_write.swap(false, Ordering::AcqRel)
            {
                state.wake_worker();
            }
        });
    }
}

unsafe extern "C" fn flush_success_cb(_s: *mut c_void, success: c_int, userdata: *mut c_void) {
    // SAFETY: `userdata` is owned until `Drop` clears callbacks and stops the mainloop thread.
    unsafe {
        with_cb_state(userdata, |state| {
            let mut g = lock(&state.mu);
            g.flush_ok = success != 0;
            g.flush_seq = g.flush_seq.wrapping_add(1);
            drop(g);
            state.cv.notify_all();
        });
    }
}

struct MlLockGuard {
    unlock: unsafe extern "C" fn(*mut c_void),
    mainloop: *mut c_void,
}

impl Drop for MlLockGuard {
    fn drop(&mut self) {
        // SAFETY: Pairs with `pa_threaded_mainloop_lock` acquired in `PinnedPulseSink::lock_ml`.
        unsafe { (self.unlock)(self.mainloop) };
    }
}

/// Active async `pa_stream` playback stream pinned to a specific sink via `PA_STREAM_DONT_MOVE`.
pub(super) struct PinnedPulseSink {
    api: PulseAsyncFns,
    mainloop: *mut c_void,
    context: *mut c_void,
    stream: *mut c_void,
    connected: bool,
    started: bool,
    state: Arc<PinnedStreamState>,
    state_ptr: *const PinnedStreamState,
    sample_rate: u32,
    frame_bytes: usize,
    last_latency_usec: u64,
    last_full: bool,
}

// SAFETY: `PinnedPulseSink` owns its `pa_threaded_mainloop`, `pa_context`, and `pa_stream`
// exclusively and is driven only from the audio output's single worker thread after construction.
unsafe impl Send for PinnedPulseSink {}

impl Drop for PinnedPulseSink {
    fn drop(&mut self) {
        if !self.mainloop.is_null() {
            // SAFETY: Clears callbacks and unrefs PulseAudio handles under the mainloop lock
            // before stopping and freeing `self.mainloop`.
            unsafe {
                (self.api.threaded_mainloop_lock)(self.mainloop);
                if !self.stream.is_null() {
                    (self.api.stream_set_state_callback)(self.stream, None, ptr::null_mut());
                    (self.api.stream_set_moved_callback)(self.stream, None, ptr::null_mut());
                    (self.api.stream_set_write_callback)(self.stream, None, ptr::null_mut());
                    let st = (self.api.stream_get_state)(self.stream);
                    if st == PA_STREAM_READY || st == PA_STREAM_CREATING {
                        (self.api.stream_disconnect)(self.stream);
                    }
                    (self.api.stream_unref)(self.stream);
                    self.stream = ptr::null_mut();
                }
                if !self.context.is_null() {
                    (self.api.context_set_state_callback)(self.context, None, ptr::null_mut());
                    if self.connected {
                        (self.api.context_disconnect)(self.context);
                    }
                    (self.api.context_unref)(self.context);
                    self.context = ptr::null_mut();
                }
                (self.api.threaded_mainloop_unlock)(self.mainloop);
                if self.started {
                    (self.api.threaded_mainloop_stop)(self.mainloop);
                }
                (self.api.threaded_mainloop_free)(self.mainloop);
                self.mainloop = ptr::null_mut();
            }
        }
        if !self.state_ptr.is_null() {
            // SAFETY: All callbacks were cleared and the mainloop thread has stopped.
            unsafe { drop(Arc::from_raw(self.state_ptr)) };
            self.state_ptr = ptr::null();
        }
    }
}

pub(super) fn open_pinned(spec: &ValidatedSpec, pinned_id: &str) -> Result<PinnedPulseSink, (i32, String)> {
    let api = pulse_async_fns().map_err(|msg| (0, msg))?;
    PinnedPulseSink::open_with_api(api, spec, pinned_id)
}

impl PinnedPulseSink {
    pub(super) fn open_with_api(
        api: PulseAsyncFns,
        spec: &ValidatedSpec,
        pinned_id: &str,
    ) -> Result<Self, (i32, String)> {
        let app = sanitize_c_string(&spec.app_name, "Rune");
        let stream_name = sanitize_c_string(&spec.stream_name, "Audio");
        let dev_cstr = sanitize_c_string(pinned_id, "default");
        let ss = PaSampleSpec {
            format: pa_format(spec.format),
            rate: spec.sample_rate,
            channels: spec.channels as u8,
        };
        let attr = buffer_attr_with_latency(
            spec.sample_rate,
            spec.frame_bytes,
            spec.target_latency_ms(TARGET_LATENCY_MS),
        );
        let state = Arc::new(PinnedStreamState {
            api,
            pinned_id: pinned_id.to_owned(),
            lost: AtomicBool::new(false),
            wake_on_write: AtomicBool::new(false),
            waker: OnceLock::new(),
            mu: Mutex::new(PinnedInner::default()),
            cv: Condvar::new(),
        });
        let state_ptr = Arc::into_raw(state.clone());
        // SAFETY: Allocates a fresh `pa_threaded_mainloop` owned exclusively by `sink`.
        let mainloop = unsafe { (api.threaded_mainloop_new)() };
        if mainloop.is_null() {
            // SAFETY: Allocation failed so `state_ptr` was never passed to C.
            unsafe { drop(Arc::from_raw(state_ptr)) };
            return Err((0, "pa_threaded_mainloop_new returned NULL".to_owned()));
        }
        let mut sink = Self {
            api,
            mainloop,
            context: ptr::null_mut(),
            stream: ptr::null_mut(),
            connected: false,
            started: false,
            state,
            state_ptr,
            sample_rate: spec.sample_rate,
            frame_bytes: spec.frame_bytes,
            last_latency_usec: 0,
            last_full: false,
        };
        // SAFETY: `sink.mainloop` is live until `Drop`.
        let ml_api = unsafe { (api.threaded_mainloop_get_api)(sink.mainloop) };
        if ml_api.is_null() {
            return Err((0, "pa_threaded_mainloop_get_api returned NULL".to_owned()));
        }
        // SAFETY: `ml_api` outlives `context` and `app` is NUL-terminated.
        sink.context = unsafe { (api.context_new)(ml_api, app.as_ptr()) };
        if sink.context.is_null() {
            return Err((0, "pa_context_new returned NULL".to_owned()));
        }
        let ud = sink.state_ptr.cast_mut().cast::<c_void>();
        // SAFETY: Mainloop has not started; `ud` stays valid until `Drop` clears callbacks.
        unsafe { (api.context_set_state_callback)(sink.context, Some(context_state_cb), ud) };

        {
            let _ml = sink.lock_ml();
            // SAFETY: Mainloop lock is held and `sink.mainloop` is live.
            if unsafe { (api.threaded_mainloop_start)(sink.mainloop) } < 0 {
                return Err((0, "pa_threaded_mainloop_start failed".to_owned()));
            }
            sink.started = true;
            // SAFETY: Mainloop lock is held and `sink.context` is unconnected.
            let rc = unsafe {
                (api.context_connect)(sink.context, ptr::null(), PA_CONTEXT_NOAUTOSPAWN, ptr::null())
            };
            if rc < 0 {
                return Err(sink.open_errno_locked());
            }
            sink.connected = true;
        }

        let deadline = rune_core::time::now() + PA_CONNECT_TIMEOUT;
        sink.wait_until(deadline, |g| g.context_ready || g.lost.is_some())?;
        if let Some(err) = sink.take_open_error() {
            return Err(err);
        }

        {
            let _ml = sink.lock_ml();
            // SAFETY: Mainloop lock is held, `sink.context` is ready, and pointers are valid.
            sink.stream = unsafe { (api.stream_new)(sink.context, stream_name.as_ptr(), &ss, ptr::null()) };
            if sink.stream.is_null() {
                return Err(sink.open_errno_locked());
            }
            // SAFETY: Mainloop lock is held and `ud` stays valid until `Drop` clears callbacks.
            unsafe {
                (api.stream_set_state_callback)(sink.stream, Some(stream_state_cb), ud);
                (api.stream_set_moved_callback)(sink.stream, Some(stream_moved_cb), ud);
                (api.stream_set_write_callback)(sink.stream, Some(stream_write_cb), ud);
                let rc = (api.stream_connect_playback)(
                    sink.stream,
                    dev_cstr.as_ptr(),
                    &attr,
                    PA_PINNED_STREAM_FLAGS,
                    ptr::null(),
                    ptr::null_mut(),
                );
                if rc < 0 {
                    return Err(sink.open_errno_locked());
                }
            }
        }

        sink.wait_until(deadline, |g| g.stream_ready || g.lost.is_some())?;
        if let Some(err) = sink.take_open_error() {
            return Err(err);
        }
        let bound_name = {
            let _ml = sink.lock_ml();
            // SAFETY: Mainloop lock is held and `sink.stream` is `PA_STREAM_READY`.
            unsafe { cstr_to_string((api.stream_get_device_name)(sink.stream)) }
        };
        if let Some(bound) = bound_name
            && bound != pinned_id
        {
            return Err((
                PA_ERR_NOENTITY,
                format!("PulseAudio routed pinned stream to '{bound}' instead of '{pinned_id}'"),
            ));
        }
        if let Some(err) = sink.take_open_error() {
            return Err(err);
        }
        Ok(sink)
    }

    fn lock_ml(&self) -> MlLockGuard {
        // SAFETY: `self.mainloop` is live for the duration of the returned guard.
        unsafe { (self.api.threaded_mainloop_lock)(self.mainloop) };
        MlLockGuard { unlock: self.api.threaded_mainloop_unlock, mainloop: self.mainloop }
    }

    fn last_errno_locked(&self) -> i32 {
        if self.context.is_null() {
            return 0;
        }
        // SAFETY: Caller holds the mainloop lock and `self.context` is live.
        unsafe { (self.api.context_errno)(self.context) }
    }

    fn open_errno_locked(&self) -> (i32, String) {
        let code = self.last_errno_locked();
        (code, pa_strerror(self.api.strerror, code))
    }

    fn writable_locked(&self) -> Result<usize, i32> {
        // SAFETY: Caller holds the mainloop lock and `self.stream` is live.
        let writable = unsafe { (self.api.stream_writable_size)(self.stream) };
        if writable == usize::MAX { Err(self.last_errno_locked()) } else { Ok(writable) }
    }

    fn wait_until(&self, deadline: Instant, mut pred: impl FnMut(&PinnedInner) -> bool) -> Result<(), (i32, String)> {
        let mut g = lock(&self.state.mu);
        while !pred(&g) {
            let now = rune_core::time::now();
            if now >= deadline {
                return Err((0, "PulseAudio pinned stream connection timed out".to_owned()));
            }
            let wait_for = deadline.saturating_duration_since(now).min(PA_WAIT_STEP);
            let (guard, _) = self.state.cv.wait_timeout(g, wait_for).unwrap_or_else(PoisonError::into_inner);
            g = guard;
        }
        Ok(())
    }

    fn take_open_error(&self) -> Option<(i32, String)> {
        let (mut code, mut msg) = lock(&self.state.mu).lost.clone()?;
        if code == 0 && !self.context.is_null() {
            let _ml = self.lock_ml();
            let errno = self.last_errno_locked();
            if errno != 0 {
                code = errno;
                msg = pa_strerror(self.api.strerror, errno);
            }
        }
        Some((code, msg))
    }

    fn check_lost(&self) -> Result<(), SinkError> {
        if !self.state.lost.load(Ordering::Acquire) {
            return Ok(());
        }
        let reason = lock(&self.state.mu)
            .lost
            .as_ref()
            .map(|(_, msg)| msg.clone())
            .unwrap_or_else(|| format!("audio output device '{}' disconnected", self.state.pinned_id));
        Err(SinkError::Lost(reason))
    }

    fn lost_or_errno(&self, code: i32) -> SinkError {
        self.check_lost()
            .err()
            .unwrap_or_else(|| SinkError::Lost(pa_strerror(self.api.strerror, code)))
    }

    fn cancel_and_unref_op(&self, op: *mut c_void) -> c_int {
        let _ml = self.lock_ml();
        // SAFETY: Mainloop lock is held and `op` is owned exclusively by this call.
        unsafe {
            let state = (self.api.operation_get_state)(op);
            if state == PA_OPERATION_RUNNING {
                (self.api.operation_cancel)(op);
            }
            (self.api.operation_unref)(op);
            state
        }
    }

    pub(super) fn flush_with_timeout(&mut self, timeout: Duration) -> Result<(), SinkError> {
        self.check_lost()?;
        self.state.wake_on_write.store(false, Ordering::Release);
        let prev_seq = {
            let mut g = lock(&self.state.mu);
            g.flush_ok = false;
            g.flush_seq
        };
        let op_res = {
            let _ml = self.lock_ml();
            // SAFETY: Mainloop lock is held and `self.state_ptr` outlives the mainloop thread.
            let raw = unsafe {
                (self.api.stream_flush)(self.stream, Some(flush_success_cb), self.state_ptr.cast_mut().cast())
            };
            if raw.is_null() { Err(self.last_errno_locked()) } else { Ok(raw) }
        };
        let op = op_res.map_err(|code| self.lost_or_errno(code))?;
        let deadline = rune_core::time::now() + timeout;
        loop {
            if let Err(err) = self.check_lost() {
                self.cancel_and_unref_op(op);
                return Err(err);
            }
            let running = {
                let _ml = self.lock_ml();
                // SAFETY: Mainloop lock is held and `op` is owned by this call.
                unsafe { (self.api.operation_get_state)(op) == PA_OPERATION_RUNNING }
            };
            if !running || rune_core::time::now() >= deadline {
                break;
            }
            let wait_for = deadline.saturating_duration_since(rune_core::time::now()).min(PA_WAIT_STEP);
            let g = lock(&self.state.mu);
            if g.lost.is_none() && g.flush_seq == prev_seq {
                let _guard = self.state.cv.wait_timeout(g, wait_for).unwrap_or_else(PoisonError::into_inner);
            }
        }
        let op_state = self.cancel_and_unref_op(op);
        self.check_lost()?;
        let (completed, flush_ok) = {
            let g = lock(&self.state.mu);
            (g.flush_seq != prev_seq, g.flush_ok)
        };
        let msg = match op_state {
            PA_OPERATION_CANCELLED => "PulseAudio stream flush was cancelled".to_owned(),
            PA_OPERATION_RUNNING => "PulseAudio stream flush timed out".to_owned(),
            PA_OPERATION_DONE if completed && flush_ok => {
                self.last_latency_usec = 0;
                self.last_full = false;
                return Ok(());
            }
            _ => match completed.then(|| { let _ml = self.lock_ml(); self.last_errno_locked() }) {
                Some(c) if c != 0 => {
                    format!("PulseAudio stream flush failed: {}", pa_strerror(self.api.strerror, c))
                }
                _ => "PulseAudio stream flush failed".to_owned(),
            },
        };
        Err(SinkError::Lost(msg))
    }
}

impl SinkDevice for PinnedPulseSink {
    fn backend(&self) -> AudioBackend {
        AudioBackend::PulseAudio
    }

    fn set_waker(&mut self, waker: SinkWaker) {
        let installed = self.state.waker.get_or_init(|| waker);
        fence(Ordering::SeqCst);
        if self.state.lost.load(Ordering::Acquire) {
            installed.wake();
        }
    }

    fn poll_status(&mut self) -> Result<(), SinkError> {
        self.check_lost()
    }

    fn available_frames(&mut self) -> Result<Option<usize>, SinkError> {
        self.check_lost()?;
        if self.frame_bytes == 0 {
            return Err(SinkError::Lost("PulseAudio stream has zero frame stride".to_owned()));
        }
        let res = {
            let _ml = self.lock_ml();
            self.writable_locked().map(|writable| {
                let frames = writable / self.frame_bytes;
                if frames == 0 {
                    self.state.wake_on_write.store(true, Ordering::Release);
                }
                frames
            })
        };
        let frames = res.map_err(|code| self.lost_or_errno(code))?;
        self.check_lost()?;
        self.last_full = frames == 0;
        Ok(Some(frames))
    }

    fn write(&mut self, pcm: &[u8]) -> Result<usize, SinkError> {
        self.check_lost()?;
        if self.frame_bytes == 0 {
            return Err(SinkError::Lost("PulseAudio stream has zero frame stride".to_owned()));
        }
        let want_frames = pcm.len() / self.frame_bytes;
        if want_frames == 0 {
            return Ok(0);
        }
        let res = {
            let _ml = self.lock_ml();
            self.writable_locked().and_then(|writable| {
                let frames = want_frames.min(writable / self.frame_bytes);
                if frames == 0 {
                    self.state.wake_on_write.store(true, Ordering::Release);
                    return Ok((0, true));
                }
                let bytes = frames * self.frame_bytes;
                // SAFETY: Mainloop lock is held, `self.stream` is live, `pcm` covers `bytes`, and
                // `free_cb = None` copies synchronously before returning.
                let rc = unsafe {
                    (self.api.stream_write)(self.stream, pcm.as_ptr().cast(), bytes, None, 0, PA_SEEK_RELATIVE)
                };
                if rc < 0 {
                    return Err(self.last_errno_locked());
                }
                let full = writable.saturating_sub(bytes) < self.frame_bytes;
                if full {
                    self.state.wake_on_write.store(true, Ordering::Release);
                }
                Ok((frames, full))
            })
        };
        let (frames, full) = res.map_err(|code| self.lost_or_errno(code))?;
        self.check_lost()?;
        self.last_full = full;
        Ok(frames)
    }

    fn latency_frames(&mut self) -> Result<u64, SinkError> {
        self.check_lost()?;
        let res = {
            let _ml = self.lock_ml();
            let (mut usec, mut negative) = (0u64, 0 as c_int);
            // SAFETY: Mainloop lock is held, `self.stream` is live, and out-pointers are valid.
            let rc = unsafe { (self.api.stream_get_latency)(self.stream, &mut usec, &mut negative) };
            if rc == 0 {
                Ok(if negative != 0 { 0 } else { usec })
            } else {
                let code = self.last_errno_locked();
                if rc == -PA_ERR_NODATA || code == PA_ERR_NODATA { Ok(self.last_latency_usec) } else { Err(code) }
            }
        };
        let usec = res.map_err(|code| self.lost_or_errno(code))?;
        self.check_lost()?;
        self.last_latency_usec = usec;
        Ok(usec_to_frames(usec, self.sample_rate))
    }

    fn flush(&mut self) -> Result<(), SinkError> {
        self.flush_with_timeout(PA_OP_TIMEOUT)
    }

    fn resume(&mut self) -> Result<(), SinkError> {
        self.check_lost()
    }

    fn pace(&self) -> Duration {
        if self.last_full { PA_FULL_PACE } else { Duration::ZERO }
    }
}
