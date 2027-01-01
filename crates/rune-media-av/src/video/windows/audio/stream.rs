//! Low-level Windows WASAPI render stream, `IMMNotificationClient` default-endpoint monitor,
//! per-stream `IAudioStreamVolume` de-click fade-out, and Win32 wake event helpers.

#![allow(unsafe_code)]

use super::super::super::pcm::decode_f32_samples;
use super::super::super::playout::heard_wait;
use super::super::mf::Sound;
use crate::win_com::mf::IMFSample;
use crate::audio::wasapi::{
    OwnedEvent, RenderBufferGuard, SHARED_STREAM_FLAGS, WasapiErrorKind, WasapiSampleFormat,
    classify_wasapi_hresult, is_wasapi_rebind_hresult, wave_format_ex, write_wasapi_f32_buffer,
};
use rune_core::time::Instant;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use crate::win_com::wasapi::{
    IAudioClient, IAudioClock, IAudioRenderClient, IAudioStreamVolume, IMMDevice,
    IMMDeviceEnumerator, IMMEndpoint, IMMNotificationClient, NotificationHandler,
    notification_client,
};
use crate::win_com::{ComResult, DxWrapper, HResult, hr_message, pwstr_to_string_and_free, wide_nul};
use rune_win32::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use rune_win32::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, DEVICE_STATE, DEVICE_STATE_ACTIVE, EDataFlow, ERole, eConsole,
    eMultimedia, eRender,
};
use rune_win32::Win32::System::Com::CLSCTX_ALL;
use rune_win32::Win32::System::Threading::{
    SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use rune_win32::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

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
    fn from_hr(err: HResult) -> Self {
        Self { kind: classify_wasapi_hresult(err.code()), message: hr_message(err) }
    }

    fn from_hr_with_message(err: HResult, message: impl Into<String>) -> Self {
        Self { kind: classify_wasapi_hresult(err.code()), message: message.into() }
    }

    fn other(message: impl Into<String>) -> Self {
        Self { kind: WasapiErrorKind::Other, message: message.into() }
    }
}

pub(super) fn create_wake_event() -> Result<Arc<OwnedEvent>, String> {
    OwnedEvent::create(false, false).map(Arc::new).map_err(hr_message)
}

pub(super) fn signal_event(event: &OwnedEvent) {
    // SAFETY: `event.0` is a live Win32 event handle owned by `OwnedEvent`.
    unsafe {
        SetEvent(event.0);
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
    let status = unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, timeout_ms) };
    if status == WAIT_OBJECT_0 {
        WaitResult::AudioReady
    } else if status == WAIT_OBJECT_0 + 1 {
        WaitResult::ControlWake
    } else {
        WaitResult::TimedOut
    }
}

pub(super) fn is_rebind_hresult(code: HResult) -> bool {
    is_wasapi_rebind_hresult(code.code())
}

fn device_id_string(device: &IMMDevice) -> Option<String> {
    // SAFETY: `device` is a live COM `IMMDevice` on this MTA thread.
    let raw = unsafe { device.GetId() }.ok()?;
    // SAFETY: `raw` was returned by `IMMDevice::GetId` and is owned uniquely here.
    let text = unsafe { pwstr_to_string_and_free(raw) };
    (!text.is_empty()).then_some(text)
}

/// Lock-free `IMMNotificationClient` that flags `default_changed` when Windows switches the
/// default render endpoint (`eConsole` or `eMultimedia`) and flags `endpoint_available` on device
/// arrival/activation while the worker is disconnected. Allocates nothing after construction.
struct DefaultDeviceNotifier {
    follow_default: bool,
    default_changed: Arc<AtomicBool>,
    endpoint_available: Arc<AtomicBool>,
    disconnected: Arc<AtomicBool>,
    closed: Arc<AtomicBool>,
    wake: Arc<OwnedEvent>,
}

