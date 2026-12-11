//! Low-level Windows WASAPI render stream, `IMMNotificationClient` default-endpoint monitor,
//! per-stream `IAudioStreamVolume` de-click fade-out, and Win32 wake event helpers.

#![allow(unsafe_code)]

use super::super::super::playout::heard_wait;
use super::super::mf::Sound;
use crate::audio::wasapi::{
    OwnedEvent, SHARED_STREAM_FLAGS, WasapiErrorKind, WasapiSampleFormat, classify_wasapi_hresult,
    is_wasapi_rebind_hresult, wave_format_ex,
};
use rune_core::time::Instant;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use windows::Win32::Foundation::{HANDLE, PROPERTYKEY, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, DEVICE_STATE, DEVICE_STATE_ACTIVE, EDataFlow, ERole, IAudioClient,
    IAudioClock, IAudioRenderClient, IAudioStreamVolume, IMMDevice, IMMDeviceEnumerator,
    IMMNotificationClient, IMMNotificationClient_Impl, MMDeviceEnumerator, eConsole, eMultimedia,
    eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::Threading::{
    CreateEventW, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::core::{HRESULT, PCWSTR};
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

/// The device's buffer: long enough to ride out a busy decoder, short enough to react.
const BUFFER: Duration = Duration::from_millis(100);
/// Number of raised-cosine steps used to ramp `IAudioStreamVolume` to zero before `Stop()`.
const FADE_OUT_STEPS: usize = 4;
/// Delay between per-stream fade-out volume steps.
const FADE_OUT_STEP: Duration = Duration::from_millis(2);
/// Brief settle time after setting per-stream volume to zero so one mixer quantum outputs silence
/// before `IAudioClient::Stop()`.
const FADE_OUT_SETTLE: Duration = Duration::from_millis(10);

/// Outcome of waiting on the WASAPI render event and the worker control wake event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WaitResult {
    /// WASAPI's render event signaled that buffer space may be ready.
    AudioReady,
    /// Control or device-notification wake event signaled.
    ControlWake,
    /// Wait timed out (or returned an unexpected wait status).
    TimedOut,
}

/// Classified failure while opening the default WASAPI render endpoint.
pub(super) struct OpenError {
    pub(super) kind: WasapiErrorKind,
    pub(super) message: String,
}

impl OpenError {
    fn from_windows(err: &windows::core::Error) -> Self {
        Self { kind: classify_wasapi_hresult(err.code().0), message: err.message() }
    }

    fn from_windows_with_message(err: &windows::core::Error, message: impl Into<String>) -> Self {
        Self { kind: classify_wasapi_hresult(err.code().0), message: message.into() }
    }

    fn other(message: impl Into<String>) -> Self {
        Self { kind: WasapiErrorKind::Other, message: message.into() }
    }
}

pub(super) fn create_wake_event() -> Result<Arc<OwnedEvent>, String> {
    // SAFETY: Creates a new auto-reset kernel event handle owned by `OwnedEvent`.
    let handle = unsafe { CreateEventW(None, false, false, None) }.map_err(|e| e.message())?;
    Ok(Arc::new(OwnedEvent(handle)))
}

pub(super) fn signal_event(event: &OwnedEvent) {
    // SAFETY: `event.0` is a live Win32 event handle owned by `OwnedEvent`.
    unsafe {
        SetEvent(event.0).ok();
    }
}

pub(super) fn wait_control(event: &OwnedEvent, timeout_ms: u32) {
    // SAFETY: `event.0` is a live Win32 event handle owned by `OwnedEvent`.
    let _waited = unsafe { WaitForSingleObject(event.0, timeout_ms) };
}

/// Waits for either WASAPI's render event or the control wake event.
pub(super) fn wait_audio_or_control(
    audio_event: HANDLE,
    control_event: HANDLE,
    timeout_ms: u32,
) -> WaitResult {
    let handles = [audio_event, control_event];
    // SAFETY: Both handles are live Win32 event handles valid for the duration of the wait.
    let status = unsafe { WaitForMultipleObjects(&handles, false, timeout_ms) };
    if status == WAIT_OBJECT_0 {
        WaitResult::AudioReady
    } else if status.0 == WAIT_OBJECT_0.0 + 1 {
        WaitResult::ControlWake
    } else {
        WaitResult::TimedOut
    }
}

pub(super) fn is_rebind_hresult(code: HRESULT) -> bool {
    is_wasapi_rebind_hresult(code.0)
}

fn device_id_string(device: &IMMDevice) -> Option<String> {
    // SAFETY: `device` is a live COM `IMMDevice` on this MTA thread.
    let raw = unsafe { device.GetId() }.ok()?;
    if raw.is_null() {
        return None;
    }
    // SAFETY: `raw` is a NUL-terminated UTF-16 string allocated by COM (`CoTaskMemAlloc`).
    let text = unsafe { raw.to_string() }.unwrap_or_default();
    // SAFETY: Frees the COM-allocated endpoint ID string once.
    unsafe { CoTaskMemFree(Some(raw.0.cast())) };
    (!text.is_empty()).then_some(text)
}

/// Lock-free `IMMNotificationClient` that flags `default_changed` when Windows switches the
/// default render endpoint (`eConsole` or `eMultimedia`) and flags `endpoint_available` on device
/// arrival/activation while the worker is disconnected. Allocates nothing after construction.
#[windows::core::implement(IMMNotificationClient)]
struct DefaultDeviceNotifier {
    default_changed: Arc<AtomicBool>,
    endpoint_available: Arc<AtomicBool>,
    disconnected: Arc<AtomicBool>,
    wake: Arc<OwnedEvent>,
}

impl IMMNotificationClient_Impl for DefaultDeviceNotifier_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, state: DEVICE_STATE) -> windows::core::Result<()> {
        if state == DEVICE_STATE_ACTIVE {
            if self.disconnected.load(Ordering::Acquire) {
                self.endpoint_available.store(true, Ordering::Release);
                signal_event(&self.wake);
            }
        } else if !self.disconnected.load(Ordering::Acquire) {
            signal_event(&self.wake);
        }
        Ok(())
    }

    fn OnDeviceAdded(&self, _: &PCWSTR) -> windows::core::Result<()> {
        if self.disconnected.load(Ordering::Acquire) {
            self.endpoint_available.store(true, Ordering::Release);
            signal_event(&self.wake);
        }
        Ok(())
    }

    fn OnDeviceRemoved(&self, _: &PCWSTR) -> windows::core::Result<()> {
        if !self.disconnected.load(Ordering::Acquire) {
            signal_event(&self.wake);
        }
        Ok(())
    }

    fn OnDefaultDeviceChanged(
        &self,
        flow: EDataFlow,
        role: ERole,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        if flow == eRender && (role == eConsole || role == eMultimedia) {
            self.default_changed.store(true, Ordering::Release);
            self.endpoint_available.store(true, Ordering::Release);
            signal_event(&self.wake);
        }
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> windows::core::Result<()> {
        Ok(())
    }
}

