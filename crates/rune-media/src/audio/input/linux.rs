//! Linux runtime-`dlopen` audio input device enumeration (PulseAudio / PipeWire `libpulse.so.0`
//! introspection with ALSA `snd_device_name_hint` fallback) and live `f32` PCM capture
//! (PulseAudio `PA_STREAM_RECORD` with ALSA `SND_PCM_STREAM_CAPTURE` fallback). Shares the
//! process-wide `PulseFns` and `AlsaFns` tables in `crate::audio::linux`.

#![allow(unsafe_code)]

use super::linux_sources::{
    AlsaHintRecord, PulseOpenError, PulseQuery, PulseSourceRecord, build_alsa_devices,
    classify_open_failure, pulse_device_param, resolved_pulse_device_id, select_linux_devices,
};
use super::ring::decode_f32_le_into;
use super::{AudioInputDevice, AudioInputError, SharedInput};
use crate::audio::linux::{
    AlsaFns, PA_SAMPLE_FLOAT32LE, PA_STREAM_RECORD, PaBufferAttr, PaSampleSpec, PulseFns,
    SND_PCM_ACCESS_RW_INTERLEAVED, SND_PCM_FORMAT_FLOAT_LE, SND_PCM_STREAM_CAPTURE, alsa_error,
    alsa_fns, dlopen_library, dlsym_fn, pa_error, pulse_fns, sanitize_c_string,
};
use std::ffi::{CStr, c_char, c_int, c_uint, c_ulong, c_void};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

const ALSA_CAPTURE_LATENCY_US: c_uint = 40_000;

/// Maximum channels in PulseAudio's `pa_channel_map` / `pa_cvolume` (`PA_CHANNELS_MAX = 32U`).
const PA_CHANNELS_MAX: usize = 32;
/// `PA_CONTEXT_NOAUTOSPAWN` (`pulse/def.h`): connect to an existing PulseAudio / PipeWire daemon
/// (including systemd socket activation) without legacy client-side `pulseaudio` daemon spawning.
const PA_CONTEXT_NOAUTOSPAWN: u32 = 0x1;
/// `pa_context_state_t` values from `pulse/def.h`.
pub(super) const PA_CONTEXT_READY: c_int = 4;
pub(super) const PA_CONTEXT_FAILED: c_int = 5;
pub(super) const PA_CONTEXT_TERMINATED: c_int = 6;
/// `pa_operation_state_t` values from `pulse/def.h`.
pub(super) const PA_OPERATION_RUNNING: c_int = 0;
pub(super) const PA_OPERATION_CANCELLED: c_int = 2;

/// Bounded per-poll step passed to `pa_mainloop_prepare` (50 ms in microseconds).
const PA_POLL_STEP_US: c_int = 50_000;
/// Overall deadline for a synchronous PulseAudio introspection query so an unresponsive daemon
/// never wedges device enumeration.
const PA_INTROSPECT_TIMEOUT: Duration = Duration::from_secs(2);

/// C ABI layout of `pa_channel_map` (`pulse/channelmap.h`).
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)] // Full C ABI layout required for accurate field offsets in `PaServerInfo` / `PaSourceInfo`.
pub(super) struct PaChannelMap {
    pub(super) channels: u8,
    pub(super) map: [c_int; PA_CHANNELS_MAX],
}

/// C ABI layout of `pa_cvolume` (`pulse/volume.h`).
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)] // Full C ABI layout required for accurate field offsets in `PaSourceInfo`.
pub(super) struct PaCVolume {
    pub(super) channels: u8,
    pub(super) values: [u32; PA_CHANNELS_MAX],
}

/// C ABI layout of `pa_server_info` (`pulse/introspect.h`).
#[repr(C)]
#[allow(dead_code)] // C ABI layout read by pointer from `libpulse.so.0`; only `default_source_name` is read.
pub(super) struct PaServerInfo {
    pub(super) user_name: *const c_char,
    pub(super) host_name: *const c_char,
    pub(super) server_version: *const c_char,
    pub(super) server_name: *const c_char,
    pub(super) sample_spec: PaSampleSpec,
    pub(super) default_sink_name: *const c_char,
    pub(super) default_source_name: *const c_char,
    pub(super) cookie: u32,
    pub(super) channel_map: PaChannelMap,
}

