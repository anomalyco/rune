//! Windows WASAPI audio input device enumeration and live shared-mode `f32` PCM capture.

#![allow(unsafe_code)]

use super::ring::decode_f32_le_into;
use super::{AudioInputDevice, AudioInputError, SharedInput};
use crate::audio::timestamp::{sample_qpc_anchor, wasapi_capture_timing};
use crate::audio::wasapi::{
    CaptureBufferGuard, ComGuard, OwnedEvent, SHARED_STREAM_FLAGS, WasapiSampleFormat,
    checked_f32_buffer_layout, wave_format_ex,
};
use std::sync::Arc;
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;
use crate::win_com::wasapi::{
    IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceEnumerator, IMMEndpoint,
};
use crate::win_com::{DxWrapper, Guid, hr_message, pwstr_to_string_and_free, wide_nul};
use rune_win32::Win32::Foundation::{E_ACCESSDENIED, PROPERTYKEY, WAIT_OBJECT_0};
use rune_win32::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, DEVICE_STATE_ACTIVE, eCapture, eConsole,
    eRender,
};
use rune_win32::Win32::System::Com::{CLSCTX_ALL, CoTaskMemFree, STGM_READ};
use rune_win32::Win32::System::Threading::WaitForSingleObject;

/// `PKEY_Device_FriendlyName` (`{a45c254e-df1c-4efd-8020-67d146a850e0}, 14`).
const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: Guid::from_u128(0xa45c_254e_df1c_4efd_8020_67d1_46a8_50e0).to_sys(),
    pid: 14,
};

/// `AUDCLNT_STREAMFLAGS_LOOPBACK` (`AudioSessionTypes.h`): capture a render endpoint's mix.
const AUDCLNT_STREAMFLAGS_LOOPBACK: u32 = 0x0002_0000;
/// WASAPI shared-mode capture buffer duration (50 ms in 100 ns units).
const CAPTURE_BUFFER_HNS: i64 = 500_000;
/// Startup handshake timeout for the WASAPI worker thread.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(2);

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

pub(in crate::audio) fn device_id_string(device: &IMMDevice) -> Option<String> {
    // SAFETY: `device` is a live COM `IMMDevice` interface on this thread; `GetId` allocates a
    // NUL-terminated UTF-16 string via `CoTaskMemAlloc`.
    let raw = unsafe { device.GetId() }.ok()?;
    // SAFETY: `raw` was returned by `IMMDevice::GetId` and is owned uniquely here.
    let id = unsafe { pwstr_to_string_and_free(raw) };
    (!id.is_empty()).then_some(id)
}

pub(in crate::audio) fn device_friendly_name(device: &IMMDevice) -> Option<String> {
    // SAFETY: `device` is a live `IMMDevice`; `OpenPropertyStore` and `GetValue` read a
    // standard read-only property whose `PropVariant` clears itself on drop.
    unsafe {
        let store = device.OpenPropertyStore(STGM_READ).ok()?;
        let prop = store.GetValue(&PKEY_DEVICE_FRIENDLY_NAME).ok()?;
        let name = prop.as_wide_string()?;
        (!name.trim().is_empty()).then_some(name)
    }
}

pub(in crate::audio) fn device_mix_format(device: &IMMDevice) -> (u16, u32) {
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
        CoTaskMemFree(fmt_ptr.cast());
        (channels, sample_rate)
    }
}

