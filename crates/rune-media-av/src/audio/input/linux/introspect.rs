//! PulseAudio / PipeWire `libpulse.so.0` mainloop introspection for Linux audio input: the C ABI
//! layouts and runtime-`dlopen` function table, RAII guards for the mainloop, context, and
//! operation handles, and the bounded synchronous server-info / source-list query.

#![allow(unsafe_code)]

use super::super::linux_sources::{PulseQuery, PulseSourceRecord};
use crate::audio::linux::{DlHandle, PaSampleSpec, dlsym_fn};
use crate::audio::output_devices::{PulseSinkQuery, PulseSinkRecord};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::OnceLock;
use std::time::Duration;

/// Maximum channels in PulseAudio's `pa_channel_map` / `pa_cvolume` (`PA_CHANNELS_MAX = 32U`).
const PA_CHANNELS_MAX: usize = 32;
/// `PA_CONTEXT_NOAUTOSPAWN` (`pulse/def.h`): connect to an existing PulseAudio / PipeWire daemon
/// (including systemd socket activation) without legacy client-side `pulseaudio` daemon spawning.
const PA_CONTEXT_NOAUTOSPAWN: u32 = 0x1;
/// `pa_context_state_t` values from `pulse/def.h`.
pub(crate) const PA_CONTEXT_READY: c_int = 4;
pub(crate) const PA_CONTEXT_FAILED: c_int = 5;
pub(crate) const PA_CONTEXT_TERMINATED: c_int = 6;
/// `pa_operation_state_t` values from `pulse/def.h`.
pub(crate) const PA_OPERATION_RUNNING: c_int = 0;
pub(crate) const PA_OPERATION_CANCELLED: c_int = 2;

/// Bounded per-poll step passed to `pa_mainloop_prepare` (50 ms in microseconds).
const PA_POLL_STEP_US: c_int = 50_000;
/// Overall deadline for a synchronous PulseAudio introspection query so an unresponsive daemon
/// never wedges device enumeration.
const PA_INTROSPECT_TIMEOUT: Duration = Duration::from_secs(2);

/// C ABI layout of `pa_channel_map` (`pulse/channelmap.h`).
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)] // Full C ABI layout required for accurate field offsets in `PaServerInfo` / `PaSourceInfo`.
pub(crate) struct PaChannelMap {
    pub(crate) channels: u8,
    pub(crate) map: [c_int; PA_CHANNELS_MAX],
}

/// C ABI layout of `pa_cvolume` (`pulse/volume.h`).
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)] // Full C ABI layout required for accurate field offsets in `PaSourceInfo`.
pub(crate) struct PaCVolume {
    pub(crate) channels: u8,
    pub(crate) values: [u32; PA_CHANNELS_MAX],
}

/// C ABI layout of `pa_server_info` (`pulse/introspect.h`).
#[repr(C)]
#[allow(dead_code)] // C ABI layout read by pointer from `libpulse.so.0`; only `default_source_name` is read.
pub(crate) struct PaServerInfo {
    pub(crate) user_name: *const c_char,
    pub(crate) host_name: *const c_char,
    pub(crate) server_version: *const c_char,
    pub(crate) server_name: *const c_char,
    pub(crate) sample_spec: PaSampleSpec,
    pub(crate) default_sink_name: *const c_char,
    pub(crate) default_source_name: *const c_char,
    pub(crate) cookie: u32,
    pub(crate) channel_map: PaChannelMap,
}

/// C ABI prefix layout of `pa_source_info` (`pulse/introspect.h`) through `monitor_of_sink_name`.
///
/// PulseAudio allocates and owns the struct; callbacks only read fields through `*const PaSourceInfo`.
#[repr(C)]
#[allow(dead_code)] // C ABI prefix layout read by pointer from `libpulse.so.0`.
pub(crate) struct PaSourceInfo {
    pub(crate) name: *const c_char,
    pub(crate) index: u32,
    pub(crate) description: *const c_char,
    pub(crate) sample_spec: PaSampleSpec,
    pub(crate) channel_map: PaChannelMap,
    pub(crate) owner_module: u32,
    pub(crate) volume: PaCVolume,
    pub(crate) mute: c_int,
    pub(crate) monitor_of_sink: u32,
    pub(crate) monitor_of_sink_name: *const c_char,
}

pub(crate) type PaServerInfoCb =
    unsafe extern "C" fn(c: *mut c_void, info: *const PaServerInfo, userdata: *mut c_void);
/// C ABI prefix layout of `pa_sink_info` (`pulse/introspect.h`) through `sample_spec`.
///
/// PulseAudio allocates and owns the struct; callbacks only read fields through `*const PaSinkInfo`.
#[repr(C)]
#[allow(dead_code)] // C ABI prefix layout read by pointer from `libpulse.so.0`.
pub(crate) struct PaSinkInfo {
    pub(crate) name: *const c_char,
    pub(crate) index: u32,
    pub(crate) description: *const c_char,
    pub(crate) sample_spec: PaSampleSpec,
}

