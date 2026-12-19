//! Linux runtime-`dlopen` audio output backends behind [`SinkDevice`](super::SinkDevice):
//! probes PulseAudio's simple API (`libpulse-simple.so.0`, which also serves PipeWire via
//! `pipewire-pulse`), then falls back to ALSA (`libasound.so.2`). Neither library is linked at
//! build time; missing libraries or unreachable daemons return [`AudioOutputError::OpenFailed`].

#![allow(unsafe_code)]

mod alsa;
mod pulse;
mod pulse_pinned;
#[cfg(test)]
mod tests;

pub(in crate::audio) use alsa::{
    AlsaFns, SND_PCM_ACCESS_RW_INTERLEAVED, SND_PCM_FORMAT_FLOAT_LE, SND_PCM_STREAM_CAPTURE,
    alsa_error, alsa_fns,
};
pub(in crate::audio) use pulse::{
    PA_SAMPLE_FLOAT32LE, PA_STREAM_RECORD, PaBufferAttr, PaSampleSpec, PulseFns, pa_error,
    pulse_fns,
};

use super::{AudioOutputError, OpenedSink, ReopenSpec, SinkDevice, ValidatedSpec};
use std::ffi::{CStr, CString, c_void};

/// Whether this backend can open real OS audio devices.
pub(in crate::audio) const IS_SUPPORTED: bool = true;

/// Opens the best available Linux audio output sink for `spec`: PulseAudio first, then ALSA.
pub(in crate::audio) fn open(spec: &ReopenSpec) -> Result<OpenedSink, AudioOutputError> {
    let validated = spec.to_backend_spec();
    let device = match pulse::open_with_code(&validated) {
        Ok(device) => device,
        Err((pulse_code, pulse_err)) => match alsa::open_with_code(&validated) {
            Ok(device) => device,
            Err((alsa_not_found, alsa_err)) => {
                return Err(super::output_devices::classify_linux_open_failure(
                    spec.device_id.as_deref(),
                    pulse_code,
                    &pulse_err,
                    alsa_not_found,
                    &alsa_err,
                ));
            }
        },
    };
    Ok(OpenedSink {
        device,
        sample_rate: spec.sample_rate,
        channels: spec.channels,
    })
}

#[cfg(test)]
pub(super) fn open_with(
    spec: &ValidatedSpec,
    try_pulse: impl FnOnce(&ValidatedSpec) -> Result<Box<dyn SinkDevice>, String>,
    try_alsa: impl FnOnce(&ValidatedSpec) -> Result<Box<dyn SinkDevice>, String>,
) -> Result<Box<dyn SinkDevice>, AudioOutputError> {
    let pulse_err = match try_pulse(spec) {
        Ok(device) => return Ok(device),
        Err(err) => err,
    };
    match try_alsa(spec) {
        Ok(device) => Ok(device),
        Err(alsa_err) => Err(AudioOutputError::OpenFailed(format!(
            "PulseAudio: {pulse_err}; ALSA: {alsa_err}"
        ))),
    }
}

/// Loads `soname` with `RTLD_LAZY | RTLD_LOCAL`. Callers that do not retain the library for the
/// lifetime of the process (for example on failed `dlsym`) must close the handle with
/// `libc::dlclose` — prefer [`DlHandle`].
pub(in crate::audio) fn dlopen_library(soname: &CStr) -> Result<*mut c_void, String> {
    // SAFETY: `soname` is a NUL-terminated C string; `RTLD_LAZY | RTLD_LOCAL` keeps loaded
    // symbols out of the global namespace.
    let handle = unsafe { libc::dlopen(soname.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
    if handle.is_null() {
        return Err(format!("could not load {}: {}", soname.to_string_lossy(), last_dlerror()));
    }
    Ok(handle)
}

/// RAII guard for a `dlopen` handle that calls `libc::dlclose` on drop unless [`leak`](Self::leak)
/// is called once all required symbols resolve.
pub(in crate::audio) struct DlHandle {
    pub(super) raw: *mut c_void,
}

impl DlHandle {
    /// Opens `soname` with `RTLD_LAZY | RTLD_LOCAL`.
    pub(in crate::audio) fn open(soname: &CStr) -> Result<Self, String> {
        dlopen_library(soname).map(|raw| Self { raw })
    }

    /// Returns the non-null raw handle for `dlsym` lookups while this guard is alive.
    pub(in crate::audio) fn as_ptr(&self) -> *mut c_void {
        self.raw
    }

    /// Retains the loaded library for the lifetime of the process so resolved function pointers
    /// stored in a `OnceLock` remain valid.
    pub(in crate::audio) fn leak(mut self) {
        self.raw = std::ptr::null_mut();
    }
}

impl Drop for DlHandle {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: `self.raw` came from `dlopen` and was not leaked into a cached symbol table,
            // so closing it once here cannot invalidate any retained function pointer.
            unsafe {
                libc::dlclose(self.raw);
            }
            self.raw = std::ptr::null_mut();
        }
    }
}