/// C ABI prefix layout of `pa_source_info` (`pulse/introspect.h`) through `monitor_of_sink_name`.
///
/// PulseAudio allocates and owns the struct; callbacks only read fields through `*const PaSourceInfo`.
#[repr(C)]
#[allow(dead_code)] // C ABI prefix layout read by pointer from `libpulse.so.0`.
pub(super) struct PaSourceInfo {
    pub(super) name: *const c_char,
    pub(super) index: u32,
    pub(super) description: *const c_char,
    pub(super) sample_spec: PaSampleSpec,
    pub(super) channel_map: PaChannelMap,
    pub(super) owner_module: u32,
    pub(super) volume: PaCVolume,
    pub(super) mute: c_int,
    pub(super) monitor_of_sink: u32,
    pub(super) monitor_of_sink_name: *const c_char,
}

pub(super) type PaServerInfoCb =
    unsafe extern "C" fn(c: *mut c_void, info: *const PaServerInfo, userdata: *mut c_void);
pub(super) type PaSourceInfoCb = unsafe extern "C" fn(
    c: *mut c_void,
    info: *const PaSourceInfo,
    eol: c_int,
    userdata: *mut c_void,
);

/// Resolved `libpulse.so.0` mainloop + introspection function table cached for process lifetime.
#[derive(Clone, Copy)]
pub(super) struct PulseIntrospectFns {
    pub(super) mainloop_new: unsafe extern "C" fn() -> *mut c_void,
    pub(super) mainloop_free: unsafe extern "C" fn(m: *mut c_void),
    pub(super) mainloop_get_api: unsafe extern "C" fn(m: *const c_void) -> *const c_void,
    pub(super) mainloop_prepare: unsafe extern "C" fn(m: *mut c_void, timeout: c_int) -> c_int,
    pub(super) mainloop_poll: unsafe extern "C" fn(m: *mut c_void) -> c_int,
    pub(super) mainloop_dispatch: unsafe extern "C" fn(m: *mut c_void) -> c_int,
    pub(super) context_new:
        unsafe extern "C" fn(mainloop: *const c_void, name: *const c_char) -> *mut c_void,
    pub(super) context_connect: unsafe extern "C" fn(
        c: *mut c_void,
        server: *const c_char,
        flags: u32,
        api: *const c_void,
    ) -> c_int,
    pub(super) context_get_state: unsafe extern "C" fn(c: *const c_void) -> c_int,
    pub(super) context_disconnect: unsafe extern "C" fn(c: *mut c_void),
    pub(super) context_unref: unsafe extern "C" fn(c: *mut c_void),
    pub(super) context_get_server_info: unsafe extern "C" fn(
        c: *mut c_void,
        cb: PaServerInfoCb,
        userdata: *mut c_void,
    ) -> *mut c_void,
    pub(super) context_get_source_info_list: unsafe extern "C" fn(
        c: *mut c_void,
        cb: PaSourceInfoCb,
        userdata: *mut c_void,
    ) -> *mut c_void,
    pub(super) operation_get_state: unsafe extern "C" fn(o: *const c_void) -> c_int,
    pub(super) operation_cancel: unsafe extern "C" fn(o: *mut c_void),
    pub(super) operation_unref: unsafe extern "C" fn(o: *mut c_void),
}

static PULSE_INTROSPECT_API: OnceLock<Result<PulseIntrospectFns, String>> = OnceLock::new();

fn pulse_introspect_fns() -> Result<PulseIntrospectFns, String> {
    PULSE_INTROSPECT_API.get_or_init(load_pulse_introspect_api).clone()
}