impl NotificationHandler for DefaultDeviceNotifier {
    fn on_device_state_changed(&self, _device_id: Option<&[u16]>, state: DEVICE_STATE) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        if state == DEVICE_STATE_ACTIVE {
            if self.disconnected.load(Ordering::Acquire) {
                self.endpoint_available.store(true, Ordering::Release);
                signal_event(&self.wake);
            }
        } else if !self.disconnected.load(Ordering::Acquire) {
            signal_event(&self.wake);
        }
    }

    fn on_device_added(&self) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        if self.disconnected.load(Ordering::Acquire) {
            self.endpoint_available.store(true, Ordering::Release);
            signal_event(&self.wake);
        }
    }

    fn on_device_removed(&self, _device_id: Option<&[u16]>) {
        if !self.closed.load(Ordering::Acquire) && !self.disconnected.load(Ordering::Acquire) {
            signal_event(&self.wake);
        }
    }

    fn on_default_device_changed(&self, flow: EDataFlow, role: ERole) {
        if self.closed.load(Ordering::Acquire) || !self.follow_default {
            return;
        }
        if flow == eRender && (role == eConsole || role == eMultimedia) {
            self.default_changed.store(true, Ordering::Release);
            self.endpoint_available.store(true, Ordering::Release);
            signal_event(&self.wake);
        }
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
    closed: Arc<AtomicBool>,
}

impl DeviceMonitor {
    pub(super) fn new(wake: Arc<OwnedEvent>, follow_default: bool) -> Result<Self, String> {
        // SAFETY: Called on the MTA sound worker thread while `ComGuard` is live.
        let enumerator = unsafe { IMMDeviceEnumerator::create() }.map_err(hr_message)?;
        let default_changed = Arc::new(AtomicBool::new(false));
        let endpoint_available = Arc::new(AtomicBool::new(false));
        let disconnected = Arc::new(AtomicBool::new(false));
        let closed = Arc::new(AtomicBool::new(false));
        let notifier_obj = notification_client(DefaultDeviceNotifier {
            follow_default,
            default_changed: default_changed.clone(),
            endpoint_available: endpoint_available.clone(),
            disconnected: disconnected.clone(),
            closed: closed.clone(),
            wake,
        });
        // SAFETY: Registers a live COM notification client on `enumerator`; unregistered in `Drop`.
        unsafe { enumerator.RegisterEndpointNotificationCallback(&notifier_obj) }.map_err(
            |err| format!("failed to register WASAPI endpoint notifications: {}", hr_message(err)),
        )?;
        let notifier = Some(notifier_obj);
        Ok(Self { enumerator, notifier, default_changed, endpoint_available, disconnected, closed })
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
                .map_err(|err| OpenError::from_hr_with_message(err, "no sound output device"))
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

    fn target_endpoint(&self, device_id: Option<&str>) -> Result<IMMDevice, OpenError> {
        let Some(id) = device_id else {
            return self.default_endpoint();
        };
        let wide = wide_nul(id);
        // SAFETY: `self.enumerator` is a live COM enumerator on this MTA thread.
        unsafe {
            let device = self.enumerator.GetDevice(wide.as_ptr()).map_err(|err| {
                OpenError::from_hr_with_message(err, format!("audio output device '{id}' not found"))
            })?;
            if let Ok(endpoint) = device.cast::<IMMEndpoint>()
                && endpoint.GetDataFlow().ok() != Some(eRender)
            {
                return Err(OpenError::other(format!(
                    "device '{id}' is not an audio output endpoint"
                )));
            }
            if let Ok(state) = device.GetState()
                && state != DEVICE_STATE_ACTIVE
            {
                return Err(OpenError {
                    kind: WasapiErrorKind::EndpointNotFound,
                    message: format!("audio output device '{id}' is not active"),
                });
            }
            Ok(device)
        }
    }

    pub(super) fn open_stream(
        &self,
        sound: Sound,
        device_id: Option<&str>,
    ) -> Result<Stream, OpenError> {
        let device = self.target_endpoint(device_id)?;
        Stream::from_device(&device, sound)
    }
}

impl Drop for DeviceMonitor {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        if let Some(notifier) = self.notifier.take() {
            // SAFETY: Unregisters the notification client registered in `DeviceMonitor::new`
            // before `self.enumerator` and COM tear down. `IMMDeviceEnumerator` does not `AddRef`
            // the callback, so if unregistration fails, intentionally leak `notifier` (whose
            // `Arc`s keep `closed` and `wake` alive) so any stray late callback returns `S_OK`
            // without a use-after-free.
            if unsafe { self.enumerator.UnregisterEndpointNotificationCallback(&notifier) }.is_err()
            {
                std::mem::forget(notifier);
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
                device.Activate(CLSCTX_ALL, None).map_err(OpenError::from_hr)?;
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    SHARED_STREAM_FLAGS,
                    BUFFER.as_nanos() as i64 / 100,
                    0,
                    &format,
                    None,
                )
                .map_err(OpenError::from_hr)?;
            let event = OwnedEvent::create(false, false).map_err(OpenError::from_hr)?;
            client.SetEventHandle(event.0).map_err(OpenError::from_hr)?;
            let render: IAudioRenderClient =
                client.GetService().map_err(OpenError::from_hr)?;
            let frames = client.GetBufferSize().map_err(OpenError::from_hr)?;
            if frames == 0 {
                return Err(OpenError {
                    kind: WasapiErrorKind::EndpointCreateFailed,
                    message: "audio output device reported zero buffer frames".into(),
                });
            }
            let latency = Duration::from_nanos(
                (client.GetStreamLatency().unwrap_or(0).max(0) as u64).saturating_mul(100),
            );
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

