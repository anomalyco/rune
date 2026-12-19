//! PulseAudio simple API (`libpulse-simple.so.0`) backend, loaded at runtime with `dlopen`.
//! Also serves PipeWire desktops via `pipewire-pulse`.

#![allow(unsafe_code)]

use super::{DlHandle, dlsym_fn, dlsym_opt, sanitize_c_string};
use crate::audio::{AudioBackend, SampleFormat, SinkDevice, SinkError, ValidatedSpec};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::OnceLock;

/// `PA_STREAM_PLAYBACK` from `pulse/def.h`.
pub(super) const PA_STREAM_PLAYBACK: c_int = 1;
/// `PA_STREAM_RECORD` from `pulse/def.h`.
pub(in crate::audio) const PA_STREAM_RECORD: c_int = 2;
/// `PA_SAMPLE_S16LE` from `pulse/sample.h`.
pub(super) const PA_SAMPLE_S16LE: c_int = 3;
/// `PA_SAMPLE_FLOAT32LE` from `pulse/sample.h`.
pub(in crate::audio) const PA_SAMPLE_FLOAT32LE: c_int = 5;
/// `PA_USEC_INVALID` returned by `pa_simple_get_latency` on error.
pub(super) const PA_USEC_INVALID: u64 = u64::MAX;

/// Target PulseAudio server buffer length (~60 ms).
pub(super) const TARGET_LATENCY_MS: u64 = 60;
/// Target PulseAudio minimum request quantum (~10 ms).
const MINREQ_MS: u64 = 10;

/// C ABI layout of `pa_sample_spec` (`pulse/sample.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::audio) struct PaSampleSpec {
    pub(in crate::audio) format: c_int,
    pub(in crate::audio) rate: u32,
    pub(in crate::audio) channels: u8,
}

/// C ABI layout of `pa_buffer_attr` (`pulse/def.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::audio) struct PaBufferAttr {
    pub(in crate::audio) maxlength: u32,
    pub(in crate::audio) tlength: u32,
    pub(in crate::audio) prebuf: u32,
    pub(in crate::audio) minreq: u32,
    pub(in crate::audio) fragsize: u32,
}

pub(in crate::audio) type PaSimpleNew = unsafe extern "C" fn(
    server: *const c_char,
    name: *const c_char,
    dir: c_int,
    dev: *const c_char,
    stream_name: *const c_char,
    ss: *const PaSampleSpec,
    map: *const c_void,
    attr: *const PaBufferAttr,
    error: *mut c_int,
) -> *mut c_void;
pub(in crate::audio) type PaSimpleRead =
    unsafe extern "C" fn(s: *mut c_void, data: *mut c_void, bytes: usize, error: *mut c_int) -> c_int;
pub(in crate::audio) type PaSimpleWrite =
    unsafe extern "C" fn(s: *mut c_void, data: *const c_void, bytes: usize, error: *mut c_int) -> c_int;
pub(in crate::audio) type PaSimpleGetLatency = unsafe extern "C" fn(s: *mut c_void, error: *mut c_int) -> u64;
pub(in crate::audio) type PaSimpleFlush = unsafe extern "C" fn(s: *mut c_void, error: *mut c_int) -> c_int;
pub(in crate::audio) type PaSimpleDrain = unsafe extern "C" fn(s: *mut c_void, error: *mut c_int) -> c_int;
pub(in crate::audio) type PaSimpleFree = unsafe extern "C" fn(s: *mut c_void);
pub(in crate::audio) type PaStrerror = unsafe extern "C" fn(error: c_int) -> *const c_char;

/// Resolved `libpulse-simple.so.0` function table cached for process lifetime, shared by
/// playback (`PulseSink`) and capture (`audio::input::linux`).
#[derive(Clone, Copy)]
pub(in crate::audio) struct PulseFns {
    pub(in crate::audio) new: PaSimpleNew,
    pub(in crate::audio) read: PaSimpleRead,
    pub(in crate::audio) write: PaSimpleWrite,
    pub(in crate::audio) get_latency: PaSimpleGetLatency,
    pub(in crate::audio) flush: PaSimpleFlush,
    #[allow(dead_code)] // Resolved to validate ABI completeness; never called (non-blocking drain polls latency).
    pub(in crate::audio) drain: PaSimpleDrain,
    pub(in crate::audio) free: PaSimpleFree,
    pub(in crate::audio) strerror: Option<PaStrerror>,
}