/// Owns the `IMMDeviceEnumerator` and its registered `IMMNotificationClient` for the lifetime of
/// one sound worker thread.
pub(super) struct DeviceMonitor {
    enumerator: IMMDeviceEnumerator,
    notifier: Option<IMMNotificationClient>,
    default_changed: Arc<AtomicBool>,
    endpoint_available: Arc<AtomicBool>,
    disconnected: Arc<AtomicBool>,
}

impl DeviceMonitor {
    pub(super) fn new(wake: Arc<OwnedEvent>) -> Result<Self, String> {
        // SAFETY: Called on the MTA sound worker thread while `ComGuard` is live.
        let enumerator: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
                .map_err(|e| e.message())?;
        let default_changed = Arc::new(AtomicBool::new(false));
        let endpoint_available = Arc::new(AtomicBool::new(false));
        let disconnected = Arc::new(AtomicBool::new(false));
        let notifier_obj: IMMNotificationClient = DefaultDeviceNotifier {
            default_changed: default_changed.clone(),
            endpoint_available: endpoint_available.clone(),
            disconnected: disconnected.clone(),
            wake,
        }
        .into();
        // SAFETY: Registers a live COM notification client on `enumerator`; unregistered in `Drop`.
        let notifier =
            if unsafe { enumerator.RegisterEndpointNotificationCallback(&notifier_obj) }.is_ok() {
                Some(notifier_obj)
            } else {
                None
            };
        Ok(Self { enumerator, notifier, default_changed, endpoint_available, disconnected })
    }

    pub(super) fn set_disconnected(&self, disconnected: bool) {
        self.disconnected.store(disconnected, Ordering::Release);
    }

    pub(super) fn default_changed(&self) -> bool {
        self.default_changed.load(Ordering::Acquire)
    }

    pub(super) fn default_changed_flag(&self) -> &AtomicBool {
        &self.default_changed
    }

    pub(super) fn take_default_changed(&self) -> bool {
        self.default_changed.swap(false, Ordering::AcqRel)
    }

    pub(super) fn take_endpoint_available(&self) -> bool {
        self.endpoint_available.swap(false, Ordering::AcqRel)
    }

    fn default_endpoint(&self) -> Result<IMMDevice, OpenError> {
        // SAFETY: `self.enumerator` is a live COM enumerator on this MTA thread. Prefer
        // `eMultimedia` for video/media playback and fall back to `eConsole`.
        unsafe {
            self.enumerator
                .GetDefaultAudioEndpoint(eRender, eMultimedia)
                .or_else(|_| self.enumerator.GetDefaultAudioEndpoint(eRender, eConsole))
                .map_err(|err| OpenError::from_windows_with_message(&err, "no sound output device"))
        }
    }

