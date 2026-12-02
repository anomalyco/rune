//! Linux runtime-`dlopen` audio input device enumeration (ALSA `snd_device_name_hint`) and
//! live `f32` PCM capture (PulseAudio `PA_STREAM_RECORD` with ALSA `SND_PCM_STREAM_CAPTURE`
//! fallback). Neither library is linked at build time.

#![allow(unsafe_code)]

use super::ring::decode_f32_le_into;
use super::{AudioInputDevice, AudioInputError, SharedInput};
use crate::audio::linux::{dlopen_library, dlsym_fn, sanitize_c_string};
use std::ffi::{CStr, c_char, c_int, c_long, c_uint, c_ulong, c_void};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;

const PA_STREAM_RECORD: c_int = 2;
const PA_SAMPLE_FLOAT32LE: c_int = 5;
const SND_PCM_STREAM_CAPTURE: c_int = 1;
const SND_PCM_FORMAT_FLOAT_LE: c_int = 14;
const SND_PCM_ACCESS_RW_INTERLEAVED: c_int = 3;
const ALSA_CAPTURE_LATENCY_US: c_uint = 40_000;

#[repr(C)]
struct PaSampleSpec {
    format: c_int,
    rate: u32,
    channels: u8,
}

#[repr(C)]
struct PaBufferAttr {
    maxlength: u32,
    tlength: u32,
    prebuf: u32,
    minreq: u32,
    fragsize: u32,
}

type PaSimpleNew = unsafe extern "C" fn(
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
type PaSimpleRead =
    unsafe extern "C" fn(s: *mut c_void, data: *mut c_void, bytes: usize, error: *mut c_int) -> c_int;
type PaSimpleFree = unsafe extern "C" fn(s: *mut c_void);
type PaStrerror = unsafe extern "C" fn(error: c_int) -> *const c_char;

#[derive(Clone, Copy)]
struct PulseCaptureApi {
    new: PaSimpleNew,
    read: PaSimpleRead,
    free: PaSimpleFree,
    strerror: PaStrerror,
}

type SndDeviceNameHint = unsafe extern "C" fn(card: c_int, iface: *const c_char, hints: *mut *mut *mut c_void) -> c_int;
type SndDeviceNameFreeHint = unsafe extern "C" fn(hints: *mut *mut c_void) -> c_int;
type SndDeviceNameGetHint = unsafe extern "C" fn(hint: *const c_void, id: *const c_char) -> *mut c_char;
type SndPcmOpen = unsafe extern "C" fn(pcmp: *mut *mut c_void, name: *const c_char, stream: c_int, mode: c_int) -> c_int;
type SndPcmClose = unsafe extern "C" fn(pcm: *mut c_void) -> c_int;
type SndPcmSetParams = unsafe extern "C" fn(
    pcm: *mut c_void,
    format: c_int,
    access: c_int,
    channels: c_uint,
    rate: c_uint,
    soft_resample: c_int,
    latency: c_uint,
) -> c_int;
type SndPcmReadi = unsafe extern "C" fn(pcm: *mut c_void, buffer: *mut c_void, size: c_ulong) -> c_long;
type SndPcmRecover = unsafe extern "C" fn(pcm: *mut c_void, err: c_int, silent: c_int) -> c_int;
type SndStrerror = unsafe extern "C" fn(errnum: c_int) -> *const c_char;

#[derive(Clone, Copy)]
struct AlsaCaptureApi {
    name_hint: SndDeviceNameHint,
    name_free_hint: SndDeviceNameFreeHint,
    name_get_hint: SndDeviceNameGetHint,
    open: SndPcmOpen,
    close: SndPcmClose,
    set_params: SndPcmSetParams,
    readi: SndPcmReadi,
    recover: SndPcmRecover,
    strerror: SndStrerror,
}

fn load_pulse_api() -> Result<PulseCaptureApi, String> {
    static API: OnceLock<Result<PulseCaptureApi, String>> = OnceLock::new();
    API.get_or_init(|| {
        let handle = dlopen_library(c"libpulse-simple.so.0")?;
        // SAFETY: Symbols match `pulse/simple.h` and `pulse/error.h` C ABI.
        unsafe {
            Ok(PulseCaptureApi {
                new: dlsym_fn(handle, c"pa_simple_new")?,
                read: dlsym_fn(handle, c"pa_simple_read")?,
                free: dlsym_fn(handle, c"pa_simple_free")?,
                strerror: dlsym_fn(handle, c"pa_strerror")?,
            })
        }
    })
    .clone()
}

fn load_alsa_api() -> Result<AlsaCaptureApi, String> {
    static API: OnceLock<Result<AlsaCaptureApi, String>> = OnceLock::new();
    API.get_or_init(|| {
        let handle = dlopen_library(c"libasound.so.2")?;
        // SAFETY: Symbols match `alsa/control.h`, `alsa/pcm.h`, and `alsa/error.h` C ABI.
        unsafe {
            Ok(AlsaCaptureApi {
                name_hint: dlsym_fn(handle, c"snd_device_name_hint")?,
                name_free_hint: dlsym_fn(handle, c"snd_device_name_free_hint")?,
                name_get_hint: dlsym_fn(handle, c"snd_device_name_get_hint")?,
                open: dlsym_fn(handle, c"snd_pcm_open")?,
                close: dlsym_fn(handle, c"snd_pcm_close")?,
                set_params: dlsym_fn(handle, c"snd_pcm_set_params")?,
                readi: dlsym_fn(handle, c"snd_pcm_readi")?,
                recover: dlsym_fn(handle, c"snd_pcm_recover")?,
                strerror: dlsym_fn(handle, c"snd_strerror")?,
            })
        }
    })
    .clone()
}

fn read_hint_string(api: AlsaCaptureApi, hint: *const c_void, field: &CStr) -> Option<String> {
    // SAFETY: `hint` is a valid ALSA hint element; returned C string is freed via `libc::free`.
    let ptr = unsafe { (api.name_get_hint)(hint, field.as_ptr()) };
    if ptr.is_null() {
        return None;
    }
    // SAFETY: `ptr` is non-null and NUL-terminated.
    let text = unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned();
    // SAFETY: ALSA documents `snd_device_name_get_hint` strings must be freed with `free(3)`.
    unsafe { libc::free(ptr.cast::<c_void>()) };
    Some(text)
}

pub(super) fn list_devices() -> Vec<AudioInputDevice> {
    let Ok(api) = load_alsa_api() else {
        return Vec::new();
    };
    let mut hints: *mut *mut c_void = std::ptr::null_mut();
    // SAFETY: Queries ALSA PCM device hints across all cards (`-1`).
    let rc = unsafe { (api.name_hint)(-1, c"pcm".as_ptr(), &mut hints) };
    if rc != 0 || hints.is_null() {
        return Vec::new();
    }
    let mut devices = Vec::new();
    let mut cursor = hints;
    // SAFETY: `hints` is a NULL-terminated array of opaque hint pointers.
    unsafe {
        while !(*cursor).is_null() {
            let hint = *cursor;
            cursor = cursor.add(1);
            let ioid = read_hint_string(api, hint, c"IOID");
            if ioid.as_deref() == Some("Output") {
                continue;
            }
            let Some(name_id) = read_hint_string(api, hint, c"NAME") else {
                continue;
            };
            if name_id == "null" {
                continue;
            }
            let desc = read_hint_string(api, hint, c"DESC")
                .and_then(|d| d.lines().next().map(str::trim).map(str::to_owned))
                .filter(|d| !d.is_empty())
                .unwrap_or_else(|| name_id.clone());
            let is_default = name_id == "default";
            devices.push(AudioInputDevice::new(name_id, desc, is_default, 1, 48_000));
        }
        let _ = (api.name_free_hint)(hints);
    }
    devices
}

pub(super) struct PlatformHandle {
    worker: Option<JoinHandle<()>>,
}

impl PlatformHandle {
    pub(super) fn stop(mut self) {
        if let Some(worker) = self.worker.take() {
            if worker.thread().id() != std::thread::current().id() {
                worker.join().ok();
            }
        }
    }
}

enum LinuxCapture {
    Pulse { api: PulseCaptureApi, handle: *mut c_void, channels: u16, sample_rate: u32 },
    Alsa { api: AlsaCaptureApi, handle: *mut c_void, channels: u16, sample_rate: u32 },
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
                unsafe { let _ = (api.close)(handle); }
            }
        }
    }
}

