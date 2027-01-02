//! Linux runtime-`dlopen` audio input device enumeration (PulseAudio / PipeWire `libpulse.so.0`
//! introspection with ALSA `snd_device_name_hint` fallback) and live `f32` PCM capture
//! (PulseAudio `PA_STREAM_RECORD` with ALSA `SND_PCM_STREAM_CAPTURE` fallback). Shares the
//! process-wide `PulseFns` and `AlsaFns` tables in `crate::audio::linux`.

#![allow(unsafe_code)]

use super::linux_sources::{
    AlsaHintRecord, PulseOpenError, build_alsa_devices, classify_open_failure, pulse_device_param,
    resolve_pulse_loopback_source, resolved_pulse_device_id, select_linux_devices,
};
use super::ring::decode_f32_le_into;
use super::{AudioInputDevice, AudioInputError, SharedInput};
use crate::audio::linux::{
    AlsaFns, PA_SAMPLE_FLOAT32LE, PA_STREAM_RECORD, PaBufferAttr, PaSampleSpec, PulseFns,
    SND_PCM_ACCESS_RW_INTERLEAVED, SND_PCM_FORMAT_FLOAT_LE, SND_PCM_STREAM_CAPTURE, alsa_error,
    alsa_fns, pa_error, pulse_fns, sanitize_c_string,
};
pub(in crate::audio) use introspect::{PaServerInfo, PaServerInfoCb, query_pulse_sinks};
use introspect::{query_pulse_default_source, query_pulse_sources};
use std::ffi::{CStr, c_char, c_int, c_uint, c_ulong, c_void};
use std::sync::Arc;
use std::thread::JoinHandle;

mod introspect;

#[cfg(test)]
pub(in crate::audio) use introspect::PaChannelMap;
#[cfg(test)]
pub(super) use introspect::{
    PA_CONTEXT_FAILED, PA_CONTEXT_READY, PA_OPERATION_CANCELLED, PA_OPERATION_RUNNING, PaCVolume,
    PaSinkInfoCb, PaSourceInfo, PaSourceInfoCb, PulseIntrospectFns, query_pulse_with_api,
};

const ALSA_CAPTURE_LATENCY_US: c_uint = 40_000;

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

pub(in crate::audio) fn read_alsa_pcm_hints() -> Vec<AlsaHintRecord> {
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
    records
}

fn list_alsa_devices() -> Vec<AudioInputDevice> {
    build_alsa_devices(read_alsa_pcm_hints())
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
    loopback: bool,
) -> Result<PlatformHandle, AudioInputError> {
    let (capture, resolved_id) = if loopback {
        let default_sink = if pulse_device_param(device_id).is_none() {
            query_pulse_sinks().ok().and_then(|q| q.default_sink)
        } else {
            None
        };
        let sources = query_pulse_sources().ok();
        let Some(target) =
            resolve_pulse_loopback_source(device_id, default_sink.as_deref(), sources.as_ref())
        else {
            return Err(AudioInputError::DeviceNotFound(
                "no PulseAudio/PipeWire output monitor source found".to_owned(),
            ));
        };
        let capture = open_pulse(Some(&target), sample_rate, channels).map_err(|err| {
            classify_open_failure(
                Some(&target),
                err,
                "ALSA does not provide system-audio loopback".to_owned(),
            )
        })?;
        (capture, target)
    } else {
        match open_pulse(device_id, sample_rate, channels) {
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
        }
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
                let mut discontinuity = false;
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
                        discontinuity = true;
                        continue;
                    }
                    let count = (rc as usize) * usize::from(*channels);
                    let timing = crate::audio::timestamp::CaptureTiming {
                        discontinuity: std::mem::take(&mut discontinuity),
                        ..Default::default()
                    };
                    shared.push_captured_with_timing(&buf[..count.min(buf.len())], timing);
                }
            }
        }
    }
}