    pub(super) fn default_endpoint_differs(&self, current_id: Option<&str>) -> bool {
        let Ok(device) = self.default_endpoint() else {
            return true;
        };
        let next_id = device_id_string(&device);
        match (current_id, next_id.as_deref()) {
            (Some(cur), Some(next)) => cur != next,
            _ => true,
        }
    }

    pub(super) fn open_stream(&self, sound: Sound) -> Result<Stream, OpenError> {
        let device = self.default_endpoint()?;
        Stream::from_device(&device, sound)
    }
}

impl Drop for DeviceMonitor {
    fn drop(&mut self) {
        if let Some(notifier) = self.notifier.take() {
            // SAFETY: Unregisters the notification client registered in `DeviceMonitor::new`
            // before `self.enumerator` and COM tear down.
            unsafe {
                self.enumerator.UnregisterEndpointNotificationCallback(&notifier).ok();
            }
        }
    }
}

pub(super) struct Stream {
    pub(super) client: IAudioClient,
    pub(super) render: IAudioRenderClient,
    volume: Option<(IAudioStreamVolume, Vec<f32>)>,
    pub(super) format: WasapiSampleFormat,
    pub(super) frames: u32,
    latency: Duration,
    /// The device's position counter and its ticks per second, when available.
    position: Option<(IAudioClock, u64)>,
    /// Endpoint ID (`IMMDevice::GetId`) used to avoid duplicate reopens when Windows fires both
    /// `eConsole` and `eMultimedia` notifications for the same device switch.
    pub(super) device_id: Option<String>,
    /// Set once WASAPI returns an endpoint-invalidation HRESULT so teardown skips sleeping.
    pub(super) broken: bool,
    /// Declared last so the audio interfaces that signal it are released before it closes.
    pub(super) event: OwnedEvent,
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: Ensures playback stops before releasing COM interfaces and closing `self.event`.
        unsafe {
            self.client.Stop().ok();
        }
    }
}

