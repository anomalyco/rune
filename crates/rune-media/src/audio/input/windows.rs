//! Windows WASAPI audio input device enumeration and live shared-mode `f32` PCM capture.

#![allow(unsafe_code)]

use super::ring::decode_f32_le_into;
use super::{AudioInputDevice, AudioInputError, SharedInput};
use crate::audio::wasapi::{WasapiSampleFormat, checked_f32_buffer_layout};
use std::sync::Arc;
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, E_ACCESSDENIED, HANDLE, PROPERTYKEY, RPC_E_CHANGED_MODE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, DEVICE_STATE_ACTIVE,
    IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceEnumerator, IMMEndpoint, MMDeviceEnumerator,
    WAVEFORMATEX, eCapture, eConsole,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, STGM_READ,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{GUID, Interface, PCWSTR, PWSTR};

/// `PKEY_Device_FriendlyName` (`{a45c254e-df1c-4efd-8020-67d146a850e0}, 14`).
const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xa45c_254e_df1c_4efd_8020_67d1_46a8_50e0),
    pid: 14,
};

/// WASAPI shared-mode capture buffer duration (50 ms in 100 ns units).
const CAPTURE_BUFFER_HNS: i64 = 500_000;
/// Startup handshake timeout for the WASAPI worker thread.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(2);

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init() -> Result<Self, String> {
        // SAFETY: Initializes COM for this thread; matched in `Drop` only if initialization
        // succeeded on this call (not when the thread was already initialized with another mode).
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Ok(Self { should_uninit: true })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self { should_uninit: false })
        } else {
            Err(format!("COM initialization failed: {}", hr.message()))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: Matches the successful `CoInitializeEx` above.
            unsafe { CoUninitialize() };
        }
    }
}

struct OwnedEvent(HANDLE);

impl Drop for OwnedEvent {
    fn drop(&mut self) {
        // SAFETY: `self.0` was returned by `CreateEventW` and is closed only here.
        unsafe { CloseHandle(self.0).ok() };
    }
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

fn pwstr_to_string_and_free(raw: PWSTR) -> String {
    if raw.is_null() {
        return String::new();
    }
    // SAFETY: `raw` is a NUL-terminated UTF-16 string allocated by COM (`CoTaskMemAlloc`).
    let text = unsafe { raw.to_string() }.unwrap_or_default();
    // SAFETY: Frees the COM-allocated string buffer once.
    unsafe { CoTaskMemFree(Some(raw.0.cast())) };
    text
}

fn device_id_string(device: &IMMDevice) -> Option<String> {
    // SAFETY: `device` is a live COM `IMMDevice` interface on this thread.
    let raw = unsafe { device.GetId() }.ok()?;
    let id = pwstr_to_string_and_free(raw);
    (!id.is_empty()).then_some(id)
}

fn device_friendly_name(device: &IMMDevice) -> Option<String> {
    // SAFETY: `device` is a live `IMMDevice`; `OpenPropertyStore` and `GetValue` read a
    // standard read-only property whose `PROPVARIANT` frees itself on drop.
    unsafe {
        let store = device.OpenPropertyStore(STGM_READ).ok()?;
        let prop = store.GetValue(&PKEY_DEVICE_FRIENDLY_NAME).ok()?;
        let name = prop.to_string();
        (!name.trim().is_empty()).then_some(name)
    }
}

fn device_mix_format(device: &IMMDevice) -> (u16, u32) {
    // SAFETY: Activates `IAudioClient` briefly to inspect the shared-mode mix format and
    // frees the returned `WAVEFORMATEX` via `CoTaskMemFree`.
    unsafe {
        let Ok(client) = device.Activate::<IAudioClient>(CLSCTX_ALL, None) else {
            return (0, 0);
        };
        let Ok(fmt_ptr) = client.GetMixFormat() else {
            return (0, 0);
        };
        if fmt_ptr.is_null() {
            return (0, 0);
        }
        let channels = (*fmt_ptr).nChannels;
        let sample_rate = (*fmt_ptr).nSamplesPerSec;
        CoTaskMemFree(Some(fmt_ptr.cast()));
        (channels, sample_rate)
    }
}

pub(super) fn list_devices() -> Vec<AudioInputDevice> {
    let Ok(_com) = ComGuard::init() else {
        return Vec::new();
    };
    // SAFETY: COM is initialized on this thread; all returned COM interfaces are managed by
    // `windows` smart wrappers.
    unsafe {
        let Ok(enumerator) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else {
            return Vec::new();
        };
        let default_id = enumerator
            .GetDefaultAudioEndpoint(eCapture, eConsole)
            .ok()
            .and_then(|d| device_id_string(&d));
        let Ok(collection) = enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) else {
            return Vec::new();
        };
        let Ok(count) = collection.GetCount() else {
            return Vec::new();
        };
        let mut devices = Vec::with_capacity(count as usize);
        for idx in 0..count {
            let Ok(device) = collection.Item(idx) else {
                continue;
            };
            let Some(id) = device_id_string(&device) else {
                continue;
            };
            let name = device_friendly_name(&device).unwrap_or_else(|| id.clone());
            let (channels, sample_rate) = device_mix_format(&device);
            let is_default = default_id.as_deref() == Some(id.as_str());
            devices.push(AudioInputDevice::new(id, name, is_default, channels, sample_rate));
        }
        devices
    }
}

