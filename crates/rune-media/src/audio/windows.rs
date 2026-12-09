//! Windows shared-mode WASAPI audio output backend behind [`SinkDevice`](super::SinkDevice).
//!
//! Opened and driven exclusively on the dedicated audio output worker thread after initializing
//! COM in multi-threaded apartment mode (`COINIT_MULTITHREADED`), so the UI thread never runs
//! COM initialization or blocks on device teardown. Uses `IMMNotificationClient` to observe
//! default render endpoint changes lock-free (zero heap allocations during playback) and triggers
//! transparent rebind via [`SinkError::Rebind`].

#![allow(unsafe_code)]

use super::wasapi::{
    RenderBufferGuard, WAVE_FORMAT_IEEE_FLOAT, checked_buffer_bytes, write_wasapi_bytes,
};
use super::{
    AudioBackend, AudioOutputError, MAX_CHANNELS, MAX_SAMPLE_RATE, MIN_CHANNELS, MIN_SAMPLE_RATE,
    OpenedSink, ReopenSpec, SampleFormat, SinkDevice, SinkError,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, HANDLE, PROPERTYKEY, RPC_E_CHANGED_MODE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, DEVICE_STATE,
    EDataFlow, ERole, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator,
    IMMNotificationClient, IMMNotificationClient_Impl, MMDeviceEnumerator, WAVEFORMATEX, eConsole,
    eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
use windows::core::{GUID, HRESULT, PCWSTR};

/// Default shared-mode WASAPI endpoint buffer duration in push mode (ms).
const DEFAULT_PUSH_BUFFER_MS: u64 = 40;
/// Maximum wait on the WASAPI event handle when the endpoint ring is full (ms).
const WAIT_TIMEOUT_MS: u32 = 5;

/// `WAVE_FORMAT_PCM` (`mmreg.h`).
const WAVE_FORMAT_PCM: u16 = 1;
/// `WAVE_FORMAT_EXTENSIBLE` (`mmreg.h`).
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

/// `KSDATAFORMAT_SUBTYPE_PCM` (`00000001-0000-0010-8000-00aa00389b71`).
const SUBTYPE_PCM: GUID = GUID::from_u128(0x0000_0001_0000_0010_8000_00aa_0038_9b71);
/// `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT` (`00000003-0000-0010-8000-00aa00389b71`).
const SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x0000_0003_0000_0010_8000_00aa_0038_9b71);

/// `AUDCLNT_E_DEVICE_INVALIDATED` (`audioclient.h`).
const AUDCLNT_E_DEVICE_INVALIDATED: HRESULT = HRESULT(0x8889_0004_u32 as i32);
/// `AUDCLNT_E_ENDPOINT_CREATE_FAILED` (`audioclient.h`).
const AUDCLNT_E_ENDPOINT_CREATE_FAILED: HRESULT = HRESULT(0x8889_000F_u32 as i32);
/// `AUDCLNT_E_SERVICE_NOT_RUNNING` (`audioclient.h`).
const AUDCLNT_E_SERVICE_NOT_RUNNING: HRESULT = HRESULT(0x8889_0010_u32 as i32);
/// `AUDCLNT_E_RESOURCES_INVALIDATED` (`audioclient.h`).
const AUDCLNT_E_RESOURCES_INVALIDATED: HRESULT = HRESULT(0x8889_0026_u32 as i32);

/// Whether this backend can open real OS audio devices.
pub(super) const IS_SUPPORTED: bool = true;

/// Per-thread COM MTA lifetime guard held by the audio output worker thread.
pub(super) struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    pub(super) fn init() -> Result<Self, AudioOutputError> {
        // SAFETY: Initializes COM for this dedicated audio worker thread; balanced in `Drop` only
        // when this call succeeded (not when already initialized in another apartment mode).
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Ok(Self { should_uninit: true })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self { should_uninit: false })
        } else {
            Err(AudioOutputError::OpenFailed(format!(
                "COM initialization failed: {}",
                hr.message()
            )))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: Matches the successful `CoInitializeEx` in `ComGuard::init`.
            unsafe { CoUninitialize() };
        }
    }
}

struct OwnedEvent(HANDLE);

// SAFETY: Win32 event `HANDLE`s are kernel handles safe to signal or close from another thread.
unsafe impl Send for OwnedEvent {}
// SAFETY: Signaling an event via `SetEvent` is thread-safe in Win32.
unsafe impl Sync for OwnedEvent {}

impl Drop for OwnedEvent {
    fn drop(&mut self) {
        // SAFETY: `self.0` was created by `CreateEventW` and is closed exactly once here.
        unsafe { CloseHandle(self.0).ok() };
    }
}

/// Lock-free `IMMNotificationClient` setting `default_changed` when the console default render
/// endpoint switches. Allocates nothing after construction.
#[windows::core::implement(IMMNotificationClient)]
struct DefaultDeviceNotifier {
    default_changed: Arc<AtomicBool>,
    wake_event: HANDLE,
}

