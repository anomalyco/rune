//! Windows shared-mode WASAPI audio output backend behind [`SinkDevice`](super::SinkDevice).
//!
//! Opened and driven exclusively on the dedicated audio output worker thread after initializing
//! COM in multi-threaded apartment mode (`COINIT_MULTITHREADED`), so the UI thread never runs
//! COM initialization or blocks on device teardown. Uses `IMMNotificationClient` to observe
//! default render endpoint changes lock-free (zero heap allocations during playback) and triggers
//! transparent rebind via [`SinkError::Rebind`].

#![allow(unsafe_code)]

use super::wasapi::{
    OwnedEvent, RenderBufferGuard, SHARED_STREAM_FLAGS, WAVE_FORMAT_IEEE_FLOAT,
    checked_buffer_bytes, is_wasapi_rebind_hresult, wave_format_ex, write_wasapi_bytes,
};
use super::input::windows::{device_friendly_name, device_id_string, device_mix_format};
use super::{
    AudioBackend, AudioOutputDevice, AudioOutputError, MAX_CHANNELS, MAX_SAMPLE_RATE, MIN_CHANNELS,
    MIN_SAMPLE_RATE, OpenedSink, ReopenSpec, SampleFormat, SinkDevice, SinkError,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use crate::win_com::wasapi::{
    IAudioClient, IAudioRenderClient, IMMDeviceEnumerator, IMMEndpoint, IMMNotificationClient,
    NotificationHandler, notification_client,
};
use crate::win_com::{DxWrapper, Guid, HResult, hr_message, wide_nul};
use rune_win32::Win32::Foundation::HANDLE;
use rune_win32::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, DEVICE_STATE_ACTIVE, EDataFlow, ERole, WAVEFORMATEX, eConsole,
    eRender,
};
use rune_win32::Win32::System::Com::{CLSCTX_ALL, CoTaskMemFree};
use rune_win32::Win32::System::Threading::{SetEvent, WaitForSingleObject};

/// Default shared-mode WASAPI endpoint buffer duration in push mode (ms).
const DEFAULT_PUSH_BUFFER_MS: u64 = 40;
/// Maximum wait on the WASAPI event handle when the endpoint ring is full (ms).
const WAIT_TIMEOUT_MS: u32 = 5;

/// `WAVE_FORMAT_PCM` (`mmreg.h`).
const WAVE_FORMAT_PCM: u16 = 1;
/// `WAVE_FORMAT_EXTENSIBLE` (`mmreg.h`).
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

/// `KSDATAFORMAT_SUBTYPE_PCM` (`00000001-0000-0010-8000-00aa00389b71`).
const SUBTYPE_PCM: Guid = Guid::from_u128(0x0000_0001_0000_0010_8000_00aa_0038_9b71);
/// `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT` (`00000003-0000-0010-8000-00aa00389b71`).
const SUBTYPE_IEEE_FLOAT: Guid = Guid::from_u128(0x0000_0003_0000_0010_8000_00aa_0038_9b71);

/// Whether this backend can open real OS audio devices.
pub(super) const IS_SUPPORTED: bool = true;

/// Per-thread COM MTA lifetime guard held by the audio output worker thread.
pub(super) struct ComGuard {
    _inner: super::wasapi::ComGuard,
}

impl ComGuard {
    pub(super) fn init() -> Result<Self, AudioOutputError> {
        super::wasapi::ComGuard::init()
            .map(|_inner| Self { _inner })
            .map_err(AudioOutputError::OpenFailed)
    }
}

/// Lock-free `IMMNotificationClient` setting `default_changed` when the console default render
/// endpoint switches. Allocates nothing after construction.
struct DefaultDeviceNotifier {
    default_changed: Arc<AtomicBool>,
    wake_event: HANDLE,
}

// SAFETY: `wake_event` is a kernel event handle unregistered before `OwnedEvent` closes it.
unsafe impl Send for DefaultDeviceNotifier {}
// SAFETY: `AtomicBool` and `SetEvent` on a live kernel handle are thread-safe.
unsafe impl Sync for DefaultDeviceNotifier {}

impl NotificationHandler for DefaultDeviceNotifier {
    fn on_default_device_changed(&self, flow: EDataFlow, role: ERole) {
        if flow == eRender && role == eConsole {
            self.default_changed.store(true, Ordering::Release);
            // SAFETY: `self.wake_event` remains live until `UnregisterEndpointNotificationCallback`
            // finishes in `WasapiSink::drop`.
            unsafe {
                SetEvent(self.wake_event);
            }
        }
    }
}