#[cfg(test)]
pub(super) type PulseApi = PulseFns;

static PULSE_API: OnceLock<Result<PulseFns, String>> = OnceLock::new();

pub(in crate::audio) fn pulse_fns() -> Result<PulseFns, String> {
    PULSE_API.get_or_init(load_api).clone()
}

fn load_api() -> Result<PulseFns, String> {
    let lib = DlHandle::open(c"libpulse-simple.so.0")?;
    let handle = lib.as_ptr();
    // SAFETY: `handle` was loaded from `libpulse-simple.so.0` and each symbol matches its
    // documented PulseAudio C ABI signature in `pulse/simple.h` / `pulse/error.h`.
    let api = unsafe {
        PulseFns {
            new: dlsym_fn(handle, c"pa_simple_new")?,
            read: dlsym_fn(handle, c"pa_simple_read")?,
            write: dlsym_fn(handle, c"pa_simple_write")?,
            get_latency: dlsym_fn(handle, c"pa_simple_get_latency")?,
            flush: dlsym_fn(handle, c"pa_simple_flush")?,
            drain: dlsym_fn(handle, c"pa_simple_drain")?,
            free: dlsym_fn(handle, c"pa_simple_free")?,
            strerror: dlsym_opt(handle, c"pa_strerror"),
        }
    };
    lib.leak();
    Ok(api)
}

pub(super) fn pa_format(format: SampleFormat) -> c_int {
    match format {
        SampleFormat::I16 => PA_SAMPLE_S16LE,
        SampleFormat::F32 => PA_SAMPLE_FLOAT32LE,
    }
}

/// Computes frame-aligned `pa_buffer_attr` targeting ~60 ms `tlength` and ~10 ms `minreq`,
/// leaving `maxlength`, `prebuf`, and `fragsize` at `u32::MAX` (server defaults).
#[cfg(test)]
pub(super) fn buffer_attr(sample_rate: u32, frame_bytes: usize) -> PaBufferAttr {
    buffer_attr_with_latency(sample_rate, frame_bytes, TARGET_LATENCY_MS)
}

pub(super) fn buffer_attr_with_latency(sample_rate: u32, frame_bytes: usize, target_ms: u64) -> PaBufferAttr {
    let fb = (frame_bytes.max(1)) as u64;
    let tlength_frames = (u64::from(sample_rate) * target_ms.max(1) / 1_000).max(1);
    let minreq_ms = MINREQ_MS.min((target_ms / 2).max(1));
    let minreq_frames = (u64::from(sample_rate) * minreq_ms / 1_000).clamp(1, tlength_frames);
    let tlength = tlength_frames.saturating_mul(fb).min(u64::from(u32::MAX - 1)) as u32;
    let minreq = minreq_frames.saturating_mul(fb).min(u64::from(tlength)) as u32;
    PaBufferAttr {
        maxlength: u32::MAX,
        tlength,
        prebuf: u32::MAX,
        minreq,
        fragsize: u32::MAX,
    }
}

/// Converts a PulseAudio latency in microseconds into whole frames at `sample_rate` Hz using
/// overflow-safe `u128` arithmetic.
pub(super) fn usec_to_frames(usec: u64, sample_rate: u32) -> u64 {
    if usec == 0 || sample_rate == 0 {
        return 0;
    }
    ((u128::from(usec) * u128::from(sample_rate)) / 1_000_000).min(u128::from(u64::MAX)) as u64
}

#[cold]
#[inline(never)]
pub(super) fn pa_strerror(strerror: Option<PaStrerror>, code: c_int) -> String {
    if let Some(strerror) = strerror {
        // SAFETY: `pa_strerror` returns a static NUL-terminated string (or NULL) for any error code.
        let ptr = unsafe { strerror(code) };
        if !ptr.is_null() {
            // SAFETY: `ptr` is non-null and NUL-terminated.
            return unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned();
        }
    }
    format!("PulseAudio error {code}")
}

#[cold]
#[inline(never)]
pub(in crate::audio) fn pa_error(api: PulseFns, code: c_int) -> String {
    pa_strerror(api.strerror, code)
}