pub(super) fn open_stream(
    shared: &Arc<SharedInput>,
    device_id: Option<&str>,
    sample_rate: u32,
    channels: u16,
) -> Result<PlatformHandle, AudioInputError> {
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<Option<String>, AudioInputError>>(1);
    let shared_thread = Arc::clone(shared);
    let requested_id = device_id.map(str::to_owned);

    let worker = std::thread::Builder::new()
        .name("rune-audio-input".into())
        .spawn(move || {
            let _com = match ComGuard::init() {
                Ok(guard) => guard,
                Err(err) => {
                    ready_tx.send(Err(AudioInputError::OpenFailed(err))).ok();
                    return;
                }
            };
            match open_capture(requested_id.as_deref(), sample_rate, channels) {
                Ok((capture, resolved_id)) => {
                    if ready_tx.send(Ok(resolved_id)).is_ok() {
                        capture.run(&shared_thread, channels);
                    }
                }
                Err(err) => {
                    ready_tx.send(Err(err)).ok();
                }
            }
        })
        .map_err(|e| AudioInputError::OpenFailed(format!("couldn't spawn audio input thread: {e}")))?;

    match ready_rx.recv_timeout(STARTUP_TIMEOUT) {
        Ok(Ok(resolved_id)) => {
            shared.set_resolved_device_id(resolved_id);
            Ok(PlatformHandle { worker: Some(worker) })
        }
        Ok(Err(err)) => {
            worker.join().ok();
            Err(err)
        }
        Err(_) => {
            shared.mark_device_lost("audio input startup timed out".to_owned());
            Err(AudioInputError::OpenFailed("opening audio input timed out".to_owned()))
        }
    }
}

/// Releases an acquired `IAudioCaptureClient::GetBuffer` packet if dropped early or on unwind.
struct CaptureBufferGuard<'a> {
    capture: &'a IAudioCaptureClient,
    frames: u32,
    released: bool,
}

impl<'a> CaptureBufferGuard<'a> {
    fn new(capture: &'a IAudioCaptureClient, frames: u32) -> Self {
        Self { capture, frames, released: false }
    }

    fn release(mut self) -> ::windows::core::Result<()> {
        self.released = true;
        // SAFETY: Pairs with the `IAudioCaptureClient::GetBuffer` call that created this guard.
        unsafe { self.capture.ReleaseBuffer(self.frames) }
    }
}

impl Drop for CaptureBufferGuard<'_> {
    fn drop(&mut self) {
        if !self.released {
            // SAFETY: Releases the acquired capture packet on early exit or unwind.
            unsafe {
                self.capture.ReleaseBuffer(self.frames).ok();
            }
        }
    }
}

struct CaptureSession {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    /// Declared last so COM objects stop referencing the event before its handle closes.
    event: OwnedEvent,
}