#[repr(C, packed(1))]
struct WaveFormatExtensible {
    format: WAVEFORMATEX,
    valid_bits_per_sample: u16,
    channel_mask: u32,
    sub_format: Guid,
}

fn default_channel_mask(channels: u16) -> u32 {
    match channels {
        1 => 0x0004, // FC
        2 => 0x0003, // FL | FR
        3 => 0x0007, // FL | FR | FC
        4 => 0x0033, // FL | FR | BL | BR
        5 => 0x0037, // FL | FR | FC | BL | BR
        6 => 0x003F, // 5.1
        7 => 0x013F, // 6.1
        8 => 0x063F, // 7.1
        _ => 0,
    }
}

#[cold]
#[inline(never)]
fn map_wasapi_error(err: HResult) -> SinkError {
    if is_wasapi_rebind_hresult(err.code()) {
        SinkError::Rebind(hr_message(err))
    } else {
        SinkError::Lost(hr_message(err))
    }
}

/// Active shared-mode WASAPI render stream implementing [`SinkDevice`].
struct WasapiSink {
    enumerator: IMMDeviceEnumerator,
    notifier: Option<IMMNotificationClient>,
    client: IAudioClient,
    render: IAudioRenderClient,
    buffer_frames: u32,
    frame_bytes: usize,
    started: bool,
    last_full: bool,
    default_changed: Arc<AtomicBool>,
    /// Declared last so COM clients stop referencing/signaling this handle before it closes.
    event: OwnedEvent,
}

// SAFETY: `WasapiSink` is created and used exclusively on the single MTA audio worker thread.
unsafe impl Send for WasapiSink {}

impl Drop for WasapiSink {
    fn drop(&mut self) {
        // SAFETY: Stops the active render stream and unregisters the notification client before
        // `self.event` closes.
        unsafe {
            self.client.Stop().ok();
            if let Some(notifier) = self.notifier.take() {
                self.enumerator.UnregisterEndpointNotificationCallback(&notifier).ok();
            }
        }
    }
}

impl WasapiSink {
    fn check_default_changed(&self) -> Result<(), SinkError> {
        if self.default_changed.load(Ordering::Acquire) {
            return Err(SinkError::Rebind("default audio output device changed".to_owned()));
        }
        Ok(())
    }

    fn current_padding(&self) -> Result<u32, SinkError> {
        // SAFETY: `self.client` is an initialized WASAPI client on this MTA worker thread.
        unsafe { self.client.GetCurrentPadding() }.map_err(map_wasapi_error)
    }

    fn wait_for_space(&self) -> Result<usize, SinkError> {
        self.check_default_changed()?;
        let padding = self.current_padding()?;
        let free = self.buffer_frames.saturating_sub(padding) as usize;
        if free > 0 {
            return Ok(free);
        }
        // SAFETY: Waits briefly on this stream's own event handle so stop/pause/flush stay prompt.
        let _waited = unsafe { WaitForSingleObject(self.event.0, WAIT_TIMEOUT_MS) };
        self.check_default_changed()?;
        let padding = self.current_padding()?;
        Ok(self.buffer_frames.saturating_sub(padding) as usize)
    }
}

impl SinkDevice for WasapiSink {
    fn backend(&self) -> AudioBackend {
        AudioBackend::Wasapi
    }

    fn available_frames(&mut self) -> Result<Option<usize>, SinkError> {
        let free = self.wait_for_space()?;
        self.last_full = free == 0;
        Ok(Some(free))
    }