/// Active `pa_simple` playback stream implementing [`SinkDevice`].
pub(super) struct PulseSink {
    api: PulseFns,
    handle: *mut c_void,
    sample_rate: u32,
    frame_bytes: usize,
}

// SAFETY: `PulseSink` owns its `pa_simple` connection exclusively and is only used from the
// audio output's single worker thread after construction.
unsafe impl Send for PulseSink {}

impl Drop for PulseSink {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `self.handle` was returned by `pa_simple_new` and is freed exactly once.
            unsafe { (self.api.free)(self.handle) };
            self.handle = std::ptr::null_mut();
        }
    }
}

pub(super) fn open_with_code(spec: &ValidatedSpec) -> Result<Box<dyn SinkDevice>, (i32, String)> {
    if let Some(pinned_id) = crate::audio::output_devices::pulse_sink_param(spec.device_id.as_deref()) {
        return super::pulse_pinned::open_pinned(spec, &pinned_id)
            .map(|sink| Box::new(sink) as Box<dyn SinkDevice>);
    }
    let api = pulse_fns().map_err(|msg| (0, msg))?;
    PulseSink::open_with_api_code(api, spec).map(|sink| Box::new(sink) as Box<dyn SinkDevice>)
}

impl PulseSink {
    #[cfg(test)]
    pub(super) fn open_with_api(api: PulseFns, spec: &ValidatedSpec) -> Result<Self, String> {
        Self::open_with_api_code(api, spec).map_err(|(_, msg)| msg)
    }

    pub(super) fn open_with_api_code(
        api: PulseFns,
        spec: &ValidatedSpec,
    ) -> Result<Self, (i32, String)> {
        let app = sanitize_c_string(&spec.app_name, "Rune");
        let stream = sanitize_c_string(&spec.stream_name, "Audio");
        let dev_cstr = crate::audio::output_devices::pulse_sink_param(spec.device_id.as_deref())
            .map(|id| sanitize_c_string(&id, "default"));
        let dev_ptr = dev_cstr.as_ref().map_or(std::ptr::null(), |c| c.as_ptr());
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
        let mut err: c_int = 0;
        // SAFETY: all pointers are either NULL or valid for the duration of `pa_simple_new`.
        let handle = unsafe {
            (api.new)(
                std::ptr::null(),
                app.as_ptr(),
                PA_STREAM_PLAYBACK,
                dev_ptr,
                stream.as_ptr(),
                &ss,
                std::ptr::null(),
                &attr,
                &mut err,
            )
        };
        if handle.is_null() {
            return Err((err, pa_error(api, err)));
        }
        Ok(Self {
            api,
            handle,
            sample_rate: spec.sample_rate,
            frame_bytes: spec.frame_bytes,
        })
    }
}

impl SinkDevice for PulseSink {
    fn backend(&self) -> AudioBackend {
        AudioBackend::PulseAudio
    }

    fn write(&mut self, pcm: &[u8]) -> Result<usize, SinkError> {
        if pcm.is_empty() {
            return Ok(0);
        }
        let mut err: c_int = 0;
        // SAFETY: `self.handle` is live and `pcm` is valid for `pcm.len()` bytes.
        let rc = unsafe { (self.api.write)(self.handle, pcm.as_ptr().cast(), pcm.len(), &mut err) };
        if rc < 0 {
            return Err(SinkError::Lost(pa_error(self.api, err)));
        }
        Ok(pcm.len() / self.frame_bytes)
    }

    fn latency_frames(&mut self) -> Result<u64, SinkError> {
        let mut err: c_int = 0;
        // SAFETY: `self.handle` is live and `&mut err` is a valid out-pointer.
        let usec = unsafe { (self.api.get_latency)(self.handle, &mut err) };
        if usec == PA_USEC_INVALID {
            return Err(SinkError::Lost(pa_error(self.api, err)));
        }
        Ok(usec_to_frames(usec, self.sample_rate))
    }

    fn flush(&mut self) -> Result<(), SinkError> {
        let mut err: c_int = 0;
        // SAFETY: `self.handle` is live and `&mut err` is a valid out-pointer.
        let rc = unsafe { (self.api.flush)(self.handle, &mut err) };
        if rc < 0 {
            return Err(SinkError::Lost(pa_error(self.api, err)));
        }
        Ok(())
    }
}