fn load_pulse_introspect_api() -> Result<PulseIntrospectFns, String> {
    let handle = dlopen_library(c"libpulse.so.0")?;
    // SAFETY: `handle` was loaded from `libpulse.so.0` and each symbol matches its documented
    // PulseAudio C ABI signature in `pulse/mainloop.h`, `pulse/context.h`, `pulse/introspect.h`,
    // and `pulse/operation.h`.
    unsafe {
        Ok(PulseIntrospectFns {
            mainloop_new: dlsym_fn(handle, c"pa_mainloop_new")?,
            mainloop_free: dlsym_fn(handle, c"pa_mainloop_free")?,
            mainloop_get_api: dlsym_fn(handle, c"pa_mainloop_get_api")?,
            mainloop_prepare: dlsym_fn(handle, c"pa_mainloop_prepare")?,
            mainloop_poll: dlsym_fn(handle, c"pa_mainloop_poll")?,
            mainloop_dispatch: dlsym_fn(handle, c"pa_mainloop_dispatch")?,
            context_new: dlsym_fn(handle, c"pa_context_new")?,
            context_connect: dlsym_fn(handle, c"pa_context_connect")?,
            context_get_state: dlsym_fn(handle, c"pa_context_get_state")?,
            context_disconnect: dlsym_fn(handle, c"pa_context_disconnect")?,
            context_unref: dlsym_fn(handle, c"pa_context_unref")?,
            context_get_server_info: dlsym_fn(handle, c"pa_context_get_server_info")?,
            context_get_source_info_list: dlsym_fn(handle, c"pa_context_get_source_info_list")?,
            operation_get_state: dlsym_fn(handle, c"pa_operation_get_state")?,
            operation_cancel: dlsym_fn(handle, c"pa_operation_cancel")?,
            operation_unref: dlsym_fn(handle, c"pa_operation_unref")?,
        })
    }
}

struct PaMainloopGuard {
    api: PulseIntrospectFns,
    ptr: *mut c_void,
}

impl PaMainloopGuard {
    fn new(api: PulseIntrospectFns) -> Result<Self, String> {
        // SAFETY: Allocates a fresh `pa_mainloop` owned exclusively by this guard.
        let ptr = unsafe { (api.mainloop_new)() };
        if ptr.is_null() {
            return Err("pa_mainloop_new returned NULL".to_owned());
        }
        Ok(Self { api, ptr })
    }

    fn api_ptr(&self) -> Result<*const c_void, String> {
        // SAFETY: `self.ptr` is a live `pa_mainloop`.
        let ml_api = unsafe { (self.api.mainloop_get_api)(self.ptr) };
        if ml_api.is_null() {
            return Err("pa_mainloop_get_api returned NULL".to_owned());
        }
        Ok(ml_api)
    }
}

impl Drop for PaMainloopGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` came from `pa_mainloop_new` and is freed once here.
            unsafe { (self.api.mainloop_free)(self.ptr) };
            self.ptr = std::ptr::null_mut();
        }
    }
}

struct PaContextGuard {
    api: PulseIntrospectFns,
    ptr: *mut c_void,
    connected: bool,
}

impl PaContextGuard {
    fn new(api: PulseIntrospectFns, ml_api: *const c_void) -> Result<Self, String> {
        // SAFETY: `ml_api` outlives this context because `PaMainloopGuard` is declared before it.
        let ptr = unsafe { (api.context_new)(ml_api, c"Rune".as_ptr()) };
        if ptr.is_null() {
            return Err("pa_context_new returned NULL".to_owned());
        }
        Ok(Self { api, ptr, connected: false })
    }

    fn connect(&mut self) -> Result<(), String> {
        // SAFETY: `self.ptr` is a live unconnected `pa_context`.
        let rc = unsafe {
            (self.api.context_connect)(
                self.ptr,
                std::ptr::null(),
                PA_CONTEXT_NOAUTOSPAWN,
                std::ptr::null(),
            )
        };
        if rc < 0 {
            return Err(pa_failed("pa_context_connect", rc));
        }
        self.connected = true;
        Ok(())
    }
}

impl Drop for PaContextGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` came from `pa_context_new`; disconnect if connected then unref.
            unsafe {
                if self.connected {
                    (self.api.context_disconnect)(self.ptr);
                }
                (self.api.context_unref)(self.ptr);
            }
            self.ptr = std::ptr::null_mut();
        }
    }
}

struct PaOpGuard {
    api: PulseIntrospectFns,
    ptr: *mut c_void,
}

impl PaOpGuard {
    fn from_raw(api: PulseIntrospectFns, ptr: *mut c_void) -> Option<Self> {
        (!ptr.is_null()).then_some(Self { api, ptr })
    }
}