    fn write(&mut self, pcm: &[u8]) -> Result<usize, SinkError> {
        if self.frame_bytes == 0 {
            return Err(SinkError::Lost("WASAPI sink has zero frame stride".to_owned()));
        }
        let want_frames = pcm.len() / self.frame_bytes;
        if want_frames == 0 {
            self.check_default_changed()?;
            return Ok(0);
        }
        let free = self.wait_for_space()?;
        let to_write = want_frames.min(free);
        if to_write == 0 {
            self.last_full = true;
            return Ok(0);
        }
        self.last_full = to_write == free;
        let to_write_u32 = u32::try_from(to_write)
            .map_err(|_| SinkError::Lost("WASAPI render frame count exceeds u32".to_owned()))?;
        let byte_len = checked_buffer_bytes(to_write, self.frame_bytes)
            .map_err(|_| SinkError::Lost("WASAPI render buffer byte count overflow".to_owned()))?;
        // SAFETY: `self.render` is owned by this MTA worker thread and `to_write_u32 <= free`.
        let dst = unsafe { self.render.GetBuffer(to_write_u32) }.map_err(map_wasapi_error)?;
        let buf_guard = RenderBufferGuard::new(&self.render);
        // SAFETY: `GetBuffer(to_write_u32)` succeeded for this stream's frame stride, so when `dst`
        // is non-null it points to `byte_len` writable bytes valid until `buf_guard` releases it,
        // disjoint from `pcm`.
        unsafe { write_wasapi_bytes(dst, to_write, self.frame_bytes, &pcm[..byte_len]) }.map_err(
            |err| SinkError::Lost(format!("WASAPI render buffer rejected: {err:?}")),
        )?;
        buf_guard.release(to_write_u32, 0).map_err(map_wasapi_error)?;
        if !self.started {
            // SAFETY: Starts playback on this MTA worker thread's initialized WASAPI client.
            unsafe { self.client.Start() }.map_err(map_wasapi_error)?;
            self.started = true;
        }
        Ok(to_write)
    }

    fn latency_frames(&mut self) -> Result<u64, SinkError> {
        self.check_default_changed()?;
        Ok(u64::from(self.current_padding()?))
    }

    fn flush(&mut self) -> Result<(), SinkError> {
        self.check_default_changed()?;
        // SAFETY: Stops playback (if started) and discards all buffered frames in `self.client`.
        unsafe {
            if self.started {
                self.client.Stop().map_err(map_wasapi_error)?;
                self.started = false;
            }
            self.client.Reset().map_err(map_wasapi_error)?;
        }
        self.last_full = false;
        Ok(())
    }

    fn pace(&self) -> Duration {
        if self.last_full {
            Duration::from_millis(1)
        } else {
            Duration::ZERO
        }
    }
}

/// Enumerates active WASAPI render endpoints using `IMMDevice::GetId` as the device ID.
pub(super) fn list_output_devices() -> Vec<AudioOutputDevice> {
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
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .ok()
            .and_then(|d| device_id_string(&d));
        let Ok(collection) = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) else {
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
            devices.push(AudioOutputDevice::new(id, name, is_default, channels, sample_rate));
        }
        devices
    }
}