pub(crate) type PaSourceInfoCb = unsafe extern "C" fn(
    c: *mut c_void,
    info: *const PaSourceInfo,
    eol: c_int,
    userdata: *mut c_void,
);
pub(crate) type PaSinkInfoCb = unsafe extern "C" fn(
    c: *mut c_void,
    info: *const PaSinkInfo,
    eol: c_int,
    userdata: *mut c_void,
);

/// Resolved `libpulse.so.0` mainloop + introspection function table cached for process lifetime.
#[derive(Clone, Copy)]
pub(crate) struct PulseIntrospectFns {
    pub(crate) mainloop_new: unsafe extern "C" fn() -> *mut c_void,
    pub(crate) mainloop_free: unsafe extern "C" fn(m: *mut c_void),
    pub(crate) mainloop_get_api: unsafe extern "C" fn(m: *const c_void) -> *const c_void,
    pub(crate) mainloop_prepare: unsafe extern "C" fn(m: *mut c_void, timeout: c_int) -> c_int,
    pub(crate) mainloop_poll: unsafe extern "C" fn(m: *mut c_void) -> c_int,
    pub(crate) mainloop_dispatch: unsafe extern "C" fn(m: *mut c_void) -> c_int,
    pub(crate) context_new:
        unsafe extern "C" fn(mainloop: *const c_void, name: *const c_char) -> *mut c_void,
    pub(crate) context_connect: unsafe extern "C" fn(
        c: *mut c_void,
        server: *const c_char,
        flags: u32,
        api: *const c_void,
    ) -> c_int,
    pub(crate) context_get_state: unsafe extern "C" fn(c: *const c_void) -> c_int,
    pub(crate) context_disconnect: unsafe extern "C" fn(c: *mut c_void),
    pub(crate) context_unref: unsafe extern "C" fn(c: *mut c_void),
    pub(crate) context_get_server_info: unsafe extern "C" fn(
        c: *mut c_void,
        cb: PaServerInfoCb,
        userdata: *mut c_void,
    ) -> *mut c_void,
    pub(crate) context_get_source_info_list: unsafe extern "C" fn(
        c: *mut c_void,
        cb: PaSourceInfoCb,
        userdata: *mut c_void,
    ) -> *mut c_void,
    pub(crate) context_get_sink_info_list: unsafe extern "C" fn(
        c: *mut c_void,
        cb: PaSinkInfoCb,
        userdata: *mut c_void,
    ) -> *mut c_void,
    pub(crate) operation_get_state: unsafe extern "C" fn(o: *const c_void) -> c_int,
    pub(crate) operation_cancel: unsafe extern "C" fn(o: *mut c_void),
    pub(crate) operation_unref: unsafe extern "C" fn(o: *mut c_void),
}

static PULSE_INTROSPECT_API: OnceLock<Result<PulseIntrospectFns, String>> = OnceLock::new();

fn pulse_introspect_fns() -> Result<PulseIntrospectFns, String> {
    PULSE_INTROSPECT_API.get_or_init(load_pulse_introspect_api).clone()
}