fn open_capture(
    device_id: Option<&str>,
    sample_rate: u32,
    channels: u16,
) -> Result<(CaptureSession, Option<String>), AudioInputError> {
    // SAFETY: COM is initialized on the worker thread and all COM pointers stay thread-local.
    unsafe {
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .map_err(|e| AudioInputError::OpenFailed(e.message()))?;
        let device = match device_id {
            Some(id) => {
                let wide: Vec<u16> = id.encode_utf16().chain(std::iter::once(0)).collect();
                let dev = enumerator
                    .GetDevice(PCWSTR(wide.as_ptr()))
                    .map_err(|_| AudioInputError::DeviceNotFound(id.to_owned()))?;
                if let Ok(endpoint) = dev.cast::<IMMEndpoint>()
                    && endpoint.GetDataFlow().ok() != Some(eCapture)
                {
                    return Err(AudioInputError::DeviceNotFound(format!(
                        "device '{id}' is not an audio capture endpoint"
                    )));
                }
                dev
            }
            None => enumerator
                .GetDefaultAudioEndpoint(eCapture, eConsole)
                .map_err(|_| AudioInputError::DeviceNotFound("no default audio input device".to_owned()))?,
        };

        let resolved_id = device_id_string(&device);
        let client: IAudioClient = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| AudioInputError::OpenFailed(e.message()))?;

        if sample_rate == 0 {
            return Err(AudioInputError::OpenFailed("invalid audio sample rate".to_owned()));
        }
        let sample_format = WasapiSampleFormat::ieee_float(channels)
            .map_err(|_| AudioInputError::OpenFailed("invalid audio channel count".to_owned()))?;
        let avg_bytes_per_sec = sample_rate
            .checked_mul(u32::from(sample_format.block_align))
            .ok_or_else(|| AudioInputError::OpenFailed("audio byte rate overflow".to_owned()))?;
        let format = WAVEFORMATEX {
            wFormatTag: sample_format.format_tag,
            nChannels: sample_format.channels,
            nSamplesPerSec: sample_rate,
            nAvgBytesPerSec: avg_bytes_per_sec,
            nBlockAlign: sample_format.block_align,
            wBitsPerSample: sample_format.bits_per_sample,
            cbSize: 0,
        };
        let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        if let Err(err) = client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            flags,
            CAPTURE_BUFFER_HNS,
            0,
            &format,
            None,
        ) {
            if err.code() == E_ACCESSDENIED {
                return Err(AudioInputError::PermissionDenied(err.message()));
            }
            return Err(AudioInputError::OpenFailed(err.message()));
        }

        let event = OwnedEvent(
            CreateEventW(None, false, false, None)
                .map_err(|e| AudioInputError::OpenFailed(e.message()))?,
        );
        client
            .SetEventHandle(event.0)
            .map_err(|e| AudioInputError::OpenFailed(e.message()))?;
        let capture: IAudioCaptureClient = client
            .GetService()
            .map_err(|e| AudioInputError::OpenFailed(e.message()))?;
        client
            .Start()
            .map_err(|e| AudioInputError::OpenFailed(e.message()))?;
        Ok((CaptureSession { client, capture, event }, resolved_id))
    }
}

impl CaptureSession {
    fn run(self, shared: &SharedInput, channels: u16) {
        let channels = usize::from(channels);
        let mut scratch: Vec<f32> = Vec::new();
        while !shared.is_stopped() {
            // SAFETY: Waits briefly on this stream's own event handle so stop requests exit promptly.
            let _ = unsafe { WaitForSingleObject(self.event.0, 25) == WAIT_OBJECT_0 };
            if shared.is_stopped() {
                break;
            }
            if let Err(reason) = self.drain_packets(shared, channels, &mut scratch) {
                shared.mark_device_lost(reason);
                break;
            }
        }
        // SAFETY: Stops this thread's WASAPI client before dropping COM objects.
        unsafe { self.client.Stop().ok() };
    }

    fn drain_packets(&self, shared: &SharedInput, channels: usize, scratch: &mut Vec<f32>) -> Result<(), String> {
        while !shared.is_stopped() {
            // SAFETY: Reads queued packet size from this thread's active capture client.
            let packet_frames = unsafe { self.capture.GetNextPacketSize() }.map_err(|e| e.message())?;
            if packet_frames == 0 {
                break;
            }
            let mut data_ptr = std::ptr::null_mut();
            let mut frames_available = 0u32;
            let mut flags = 0u32;
            // SAFETY: Acquires the next WASAPI capture packet; paired with `buf_guard` below.
            unsafe {
                self.capture
                    .GetBuffer(&mut data_ptr, &mut frames_available, &mut flags, None, None)
                    .map_err(|e| e.message())?;
            }
            let buf_guard = CaptureBufferGuard::new(&self.capture, frames_available);
            let sample_count = if frames_available > 0 {
                let layout = checked_f32_buffer_layout(frames_available as usize, channels)
                    .map_err(|_| "WASAPI capture packet size overflow".to_owned())?;
                let is_silent =
                    (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data_ptr.is_null();
                if is_silent {
                    scratch.clear();
                    scratch.resize(layout.samples, 0.0);
                } else {
                    // SAFETY: `data_ptr` is non-null, `layout.byte_len` is checked
                    // `frames_available * channels * 4 <= isize::MAX`, alignment for `u8` is 1,
                    // and WASAPI guarantees readability until `buf_guard` calls `ReleaseBuffer`.
                    let bytes = unsafe { std::slice::from_raw_parts(data_ptr, layout.byte_len) };
                    decode_f32_le_into(bytes, scratch);
                }
                layout.samples
            } else {
                0
            };
            let release_res = buf_guard.release();
            if sample_count > 0 && !shared.is_stopped() {
                shared.push_captured(&scratch[..sample_count.min(scratch.len())]);
            }
            release_res.map_err(|e| e.message())?;
        }
        Ok(())
    }
}