impl Drop for PaOpGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` is a live `pa_operation` owned by this guard.
            unsafe {
                if (self.api.operation_get_state)(self.ptr) == PA_OPERATION_RUNNING {
                    (self.api.operation_cancel)(self.ptr);
                }
                (self.api.operation_unref)(self.ptr);
            }
            self.ptr = std::ptr::null_mut();
        }
    }
}

#[derive(Default)]
struct IntrospectState {
    default_source: Option<String>,
    sources: Vec<PulseSourceRecord>,
    sources_done: bool,
    source_failed: bool,
}

fn cstr_opt(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: Caller passes a valid NUL-terminated C string pointer from PulseAudio.
    let text = unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned();
    (!text.is_empty()).then_some(text)
}

unsafe extern "C" fn server_info_cb(
    _ctx: *mut c_void,
    info: *const PaServerInfo,
    userdata: *mut c_void,
) {
    if userdata.is_null() || info.is_null() {
        return;
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `userdata` points to the heap-allocated `IntrospectState` that outlives all
        // PulseAudio operations in `query_pulse_with_api`.
        let state = unsafe { &mut *(userdata.cast::<IntrospectState>()) };
        // SAFETY: PulseAudio guarantees `info` is valid for the duration of this callback.
        let srv = unsafe { &*info };
        state.default_source = cstr_opt(srv.default_source_name);
    }))
    .ok();
}

unsafe extern "C" fn source_info_cb(
    _ctx: *mut c_void,
    info: *const PaSourceInfo,
    eol: c_int,
    userdata: *mut c_void,
) {
    if userdata.is_null() {
        return;
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `userdata` points to the heap-allocated `IntrospectState` that outlives all
        // PulseAudio operations in `query_pulse_with_api`.
        let state = unsafe { &mut *(userdata.cast::<IntrospectState>()) };
        if eol < 0 {
            state.source_failed = true;
            state.sources_done = true;
            return;
        }
        if eol > 0 {
            state.sources_done = true;
            return;
        }
        if info.is_null() {
            return;
        }
        // SAFETY: PulseAudio guarantees `info` is valid for the duration of this callback when
        // `eol == 0` and `info` is non-null.
        let src = unsafe { &*info };
        let Some(name) = cstr_opt(src.name) else {
            return;
        };
        state.sources.push(PulseSourceRecord {
            name,
            description: cstr_opt(src.description),
            channels: u16::from(src.sample_spec.channels),
            sample_rate: src.sample_spec.rate,
            monitor_of_sink: src.monitor_of_sink,
            monitor_of_sink_name: cstr_opt(src.monitor_of_sink_name),
        });
    }))
    .ok();
}

fn pump_mainloop_once(
    api: PulseIntrospectFns,
    mainloop: *mut c_void,
    timeout_us: c_int,
) -> Result<(), String> {
    // SAFETY: `mainloop` is a live `pa_mainloop` owned exclusively by this thread.
    let rc = unsafe { (api.mainloop_prepare)(mainloop, timeout_us) };
    if rc < 0 {
        return Err(pa_failed("pa_mainloop_prepare", rc));
    }
    // SAFETY: `mainloop_prepare` succeeded; waits up to `timeout_us` for I/O readiness.
    let rc = unsafe { (api.mainloop_poll)(mainloop) };
    if rc < 0 {
        return Err(pa_failed("pa_mainloop_poll", rc));
    }
    // SAFETY: `mainloop_poll` succeeded; dispatches pending callbacks on this thread.
    let rc = unsafe { (api.mainloop_dispatch)(mainloop) };
    if rc < 0 {
        return Err(pa_failed("pa_mainloop_dispatch", rc));
    }
    Ok(())
}

/// The error text for a PulseAudio call that returned a negative `rc`, kept out of line so the
/// mainloop pump's hot path stays small.
#[cold]
#[inline(never)]
fn pa_failed(call: &str, rc: c_int) -> String {
    format!("{call} failed ({rc})")
}

pub(super) fn query_pulse_with_api(
    api: PulseIntrospectFns,
    include_sources: bool,
    timeout: Duration,
) -> Result<PulseQuery, String> {
    let mut state = Box::new(IntrospectState::default());
    let state_ptr = (&raw mut *state).cast::<c_void>();

    let query_res = {
        let mainloop = PaMainloopGuard::new(api)?;
        let ml_api = mainloop.api_ptr()?;
        let mut context = PaContextGuard::new(api, ml_api)?;
        context.connect()?;

        let deadline = rune_core::time::now() + timeout;
        loop {
            // SAFETY: `context.ptr` is live on this thread.
            let st = unsafe { (api.context_get_state)(context.ptr) };
            if st == PA_CONTEXT_READY {
                break;
            }
            if st == PA_CONTEXT_FAILED || st == PA_CONTEXT_TERMINATED {
                return Err(format!("PulseAudio context failed to connect (state {st})"));
            }
            if rune_core::time::now() >= deadline {
                return Err("PulseAudio context connection timed out".to_owned());
            }
            pump_mainloop_once(api, mainloop.ptr, PA_POLL_STEP_US)?;
        }

        // SAFETY: `context.ptr` is `PA_CONTEXT_READY`; `state_ptr` lives in the outer scope so it
        // remains valid until after `op_sources`, `op_server`, `context`, and `mainloop` drop.
        let op_server = PaOpGuard::from_raw(api, unsafe {
            (api.context_get_server_info)(context.ptr, server_info_cb, state_ptr)
        });
        let op_sources = if include_sources {
            // SAFETY: `context.ptr` is `PA_CONTEXT_READY` and `state_ptr` outlives this op.
            let raw = unsafe {
                (api.context_get_source_info_list)(context.ptr, source_info_cb, state_ptr)
            };
            let Some(op) = PaOpGuard::from_raw(api, raw) else {
                return Err("pa_context_get_source_info_list returned NULL".to_owned());
            };
            Some(op)
        } else {
            None
        };

        loop {
            let server_running = op_server.as_ref().is_some_and(|op| {
                // SAFETY: `op.ptr` is a live `pa_operation` on this thread.
                unsafe { (api.operation_get_state)(op.ptr) == PA_OPERATION_RUNNING }
            });
            let sources_running = op_sources.as_ref().is_some_and(|op| {
                // SAFETY: `op.ptr` is a live `pa_operation` on this thread.
                unsafe { (api.operation_get_state)(op.ptr) == PA_OPERATION_RUNNING }
            });
            if !server_running && !sources_running {
                break;
            }
            // SAFETY: `context.ptr` is live on this thread.
            let st = unsafe { (api.context_get_state)(context.ptr) };
            if st == PA_CONTEXT_FAILED || st == PA_CONTEXT_TERMINATED {
                return Err(format!(
                    "PulseAudio context disconnected during query (state {st})"
                ));
            }
            if rune_core::time::now() >= deadline {
                return Err("PulseAudio introspection timed out".to_owned());
            }
            pump_mainloop_once(api, mainloop.ptr, PA_POLL_STEP_US)?;
        }

        let sources_cancelled = op_sources.as_ref().is_some_and(|op| {
            // SAFETY: `op.ptr` is a live `pa_operation` on this thread.
            unsafe { (api.operation_get_state)(op.ptr) == PA_OPERATION_CANCELLED }
        });
        if sources_cancelled {
            Err("PulseAudio source enumeration was cancelled".to_owned())
        } else {
            Ok(())
        }
    };

    query_res?;
    if include_sources && (state.source_failed || !state.sources_done) {
        return Err("PulseAudio source enumeration failed".to_owned());
    }
    Ok(PulseQuery {
        default_source: state.default_source,
        sources: state.sources,
    })
}

fn query_pulse_sources() -> Result<PulseQuery, String> {
    let api = pulse_introspect_fns()?;
    query_pulse_with_api(api, true, PA_INTROSPECT_TIMEOUT)
}

fn query_pulse_default_source() -> Option<String> {
    let api = pulse_introspect_fns().ok()?;
    query_pulse_with_api(api, false, PA_INTROSPECT_TIMEOUT)
        .ok()
        .and_then(|q| q.default_source)
}

fn read_hint_string(
    get_hint: unsafe extern "C" fn(*const c_void, *const c_char) -> *mut c_char,
    hint: *const c_void,
    field: &CStr,
) -> Option<String> {
    // SAFETY: `hint` is a valid ALSA hint element; returned C string is freed via `libc::free`.
    let ptr = unsafe { get_hint(hint, field.as_ptr()) };
    if ptr.is_null() {
        return None;
    }
    // SAFETY: `ptr` is non-null and NUL-terminated.
    let text = unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned();
    // SAFETY: ALSA documents `snd_device_name_get_hint` strings must be freed with `free(3)`.
    unsafe { libc::free(ptr.cast::<c_void>()) };
    Some(text)
}

fn list_alsa_devices() -> Vec<AudioInputDevice> {
    let Ok(api) = alsa_fns() else {
        return Vec::new();
    };
    let (Some(name_hint), Some(free_hint), Some(get_hint)) =
        (api.device_name_hint, api.free_hint, api.get_hint)
    else {
        return Vec::new();
    };
    let mut hints: *mut *mut c_void = std::ptr::null_mut();
    // SAFETY: Queries ALSA PCM device hints across all cards (`-1`).
    let rc = unsafe { name_hint(-1, c"pcm".as_ptr(), &mut hints) };
    if rc != 0 || hints.is_null() {
        return Vec::new();
    }
    let mut records = Vec::new();
    let mut cursor = hints;
    // SAFETY: `hints` is a NULL-terminated array of opaque hint pointers.
    unsafe {
        while !(*cursor).is_null() {
            let hint = *cursor;
            cursor = cursor.add(1);
            let ioid = read_hint_string(get_hint, hint, c"IOID");
            let Some(name) = read_hint_string(get_hint, hint, c"NAME") else {
                continue;
            };
            let description = read_hint_string(get_hint, hint, c"DESC");
            records.push(AlsaHintRecord { name, description, ioid });
        }
        let _ = free_hint(hints);
    }
    build_alsa_devices(records)
}

pub(super) fn list_devices() -> Vec<AudioInputDevice> {
    select_linux_devices(query_pulse_sources(), list_alsa_devices)
}

pub(super) struct PlatformHandle {
    worker: Option<JoinHandle<()>>,
}

impl PlatformHandle {
    pub(super) fn stop(mut self) {
        if let Some(worker) = self.worker.take()
            && worker.thread().id() != std::thread::current().id()
        {
            worker.join().ok();
        }
    }
}

enum LinuxCapture {
    Pulse { api: PulseFns, handle: *mut c_void, channels: u16, sample_rate: u32 },
    Alsa { api: AlsaFns, handle: *mut c_void, channels: u16, sample_rate: u32 },
}

// SAFETY: The open stream handle is moved once into the dedicated capture worker thread.
unsafe impl Send for LinuxCapture {}

impl Drop for LinuxCapture {
    fn drop(&mut self) {
        match *self {
            Self::Pulse { api, handle, .. } => {
                // SAFETY: `handle` came from `pa_simple_new` and is freed once here.
                unsafe { (api.free)(handle) };
            }
            Self::Alsa { api, handle, .. } => {
                // SAFETY: `handle` came from `snd_pcm_open` and is closed once here.
                unsafe {
                    let _ = (api.close)(handle);
                }
            }
        }
    }
}

fn open_pulse(
    device_id: Option<&str>,
    sample_rate: u32,
    channels: u16,
) -> Result<LinuxCapture, PulseOpenError> {
    let api = pulse_fns().map_err(|message| PulseOpenError { code: 0, message })?;
    let app = sanitize_c_string("Rune", "Rune");
    let stream = sanitize_c_string("Audio Input", "Audio Input");
    let dev_cstr = pulse_device_param(device_id).map(|id| sanitize_c_string(&id, "default"));
    let dev_ptr = dev_cstr.as_ref().map_or(std::ptr::null(), |c| c.as_ptr());
    let ss = PaSampleSpec {
        format: PA_SAMPLE_FLOAT32LE,
        rate: sample_rate,
        channels: channels as u8,
    };
    let frag_frames = (sample_rate / 50).clamp(128, 2_048);
    let frag_bytes = frag_frames * u32::from(channels) * 4;
    let attr = PaBufferAttr {
        maxlength: u32::MAX,
        tlength: u32::MAX,
        prebuf: u32::MAX,
        minreq: u32::MAX,
        fragsize: frag_bytes,
    };
    let mut err: c_int = 0;
    // SAFETY: All C strings and structs remain valid across `pa_simple_new`.
    let handle = unsafe {
        (api.new)(
            std::ptr::null(),
            app.as_ptr(),
            PA_STREAM_RECORD,
            dev_ptr,
            stream.as_ptr(),
            &ss,
            std::ptr::null(),
            &attr,
            &mut err,
        )
    };
    if handle.is_null() {
        return Err(PulseOpenError {
            code: err,
            message: format!("pa_simple_new failed: {}", pa_error(api, err)),
        });
    }
    Ok(LinuxCapture::Pulse { api, handle, channels, sample_rate })
}

fn open_alsa(device_id: Option<&str>, sample_rate: u32, channels: u16) -> Result<LinuxCapture, String> {
    let api = alsa_fns()?;
    let dev = sanitize_c_string(device_id.unwrap_or("default"), "default");
    let mut handle: *mut c_void = std::ptr::null_mut();
    // SAFETY: Opens an ALSA PCM capture device by name.
    let rc = unsafe { (api.open)(&mut handle, dev.as_ptr(), SND_PCM_STREAM_CAPTURE, 0) };
    if rc < 0 || handle.is_null() {
        return Err(alsa_error(api, rc));
    }
    // SAFETY: Configures interleaved 32-bit float capture parameters on the open handle.
    let rc = unsafe {
        (api.set_params)(
            handle,
            SND_PCM_FORMAT_FLOAT_LE,
            SND_PCM_ACCESS_RW_INTERLEAVED,
            c_uint::from(channels),
            sample_rate,
            1,
            ALSA_CAPTURE_LATENCY_US,
        )
    };
    if rc < 0 {
        // SAFETY: `handle` was opened above and is closed once on parameter setup failure.
        unsafe {
            let _ = (api.close)(handle);
        }
        return Err(alsa_error(api, rc));
    }
    Ok(LinuxCapture::Alsa { api, handle, channels, sample_rate })
}

pub(super) fn open_stream(
    shared: &Arc<SharedInput>,
    device_id: Option<&str>,
    sample_rate: u32,
    channels: u16,
) -> Result<PlatformHandle, AudioInputError> {
    let (capture, resolved_id) = match open_pulse(device_id, sample_rate, channels) {
        Ok(c) => {
            let default_source = if pulse_device_param(device_id).is_none() {
                query_pulse_default_source()
            } else {
                None
            };
            let id = resolved_pulse_device_id(device_id, default_source.as_deref());
            (c, id)
        }
        Err(pulse_err) => match open_alsa(device_id, sample_rate, channels) {
            Ok(c) => (c, device_id.unwrap_or("default").to_owned()),
            Err(alsa_err) => {
                return Err(classify_open_failure(device_id, pulse_err, alsa_err));
            }
        },
    };
    shared.set_resolved_device_id(Some(resolved_id));

    let shared_thread = Arc::clone(shared);
    let worker = std::thread::Builder::new()
        .name("rune-audio-input".into())
        .spawn(move || capture.run(&shared_thread))
        .map_err(|e| AudioInputError::OpenFailed(format!("couldn't spawn audio input thread: {e}")))?;

    Ok(PlatformHandle { worker: Some(worker) })
}

impl LinuxCapture {
    fn run(self, shared: &SharedInput) {
        match &self {
            Self::Pulse { api, handle, channels, sample_rate } => {
                let frames = (*sample_rate as usize / 60).clamp(128, 1_024);
                let sample_count = frames * usize::from(*channels);
                let mut bytes = vec![0u8; sample_count * 4];
                let mut scratch = Vec::with_capacity(sample_count);
                while !shared.is_stopped() {
                    let mut err: c_int = 0;
                    // SAFETY: Reads `bytes.len()` bytes of `FLOAT32LE` PCM from the open stream.
                    let rc = unsafe { (api.read)(*handle, bytes.as_mut_ptr().cast::<c_void>(), bytes.len(), &mut err) };
                    if rc < 0 {
                        if !shared.is_stopped() {
                            shared.mark_device_lost(format!(
                                "PulseAudio capture read failed ({})",
                                pa_error(*api, err)
                            ));
                        }
                        break;
                    }
                    decode_f32_le_into(&bytes, &mut scratch);
                    shared.push_captured(&scratch);
                }
            }
            Self::Alsa { api, handle, channels, sample_rate } => {
                let frames = (*sample_rate as usize / 60).clamp(128, 1_024);
                let mut buf = vec![0.0f32; frames * usize::from(*channels)];
                while !shared.is_stopped() {
                    // SAFETY: Reads up to `frames` interleaved `f32` frames into `buf`.
                    let rc = unsafe { (api.readi)(*handle, buf.as_mut_ptr().cast::<c_void>(), frames as c_ulong) };
                    if rc < 0 {
                        // SAFETY: Attempts standard ALSA overrun recovery (`-EPIPE` / `-ESTRPIPE`).
                        let recovered = unsafe { (api.recover)(*handle, rc as c_int, 1) };
                        if recovered < 0 {
                            if !shared.is_stopped() {
                                shared.mark_device_lost(alsa_error(*api, recovered));
                            }
                            break;
                        }
                        continue;
                    }
                    let count = (rc as usize) * usize::from(*channels);
                    shared.push_captured(&buf[..count.min(buf.len())]);
                }
            }
        }
    }
}