pub(super) fn list_devices() -> Vec<AudioInputDevice> {
    let Ok(_com) = ComGuard::init() else {
        return Vec::new();
    };
    // SAFETY: COM is initialized on this thread; all returned COM interfaces are managed by
    // RAII `ComPtr` wrappers.
    unsafe {
        let Ok(enumerator) = IMMDeviceEnumerator::create() else {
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
    loopback: bool,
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
            match open_capture(requested_id.as_deref(), sample_rate, channels, loopback) {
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
    loopback: bool,
) -> Result<(CaptureSession, Option<String>), AudioInputError> {
    let flow = if loopback { eRender } else { eCapture };
    // SAFETY: COM is initialized on the worker thread and all COM pointers stay thread-local.
    unsafe {
        let enumerator = IMMDeviceEnumerator::create()
            .map_err(|e| AudioInputError::OpenFailed(hr_message(e)))?;
        let device = match device_id {
            Some(id) => {
                let wide = wide_nul(id);
                let dev = enumerator
                    .GetDevice(wide.as_ptr())
                    .map_err(|_| AudioInputError::DeviceNotFound(id.to_owned()))?;
                if let Ok(endpoint) = dev.cast::<IMMEndpoint>()
                    && endpoint.GetDataFlow().ok() != Some(flow)
                {
                    let kind = if loopback { "render" } else { "capture" };
                    return Err(AudioInputError::DeviceNotFound(format!(
                        "device '{id}' is not an audio {kind} endpoint"
                    )));
                }
                dev
            }
            None => enumerator
                .GetDefaultAudioEndpoint(flow, eConsole)
                .map_err(|_| {
                    let msg = if loopback {
                        "no default audio output device"
                    } else {
                        "no default audio input device"
                    };
                    AudioInputError::DeviceNotFound(msg.to_owned())
                })?,
        };

        let resolved_id = device_id_string(&device);
        let client: IAudioClient = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| AudioInputError::OpenFailed(hr_message(e)))?;

        if sample_rate == 0 {
            return Err(AudioInputError::OpenFailed("invalid audio sample rate".to_owned()));
        }
        let sample_format = WasapiSampleFormat::ieee_float(channels)
            .map_err(|_| AudioInputError::OpenFailed("invalid audio channel count".to_owned()))?;
        let avg_bytes_per_sec = sample_rate
            .checked_mul(u32::from(sample_format.block_align))
            .ok_or_else(|| AudioInputError::OpenFailed("audio byte rate overflow".to_owned()))?;
        let format = wave_format_ex(
            sample_format.format_tag,
            sample_format.channels,
            sample_rate,
            avg_bytes_per_sec,
            sample_format.block_align,
            sample_format.bits_per_sample,
            0,
        );
        let flags = if loopback {
            SHARED_STREAM_FLAGS | AUDCLNT_STREAMFLAGS_LOOPBACK
        } else {
            SHARED_STREAM_FLAGS
        };
        if let Err(err) = client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            flags,
            CAPTURE_BUFFER_HNS,
            0,
            &format,
            None,
        ) {
            if err.code() == E_ACCESSDENIED {
                return Err(AudioInputError::PermissionDenied(hr_message(err)));
            }
            return Err(AudioInputError::OpenFailed(hr_message(err)));
        }

        let event = OwnedEvent::create(false, false)
            .map_err(|e| AudioInputError::OpenFailed(hr_message(e)))?;
        client
            .SetEventHandle(event.0)
            .map_err(|e| AudioInputError::OpenFailed(hr_message(e)))?;
        let capture: IAudioCaptureClient = client
            .GetService()
            .map_err(|e| AudioInputError::OpenFailed(hr_message(e)))?;
        client
            .Start()
            .map_err(|e| AudioInputError::OpenFailed(hr_message(e)))?;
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
            let packet_frames = unsafe { self.capture.GetNextPacketSize() }.map_err(hr_message)?;
            if packet_frames == 0 {
                break;
            }
            let mut data_ptr = std::ptr::null_mut();
            let mut frames_available = 0u32;
            let mut flags = 0u32;
            let mut qpc_100ns = 0u64;
            // SAFETY: Acquires the next WASAPI capture packet; paired with `buf_guard` below.
            unsafe {
                self.capture
                    .GetBuffer(
                        &mut data_ptr,
                        &mut frames_available,
                        &mut flags,
                        None,
                        Some(&mut qpc_100ns),
                    )
                    .map_err(hr_message)?;
            }
            let buf_guard = CaptureBufferGuard::new(&self.capture, frames_available);
            let timing = wasapi_capture_timing(flags, qpc_100ns, sample_qpc_anchor());
            let sample_count = if frames_available > 0 {
                let layout = checked_f32_buffer_layout(frames_available as usize, channels)
                    .map_err(|_| "WASAPI capture packet size overflow".to_owned())?;
                let is_silent =
                    (flags & AUDCLNT_BUFFERFLAGS_SILENT as u32) != 0 || data_ptr.is_null();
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
            if !shared.is_stopped() {
                if sample_count > 0 {
                    shared.push_captured_with_timing(
                        &scratch[..sample_count.min(scratch.len())],
                        timing,
                    );
                } else if timing.discontinuity {
                    shared.push_captured_with_timing(&[], timing);
                }
            }
            release_res.map_err(hr_message)?;
        }
        Ok(())
    }
}