impl Stream {
    fn from_device(device: &IMMDevice, sound: Sound) -> Result<Self, OpenError> {
        if sound.rate == 0 {
            return Err(OpenError::other("invalid audio sample rate"));
        }
        let sample_format = WasapiSampleFormat::ieee_float(sound.channels)
            .map_err(|_| OpenError::other("invalid audio channel count"))?;
        let avg_bytes_per_sec = sound
            .rate
            .checked_mul(u32::from(sample_format.block_align))
            .ok_or_else(|| OpenError::other("audio byte rate overflow"))?;
        let format = wave_format_ex(
            sample_format.format_tag,
            sample_format.channels,
            sound.rate,
            avg_bytes_per_sec,
            sample_format.block_align,
            sample_format.bits_per_sample,
            0,
        );
        let device_id = device_id_string(device);
        // SAFETY: COM calls on this MTA thread's objects; `format` describes validated interleaved
        // 32-bit IEEE float PCM.
        unsafe {
            let client: IAudioClient =
                device.Activate(CLSCTX_ALL, None).map_err(|e| OpenError::from_windows(&e))?;
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    SHARED_STREAM_FLAGS,
                    BUFFER.as_nanos() as i64 / 100,
                    0,
                    &format,
                    None,
                )
                .map_err(|e| OpenError::from_windows(&e))?;
            let event = OwnedEvent(
                CreateEventW(None, false, false, None).map_err(|e| OpenError::from_windows(&e))?,
            );
            client.SetEventHandle(event.0).map_err(|e| OpenError::from_windows(&e))?;
            let render: IAudioRenderClient =
                client.GetService().map_err(|e| OpenError::from_windows(&e))?;
            let frames = client.GetBufferSize().map_err(|e| OpenError::from_windows(&e))?;
            if frames == 0 {
                return Err(OpenError {
                    kind: WasapiErrorKind::EndpointCreateFailed,
                    message: "audio output device reported zero buffer frames".into(),
                });
            }
            let latency =
                Duration::from_nanos(client.GetStreamLatency().unwrap_or(0).max(0) as u64 * 100);
            let position = client
                .GetService::<IAudioClock>()
                .ok()
                .and_then(|c| c.GetFrequency().ok().filter(|f| *f > 0).map(|f| (c, f)));
            let volume = client.GetService::<IAudioStreamVolume>().ok().and_then(|vol| {
                let count = vol.GetChannelCount().ok()? as usize;
                (count > 0).then(|| (vol, vec![1.0_f32; count]))
            });
            Ok(Self {
                client,
                render,
                volume,
                format: sample_format,
                frames,
                latency,
                position,
                device_id,
                broken: false,
                event,
            })
        }
    }

    pub(super) fn current_padding(&self) -> windows::core::Result<u32> {
        // SAFETY: `self.client` is an initialized WASAPI client owned by this thread.
        unsafe { self.client.GetCurrentPadding() }
    }

    /// Smoothly fades this stream's per-stream mixer volume (`IAudioStreamVolume`) to zero before
    /// `Stop()` + `Reset()`, eliminating hardware pause/stop/seek/mute clicks without affecting
    /// other streams in the process.
    ///
    /// Inter-step waits are cancelable on `cancel_wake` and abort immediately when `cancel_flag`
    /// is set so shutdown or control edits never block waiting on a disappearing device; returns
    /// `true` if interrupted.
    pub(super) fn fade_out_and_stop(
        &mut self,
        ramp_volume: bool,
        restore_volume: bool,
        cancel_wake: &OwnedEvent,
        cancel_flag: &AtomicBool,
    ) -> bool {
        let mut interrupted = false;
        if ramp_volume && let Some((vol, levels)) = self.volume.as_mut() {
            for step in 1..=FADE_OUT_STEPS {
                if cancel_flag.load(Ordering::Acquire) {
                    interrupted = true;
                    break;
                }
                let level = if step == FADE_OUT_STEPS {
                    0.0
                } else {
                    let t = step as f32 / FADE_OUT_STEPS as f32;
                    0.5 * (1.0 + (std::f32::consts::PI * t).cos())
                };
                levels.fill(level);
                // SAFETY: `vol` is owned by this MTA thread and `levels.len()` matches
                // `GetChannelCount()`.
                if let Err(err) = unsafe { vol.SetAllVolumes(levels) } {
                    if is_rebind_hresult(err.code()) {
                        self.broken = true;
                    }
                    break;
                }
                if cancel_flag.load(Ordering::Acquire) {
                    interrupted = true;
                    break;
                }
                let delay = if step < FADE_OUT_STEPS { FADE_OUT_STEP } else { FADE_OUT_SETTLE };
                let delay_ms = u32::try_from(delay.as_millis()).unwrap_or(u32::MAX);
                // SAFETY: `cancel_wake.0` is a live Win32 event handle owned by `OwnedEvent`.
                if unsafe { WaitForSingleObject(cancel_wake.0, delay_ms) } == WAIT_OBJECT_0
                    || cancel_flag.load(Ordering::Acquire)
                {
                    interrupted = true;
                    break;
                }
            }
        }
        // SAFETY: Stops and empties this stream's WASAPI render buffer.
        unsafe {
            if let Err(err) = self.client.Stop()
                && is_rebind_hresult(err.code())
            {
                self.broken = true;
            }
            if let Err(err) = self.client.Reset()
                && is_rebind_hresult(err.code())
            {
                self.broken = true;
            }
        }
        if restore_volume && !self.broken && let Some((vol, levels)) = self.volume.as_mut() {
            levels.fill(1.0);
            // SAFETY: Restores full per-stream mixer gain while stopped; the next `Start()` fades
            // in smoothly per-frame in PCM via `Playout`.
            if let Err(err) = unsafe { vol.SetAllVolumes(levels) }
                && is_rebind_hresult(err.code())
            {
                self.broken = true;
            }
        }
        interrupted
    }

    /// When the next sample written will be heard. Running, uses `IAudioClock::GetPosition`
    /// (written frames minus played, extrapolated with QPC); else falls back to the buffer
    /// padding, stream latency, and learned start bias.
    pub(super) fn heard(
        &self,
        now: Instant,
        written: u64,
        padding: u32,
        rate: f64,
        running: bool,
        bias: f64,
    ) -> Instant {
        let reading = self.position.as_ref().filter(|_| running).and_then(|(clock, frequency)| {
            let (mut position, mut counter) = (0u64, 0u64);
            // SAFETY: reads into locals from this stream's clock.
            unsafe { clock.GetPosition(&mut position, Some(&mut counter)) }.ok()?;
            Some((position, *frequency, counter))
        });
        let qpc = reading.map(|_| query_performance_counter());
        let wait = heard_wait(self.latency, padding, rate, bias, written, reading, qpc);
        now + Duration::from_secs_f64(wait)
    }
}

/// Current performance counter and its frequency, for extrapolating `IAudioClock::GetPosition`.
fn query_performance_counter() -> (i64, i64) {
    let (mut count, mut frequency) = (0i64, 0i64);
    // SAFETY: plain reads of the performance counter into locals.
    unsafe {
        QueryPerformanceCounter(&mut count);
        QueryPerformanceFrequency(&mut frequency);
    }
    (count, frequency)
}