    pub(super) fn current_padding(&self) -> ComResult<u32> {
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
                    if is_rebind_hresult(err) {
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
        self.stop_and_reset(restore_volume);
        interrupted
    }

    /// Writes `frames` interleaved `f32` frames from `src` into the WASAPI render buffer, marking
    /// `self.broken` on endpoint-invalidation HRESULTs. Returns `true` when committed.
    pub(super) fn write_f32_frames(&mut self, frames: u32, src: &[f32]) -> bool {
        if frames == 0 {
            return true;
        }
        // SAFETY: `self.render` is owned by this thread; callers bound `frames` by
        // `self.frames.saturating_sub(padding)`.
        let data = match unsafe { self.render.GetBuffer(frames) } {
            Ok(data) => data,
            Err(err) => {
                if is_rebind_hresult(err) {
                    self.broken = true;
                }
                return false;
            }
        };
        let buf_guard = RenderBufferGuard::new(&self.render);
        if data.is_null() {
            return false;
        }
        // SAFETY: `GetBuffer(frames)` succeeded for `self.format`, so non-null `data` points to
        // `frames * self.format.block_align` writable bytes valid until `buf_guard` releases it,
        // disjoint from initialized `src`.
        if unsafe { write_wasapi_f32_buffer(data, frames as usize, self.format, src) }.is_err() {
            return false;
        }
        match buf_guard.release(frames, 0) {
            Ok(()) => true,
            Err(err) => {
                if is_rebind_hresult(err) {
                    self.broken = true;
                }
                false
            }
        }
    }

    /// Stops and empties this stream's WASAPI render buffer, optionally restoring per-stream
    /// mixer volume to `1.0` while stopped.
    pub(super) fn stop_and_reset(&mut self, restore_volume: bool) {
        // SAFETY: Stops and empties this stream's WASAPI render buffer.
        unsafe {
            if let Err(err) = self.client.Stop()
                && is_rebind_hresult(err)
            {
                self.broken = true;
            }
            if let Err(err) = self.client.Reset()
                && is_rebind_hresult(err)
            {
                self.broken = true;
            }
        }
        if restore_volume && !self.broken && let Some((vol, levels)) = self.volume.as_mut() {
            levels.fill(1.0);
            // SAFETY: Restores full per-stream mixer gain while stopped; the next `Start()` fades
            // in smoothly per-frame in PCM via `Playout`.
            if let Err(err) = unsafe { vol.SetAllVolumes(levels) }
                && is_rebind_hresult(err)
            {
                self.broken = true;
            }
        }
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
        Duration::try_from_secs_f64(wait).ok().and_then(|d| now.checked_add(d)).unwrap_or(now)
    }
}

/// A decoded float sample's interleaved values.
pub(in super::super) fn samples(sample: &IMFSample) -> Option<Vec<f32>> {
    // SAFETY: the buffer is locked for the copy and unlocked unconditionally by
    // `MfBufferLockGuard` on return or unwind; Media Foundation promises neither alignment nor a
    // non-null pointer for an empty buffer, so the bytes are read as bytes.
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer().ok()?;
        let (mut base, mut len) = (std::ptr::null_mut(), 0u32);
        buffer.Lock(&mut base, None, Some(&mut len)).ok()?;
        let _lock = super::super::mf::MfBufferLockGuard::OneD(&buffer);
        let len = usize::try_from(len).ok().filter(|&n| n <= isize::MAX as usize)?;
        let bytes: &[u8] = if base.is_null() || len == 0 {
            &[]
        } else {
            std::slice::from_raw_parts(base, len)
        };
        Some(decode_f32_samples(bytes))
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