/// Resolves a required function pointer `symbol` from a live `dlopen` handle.
///
/// # Safety
/// `handle` must be a non-null handle returned by [`dlopen_library`] (kept alive as long as the
/// returned pointer may be called), and `F` must match the exact C ABI signature of `symbol`.
pub(in crate::audio) unsafe fn dlsym_fn<F: Copy>(handle: *mut c_void, symbol: &CStr) -> Result<F, String> {
    debug_assert_eq!(size_of::<F>(), size_of::<*mut c_void>());
    // SAFETY: `handle` is a live `dlopen` handle for this call and `symbol` is NUL-terminated.
    let ptr = unsafe { libc::dlsym(handle, symbol.as_ptr()) };
    if ptr.is_null() {
        return Err(format!("missing symbol {}: {}", symbol.to_string_lossy(), last_dlerror()));
    }
    // SAFETY: caller guarantees `F` matches `symbol`'s ABI and `ptr` is non-null.
    Ok(unsafe { std::mem::transmute_copy(&ptr) })
}

/// Resolves an optional function pointer `symbol` from a live `dlopen` handle.
///
/// # Safety
/// Same requirements as [`dlsym_fn`].
pub(super) unsafe fn dlsym_opt<F: Copy>(handle: *mut c_void, symbol: &CStr) -> Option<F> {
    debug_assert_eq!(size_of::<F>(), size_of::<*mut c_void>());
    // SAFETY: `handle` is a live `dlopen` handle for this call and `symbol` is NUL-terminated.
    let ptr = unsafe { libc::dlsym(handle, symbol.as_ptr()) };
    if ptr.is_null() {
        return None;
    }
    // SAFETY: caller guarantees `F` matches `symbol`'s ABI and `ptr` is non-null.
    Some(unsafe { std::mem::transmute_copy(&ptr) })
}

/// Strips interior NUL bytes from `input` so it can be passed to C APIs safely, falling back to
/// `fallback` when empty.
pub(in crate::audio) fn sanitize_c_string(input: &str, fallback: &str) -> CString {
    if !input.is_empty() {
        if let Ok(cs) = CString::new(input) {
            return cs;
        }
        let cleaned: Vec<u8> = input.bytes().filter(|&b| b != 0).collect();
        if !cleaned.is_empty()
            && let Ok(cs) = CString::new(cleaned)
        {
            return cs;
        }
    }
    if let Ok(cs) = CString::new(fallback) {
        return cs;
    }
    let fb: Vec<u8> = fallback.bytes().filter(|&b| b != 0).collect();
    CString::new(fb).unwrap_or_default()
}

#[cold]
#[inline(never)]
fn last_dlerror() -> String {
    // SAFETY: `dlerror` returns either NULL or a thread-local NUL-terminated error string.
    let ptr = unsafe { libc::dlerror() };
    if ptr.is_null() {
        "unknown dynamic loader error".to_owned()
    } else {
        // SAFETY: `ptr` is non-null and NUL-terminated for the duration of this read.
        unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned()
    }
}