fn open_pulse(device_id: Option<&str>, sample_rate: u32, channels: u16) -> Result<LinuxCapture, String> {
    let api = load_pulse_api()?;
    let app = sanitize_c_string("Rune", "Rune");
    let stream = sanitize_c_string("Audio Input", "Audio Input");
    let dev_cstr = device_id.map(|id| sanitize_c_string(id, "default"));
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
        // SAFETY: `pa_strerror` returns a static NUL-terminated string (or NULL) for any error code.
        let msg = unsafe { (api.strerror)(err) };
        let desc = if msg.is_null() {
            format!("error {err}")
        } else {
            // SAFETY: `msg` is non-null and NUL-terminated.
            unsafe { CStr::from_ptr(msg) }.to_string_lossy().into_owned()
        };
        return Err(format!("pa_simple_new failed: {desc}"));
    }
    Ok(LinuxCapture::Pulse { api, handle, channels, sample_rate })
}

fn open_alsa(device_id: Option<&str>, sample_rate: u32, channels: u16) -> Result<LinuxCapture, String> {
    let api = load_alsa_api()?;
    let dev = sanitize_c_string(device_id.unwrap_or("default"), "default");
    let mut handle: *mut c_void = std::ptr::null_mut();
    // SAFETY: Opens an ALSA PCM capture device by name.
    let rc = unsafe { (api.open)(&mut handle, dev.as_ptr(), SND_PCM_STREAM_CAPTURE, 0) };
    if rc < 0 || handle.is_null() {
        return Err(alsa_err(api, rc));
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
        unsafe { let _ = (api.close)(handle); }
        return Err(alsa_err(api, rc));
    }
    Ok(LinuxCapture::Alsa { api, handle, channels, sample_rate })
}

fn alsa_err(api: AlsaCaptureApi, rc: c_int) -> String {
    // SAFETY: `snd_strerror` returns a static NUL-terminated string for any error code.
    let ptr = unsafe { (api.strerror)(rc) };
    if ptr.is_null() {
        format!("ALSA error {rc}")
    } else {
        // SAFETY: `ptr` is non-null and NUL-terminated.
        unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned()
    }
}

pub(super) fn open_stream(
    shared: &Arc<SharedInput>,
    device_id: Option<&str>,
    sample_rate: u32,
    channels: u16,
) -> Result<PlatformHandle, AudioInputError> {
    let capture = match open_pulse(device_id, sample_rate, channels) {
        Ok(c) => c,
        Err(pulse_err) => match open_alsa(device_id, sample_rate, channels) {
            Ok(c) => c,
            Err(alsa_err) => {
                return Err(AudioInputError::OpenFailed(format!(
                    "PulseAudio: {pulse_err}; ALSA: {alsa_err}"
                )));
            }
        },
    };
    shared.set_resolved_device_id(Some(device_id.unwrap_or("default").to_owned()));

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
                            shared.mark_device_lost(format!("PulseAudio capture read failed (error {err})"));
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
                                shared.mark_device_lost(alsa_err(*api, recovered));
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