/// Opens the requested WASAPI shared-mode render endpoint (or the console default endpoint when
/// `spec.device_id` is `None`) on the current MTA thread.
pub(super) fn open(spec: &ReopenSpec) -> Result<OpenedSink, AudioOutputError> {
    // SAFETY: Caller initializes COM MTA via `ComGuard` on the worker thread; every COM interface
    // returned below is managed by RAII `ComPtr` wrappers.
    unsafe {
        let enumerator = IMMDeviceEnumerator::create()
            .map_err(|e| AudioOutputError::OpenFailed(hr_message(e)))?;
        let is_pinned = spec.device_id.is_some();
        let device = match spec.device_id.as_deref() {
            Some(id) => {
                let wide = wide_nul(id);
                let dev = enumerator
                    .GetDevice(wide.as_ptr())
                    .map_err(|_| AudioOutputError::DeviceNotFound(id.to_owned()))?;
                if let Ok(endpoint) = dev.cast::<IMMEndpoint>()
                    && endpoint.GetDataFlow().ok() != Some(eRender)
                {
                    return Err(AudioOutputError::DeviceNotFound(format!(
                        "device '{id}' is not an audio output endpoint"
                    )));
                }
                if let Ok(state) = dev.GetState()
                    && state != DEVICE_STATE_ACTIVE
                {
                    return Err(AudioOutputError::DeviceNotFound(format!(
                        "device '{id}' is not active"
                    )));
                }
                dev
            }
            None => enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .map_err(|_| AudioOutputError::OpenFailed("no default audio output device".to_owned()))?,
        };
        let client: IAudioClient = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| AudioOutputError::OpenFailed(hr_message(e)))?;

        let (mut rate, mut channels) = (spec.sample_rate, spec.channels);
        if spec.negotiate_format
            && let Ok(mix_ptr) = client.GetMixFormat()
            && !mix_ptr.is_null()
        {
            let mix_rate = (*mix_ptr).nSamplesPerSec;
            let mix_channels = (*mix_ptr).nChannels;
            CoTaskMemFree(mix_ptr.cast());
            if (MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&mix_rate) {
                rate = mix_rate;
            }
            if (MIN_CHANNELS..=MAX_CHANNELS).contains(&mix_channels) {
                channels = mix_channels;
            } else if mix_channels > MAX_CHANNELS {
                channels = MAX_CHANNELS;
            }
        }

        let bits_per_sample: u16 = match spec.format {
            SampleFormat::I16 => 16,
            SampleFormat::F32 => 32,
        };
        let frame_bytes = spec
            .format
            .bytes_per_sample()
            .checked_mul(usize::from(channels))
            .filter(|&n| n > 0)
            .ok_or_else(|| AudioOutputError::OpenFailed("invalid WASAPI channel count".to_owned()))?;
        let block_align = u16::try_from(frame_bytes)
            .map_err(|_| AudioOutputError::OpenFailed("WASAPI block alignment overflow".to_owned()))?;
        let avg_bytes_per_sec = rate.saturating_mul(u32::from(block_align));
        let buffer_ms = spec.target_latency_ms(DEFAULT_PUSH_BUFFER_MS);
        let buffer_hns = (buffer_ms.saturating_mul(10_000)).min(i64::MAX as u64) as i64;
        let flags = SHARED_STREAM_FLAGS;

        if channels <= 2 {
            let tag = match spec.format {
                SampleFormat::I16 => WAVE_FORMAT_PCM,
                SampleFormat::F32 => WAVE_FORMAT_IEEE_FLOAT,
            };
            let format = wave_format_ex(tag, channels, rate, avg_bytes_per_sec, block_align, bits_per_sample, 0);
            client
                .Initialize(AUDCLNT_SHAREMODE_SHARED, flags, buffer_hns, 0, &format, None)
                .map_err(|e| AudioOutputError::OpenFailed(hr_message(e)))?;
        } else {
            let ext = WaveFormatExtensible {
                format: wave_format_ex(
                    WAVE_FORMAT_EXTENSIBLE,
                    channels,
                    rate,
                    avg_bytes_per_sec,
                    block_align,
                    bits_per_sample,
                    22,
                ),
                valid_bits_per_sample: bits_per_sample,
                channel_mask: default_channel_mask(channels),
                sub_format: match spec.format {
                    SampleFormat::I16 => SUBTYPE_PCM,
                    SampleFormat::F32 => SUBTYPE_IEEE_FLOAT,
                },
            };
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    flags,
                    buffer_hns,
                    0,
                    (&raw const ext).cast::<WAVEFORMATEX>(),
                    None,
                )
                .map_err(|e| AudioOutputError::OpenFailed(hr_message(e)))?;
        }

        let event = OwnedEvent::create(false, false)
            .map_err(|e| AudioOutputError::OpenFailed(hr_message(e)))?;
        client
            .SetEventHandle(event.0)
            .map_err(|e| AudioOutputError::OpenFailed(hr_message(e)))?;
        let render: IAudioRenderClient = client
            .GetService()
            .map_err(|e| AudioOutputError::OpenFailed(hr_message(e)))?;
        let buffer_frames = client
            .GetBufferSize()
            .map_err(|e| AudioOutputError::OpenFailed(hr_message(e)))?;

        let default_changed = Arc::new(AtomicBool::new(false));
        // Only watch default-endpoint switches when following the system default output; a stream
        // pinned to an explicit device ID stays on that endpoint and reports `DeviceLost` if it
        // disappears.
        let notifier = if is_pinned {
            None
        } else {
            let notifier_obj = notification_client(DefaultDeviceNotifier {
                default_changed: default_changed.clone(),
                wake_event: event.0,
            });
            enumerator
                .RegisterEndpointNotificationCallback(&notifier_obj)
                .ok()
                .map(|()| notifier_obj)
        };

        Ok(OpenedSink {
            device: Box::new(WasapiSink {
                enumerator,
                notifier,
                client,
                render,
                buffer_frames,
                frame_bytes,
                started: false,
                last_full: false,
                default_changed,
                event,
            }),
            sample_rate: rate,
            channels,
        })
    }
}