fn load_pulse_introspect_api() -> Result<PulseIntrospectFns, String> {
    let lib = DlHandle::open(c"libpulse.so.0")?;
    let handle = lib.as_ptr();
    // SAFETY: `handle` was loaded from `libpulse.so.0` and each symbol matches its documented
    // PulseAudio C ABI signature in `pulse/mainloop.h`, `pulse/context.h`, `pulse/introspect.h`,
    // and `pulse/operation.h`.
    let api = unsafe {
        PulseIntrospectFns {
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
            context_get_sink_info_list: dlsym_fn(handle, c"pa_context_get_sink_info_list")?,
            operation_get_state: dlsym_fn(handle, c"pa_operation_get_state")?,
            operation_cancel: dlsym_fn(handle, c"pa_operation_cancel")?,
            operation_unref: dlsym_fn(handle, c"pa_operation_unref")?,
        }
    };
    lib.leak();
    Ok(api)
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum QueryMode {
    ServerOnly,
    Sources,
    Sinks,
}

#[derive(Default)]
struct IntrospectState {
    default_source: Option<String>,
    default_sink: Option<String>,
    sources: Vec<PulseSourceRecord>,
    sinks: Vec<PulseSinkRecord>,
    list_done: bool,
    list_failed: bool,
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
        state.default_sink = cstr_opt(srv.default_sink_name);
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
        // PulseAudio operations in `run_pulse_query`.
        let state = unsafe { &mut *(userdata.cast::<IntrospectState>()) };
        if eol < 0 {
            state.list_failed = true;
            state.list_done = true;
            return;
        }
        if eol > 0 {
            state.list_done = true;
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

unsafe extern "C" fn sink_info_cb(
    _ctx: *mut c_void,
    info: *const PaSinkInfo,
    eol: c_int,
    userdata: *mut c_void,
) {
    if userdata.is_null() {
        return;
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `userdata` points to the heap-allocated `IntrospectState` that outlives all
        // PulseAudio operations in `run_pulse_query`.
        let state = unsafe { &mut *(userdata.cast::<IntrospectState>()) };
        if eol < 0 {
            state.list_failed = true;
            state.list_done = true;
            return;
        }
        if eol > 0 {
            state.list_done = true;
            return;
        }
        if info.is_null() {
            return;
        }
        // SAFETY: PulseAudio guarantees `info` is valid for the duration of this callback when
        // `eol == 0` and `info` is non-null.
        let sink = unsafe { &*info };
        let Some(name) = cstr_opt(sink.name) else {
            return;
        };
        state.sinks.push(PulseSinkRecord {
            name,
            description: cstr_opt(sink.description),
            channels: u16::from(sink.sample_spec.channels),
            sample_rate: sink.sample_spec.rate,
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

fn run_pulse_query(
    api: PulseIntrospectFns,
    mode: QueryMode,
    timeout: Duration,
) -> Result<IntrospectState, String> {
    let mut state = Box::new(IntrospectState::default());
    let state_ptr = (&raw mut *state).cast::<c_void>();
    let kind_label = match mode {
        QueryMode::Sinks => "sink",
        QueryMode::ServerOnly | QueryMode::Sources => "source",
    };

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
        // remains valid until after `op_list`, `op_server`, `context`, and `mainloop` drop.
        let op_server = PaOpGuard::from_raw(api, unsafe {
            (api.context_get_server_info)(context.ptr, server_info_cb, state_ptr)
        });
        let op_list = match mode {
            QueryMode::ServerOnly => None,
            QueryMode::Sources => {
                // SAFETY: `context.ptr` is `PA_CONTEXT_READY` and `state_ptr` outlives this op.
                let raw = unsafe {
                    (api.context_get_source_info_list)(context.ptr, source_info_cb, state_ptr)
                };
                let Some(op) = PaOpGuard::from_raw(api, raw) else {
                    return Err("pa_context_get_source_info_list returned NULL".to_owned());
                };
                Some(op)
            }
            QueryMode::Sinks => {
                // SAFETY: `context.ptr` is `PA_CONTEXT_READY` and `state_ptr` outlives this op.
                let raw = unsafe {
                    (api.context_get_sink_info_list)(context.ptr, sink_info_cb, state_ptr)
                };
                let Some(op) = PaOpGuard::from_raw(api, raw) else {
                    return Err("pa_context_get_sink_info_list returned NULL".to_owned());
                };
                Some(op)
            }
        };

        loop {
            let server_running = op_server.as_ref().is_some_and(|op| {
                // SAFETY: `op.ptr` is a live `pa_operation` on this thread.
                unsafe { (api.operation_get_state)(op.ptr) == PA_OPERATION_RUNNING }
            });
            let list_running = op_list.as_ref().is_some_and(|op| {
                // SAFETY: `op.ptr` is a live `pa_operation` on this thread.
                unsafe { (api.operation_get_state)(op.ptr) == PA_OPERATION_RUNNING }
            });
            if !server_running && !list_running {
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

        let list_cancelled = op_list.as_ref().is_some_and(|op| {
            // SAFETY: `op.ptr` is a live `pa_operation` on this thread.
            unsafe { (api.operation_get_state)(op.ptr) == PA_OPERATION_CANCELLED }
        });
        if list_cancelled {
            Err(format!("PulseAudio {kind_label} enumeration was cancelled"))
        } else {
            Ok(())
        }
    };

    query_res?;
    if mode != QueryMode::ServerOnly && (state.list_failed || !state.list_done) {
        return Err(format!("PulseAudio {kind_label} enumeration failed"));
    }
    Ok(*state)
}

pub(crate) fn query_pulse_with_api(
    api: PulseIntrospectFns,
    include_sources: bool,
    timeout: Duration,
) -> Result<PulseQuery, String> {
    let mode = if include_sources { QueryMode::Sources } else { QueryMode::ServerOnly };
    let state = run_pulse_query(api, mode, timeout)?;
    Ok(PulseQuery {
        default_source: state.default_source,
        sources: state.sources,
    })
}

pub(super) fn query_pulse_sources() -> Result<PulseQuery, String> {
    let api = pulse_introspect_fns()?;
    query_pulse_with_api(api, true, PA_INTROSPECT_TIMEOUT)
}

pub(in crate::audio) fn query_pulse_sinks() -> Result<PulseSinkQuery, String> {
    let api = pulse_introspect_fns()?;
    let state = run_pulse_query(api, QueryMode::Sinks, PA_INTROSPECT_TIMEOUT)?;
    Ok(PulseSinkQuery {
        default_sink: state.default_sink,
        sinks: state.sinks,
    })
}

pub(super) fn query_pulse_default_source() -> Option<String> {
    let api = pulse_introspect_fns().ok()?;
    query_pulse_with_api(api, false, PA_INTROSPECT_TIMEOUT)
        .ok()
        .and_then(|q| q.default_source)
}