// SAFETY: `wake_event` is a kernel event handle unregistered before `OwnedEvent` closes it.
unsafe impl Send for DefaultDeviceNotifier {}
// SAFETY: `AtomicBool` and `SetEvent` on a live kernel handle are thread-safe.
unsafe impl Sync for DefaultDeviceNotifier {}

impl IMMNotificationClient_Impl for DefaultDeviceNotifier_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnDeviceAdded(&self, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnDeviceRemoved(&self, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnDefaultDeviceChanged(
        &self,
        flow: EDataFlow,
        role: ERole,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        if flow == eRender && role == eConsole {
            self.default_changed.store(true, Ordering::Release);
            // SAFETY: `self.wake_event` remains live until `UnregisterEndpointNotificationCallback`
            // finishes in `WasapiSink::drop`.
            unsafe { SetEvent(self.wake_event).ok() };
        }
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> windows::core::Result<()> {
        Ok(())
    }
}

#[repr(C, packed(1))]
struct WaveFormatExtensible {
    format: WAVEFORMATEX,
    valid_bits_per_sample: u16,
    channel_mask: u32,
    sub_format: GUID,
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

fn is_rebind_hresult(code: HRESULT) -> bool {
    matches!(
        code,
        AUDCLNT_E_DEVICE_INVALIDATED
            | AUDCLNT_E_ENDPOINT_CREATE_FAILED
            | AUDCLNT_E_SERVICE_NOT_RUNNING
            | AUDCLNT_E_RESOURCES_INVALIDATED
    )
}

fn map_wasapi_error(err: windows::core::Error) -> SinkError {
    if is_rebind_hresult(err.code()) {
        SinkError::Rebind(err.message())
    } else {
        SinkError::Lost(err.message())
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
        let _ = unsafe { WaitForSingleObject(self.event.0, WAIT_TIMEOUT_MS) == WAIT_OBJECT_0 };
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

/// Opens the system default WASAPI shared-mode render endpoint on the current MTA thread.
pub(super) fn open(spec: &ReopenSpec) -> Result<OpenedSink, AudioOutputError> {
    // SAFETY: Caller initializes COM MTA via `ComGuard` on the worker thread; every COM interface
    // returned below is managed by `windows` smart wrappers.
    unsafe {
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .map_err(|e| AudioOutputError::OpenFailed(e.message()))?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|_| AudioOutputError::OpenFailed("no default audio output device".to_owned()))?;
        let client: IAudioClient = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| AudioOutputError::OpenFailed(e.message()))?;

        let (mut rate, mut channels) = (spec.sample_rate, spec.channels);
        if spec.negotiate_format
            && let Ok(mix_ptr) = client.GetMixFormat()
            && !mix_ptr.is_null()
        {
            let mix_rate = (*mix_ptr).nSamplesPerSec;
            let mix_channels = (*mix_ptr).nChannels;
            CoTaskMemFree(Some(mix_ptr.cast()));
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
        let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;

        if channels <= 2 {
            let format = WAVEFORMATEX {
                wFormatTag: match spec.format {
                    SampleFormat::I16 => WAVE_FORMAT_PCM,
                    SampleFormat::F32 => WAVE_FORMAT_IEEE_FLOAT,
                },
                nChannels: channels,
                nSamplesPerSec: rate,
                nAvgBytesPerSec: avg_bytes_per_sec,
                nBlockAlign: block_align,
                wBitsPerSample: bits_per_sample,
                cbSize: 0,
            };
            client
                .Initialize(AUDCLNT_SHAREMODE_SHARED, flags, buffer_hns, 0, &format, None)
                .map_err(|e| AudioOutputError::OpenFailed(e.message()))?;
        } else {
            let ext = WaveFormatExtensible {
                format: WAVEFORMATEX {
                    wFormatTag: WAVE_FORMAT_EXTENSIBLE,
                    nChannels: channels,
                    nSamplesPerSec: rate,
                    nAvgBytesPerSec: avg_bytes_per_sec,
                    nBlockAlign: block_align,
                    wBitsPerSample: bits_per_sample,
                    cbSize: 22,
                },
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
                .map_err(|e| AudioOutputError::OpenFailed(e.message()))?;
        }

        let event = OwnedEvent(
            CreateEventW(None, false, false, None)
                .map_err(|e| AudioOutputError::OpenFailed(e.message()))?,
        );
        client
            .SetEventHandle(event.0)
            .map_err(|e| AudioOutputError::OpenFailed(e.message()))?;
        let render: IAudioRenderClient = client
            .GetService()
            .map_err(|e| AudioOutputError::OpenFailed(e.message()))?;
        let buffer_frames = client
            .GetBufferSize()
            .map_err(|e| AudioOutputError::OpenFailed(e.message()))?;

        let default_changed = Arc::new(AtomicBool::new(false));
        let notifier_obj: IMMNotificationClient = DefaultDeviceNotifier {
            default_changed: default_changed.clone(),
            wake_event: event.0,
        }
        .into();
        let notifier = if enumerator.RegisterEndpointNotificationCallback(&notifier_obj).is_ok() {
            Some(notifier_obj)
        } else {
            None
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