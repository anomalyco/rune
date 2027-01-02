//! Cross-platform streaming PCM audio output: a cheap, cloneable [`AudioOutput`] handle
//! supporting both non-blocking buffered push (`i16` / `f32` interleaved PCM) and low-latency
//! real-time pull / render callbacks ([`AudioOutputSpec::on_render`]), with device format
//! negotiation, OS buffer-acceptance tracking, transparent default-device rebind, post-buffer
//! volume/mute, monotonic latency-adjusted playback timing, non-blocking `Drop`, and automatic
//! headless silent fallback.
//!
//! Callers normally reach these types through `rune`, which re-exports them.

#[cfg(any(target_os = "macos", target_os = "ios"))]
mod apple;
mod buffer;
pub(crate) mod clip;
#[cfg(any(target_os = "macos", target_os = "ios", test))]
pub(crate) mod coreaudio;
#[cfg(target_os = "macos")]
mod coreaudio_hal;
mod fake_devices;
pub(crate) mod input;
#[cfg(target_os = "ios")]
pub(crate) mod ios;
#[cfg(target_os = "linux")]
mod linux;
mod machine;
#[cfg(target_os = "macos")]
mod macos;
pub(crate) mod mixer;
mod output_devices;
mod render;
pub(crate) mod scrub;
mod silent;
mod spec;
mod timestamp;
mod types;
#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "ios",
    all(target_os = "windows", feature = "windows-media")
)))]
mod unsupported;
#[cfg(any(all(target_os = "windows", feature = "windows-media"), test))]
pub(crate) mod wasapi;
mod watcher;
pub(crate) mod waveform;
#[cfg(all(target_os = "windows", feature = "windows-media"))]
mod windows;
mod worker;

pub use clip::{AudioClip, AudioClipError, AudioClipPlayer, AudioLoopBounds, AudioTrim};
pub use input::{
    AudioInputCallback, AudioInputConfig, AudioInputDevice, AudioInputError, AudioInputFeeder,
    AudioInputInfo, AudioInputInfoCallback, AudioInputState, AudioInputStream,
    list_audio_input_devices, list_audio_input_devices_async,
};
pub use mixer::{
    AudioMixerOutput, MixerConfig, MixerError, MixerEvent, MixerEventKind, MultiTrackMixer,
    OutputLimiter, SoloMode, TrackConfig, TrackHandle, TrackId, TrackRole,
};
pub use fake_devices::{FakeAudioDevices, FakeAudioDevicesGuard};
pub use output_devices::{
    AudioOutputDevice, list_audio_output_devices, list_audio_output_devices_async,
};
#[cfg(any(target_os = "linux", test))]
pub(crate) use output_devices::pulse_sink_param;
pub use watcher::{AudioDeviceEvent, AudioDeviceWatcher};
pub use render::{AudioRenderCallback, AudioRenderInfo};
pub use scrub::{
    CallbackPcmSource, PcmWindowSource, PcmWindowStreamer, ScrubError, ShuttleConfig,
    ShuttleEffect, ShuttleEffects, ShuttleEvent, ShuttleRate, ShuttleState, ShuttleTransport,
    StreamingPcmRing, WindowStreamConfig, step_shuttle,
};
pub use spec::AudioOutputSpec;
pub use types::{
    AudioBackend, AudioEvent, AudioOutputError, AudioOutputState, AudioPosition, AudioPushError,
    SampleFormat,
};
pub use waveform::{
    BeatMarker, WaveformBin, WaveformBuilder, WaveformConfig, WaveformError, WaveformJob,
    WaveformLevel, WaveformMipmap, WaveformProgress, WaveformState,
};

pub(crate) use spec::{OpenedSink, ReopenSpec, SinkDevice, SinkError, SinkWaker, ValidatedSpec};

use buffer::PcmBuffer;
use machine::{Event, step};
use rune_core::time::Instant;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use worker::{Inner, Shared, apply_event};

#[cfg(target_os = "ios")]
use ios as backend;
#[cfg(target_os = "linux")]
use linux as backend;
#[cfg(target_os = "macos")]
use macos as backend;
#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "ios",
    all(target_os = "windows", feature = "windows-media")
)))]
use unsupported as backend;
#[cfg(all(target_os = "windows", feature = "windows-media"))]
use windows as backend;

/// Minimum supported sample rate in Hz.
pub(crate) const MIN_SAMPLE_RATE: u32 = 8_000;
/// Maximum supported sample rate in Hz.
pub(crate) const MAX_SAMPLE_RATE: u32 = 192_000;
/// Minimum supported channel count.
pub(crate) const MIN_CHANNELS: u16 = 1;
/// Maximum supported channel count.
pub(crate) const MAX_CHANNELS: u16 = 8;
/// Maximum unread events retained before dropping the oldest.
pub(super) const MAX_EVENTS: usize = 64;
/// Latency-polling cadence during non-blocking drain or while waiting for device dry-out.
pub(super) const DRAIN_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Injectable monotonic clock used by the state machine and silent sink.
pub(crate) type ClockFn = Arc<dyn Fn() -> Instant + Send + Sync>;

/// Factory closure opening (or reopening after a default output device change) a platform sink.
pub(crate) type ReopenFn =
    Arc<dyn Fn(&ReopenSpec) -> Result<OpenedSink, AudioOutputError> + Send + Sync>;

static HEADLESS_AUDIO: AtomicBool = AtomicBool::new(false);
rune_core::tls::thread_local! {
    static HEADLESS_AUDIO_LOCAL: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Configures whether [`AudioOutput::open`] automatically falls back to [`AudioOutput::open_silent`]
/// instead of touching host audio hardware.
///
/// `rune` enables this automatically during headless runs (`rune::is_headless()`, `--snap`,
/// `--script`, `--tree`, `--html`, and `App::headless_runtime`). Standalone `rune-media-av` callers
/// default to `false`.
pub fn set_headless_audio(headless: bool) {
    HEADLESS_AUDIO.store(headless, Ordering::Relaxed);
}

/// Returns whether [`AudioOutput::open`] currently falls back to [`AudioOutput::open_silent`].
pub fn is_headless_audio() -> bool {
    HEADLESS_AUDIO_LOCAL
        .try_with(std::cell::Cell::get)
        .ok()
        .flatten()
        .unwrap_or_else(|| HEADLESS_AUDIO.load(Ordering::Relaxed))
}

/// Thread-local headless override so parallel unit tests in `rune` and `rune-media-av` never leak
/// headless audio state across threads.
#[doc(hidden)]
pub fn set_headless_audio_for_thread(headless: Option<bool>) {
    HEADLESS_AUDIO_LOCAL.with(|cell| cell.set(headless));
}

/// Replaces the thread-local headless override and returns its previous value so scoped runs can
/// restore it on drop (including during unwind).
#[doc(hidden)]
pub fn swap_headless_audio_for_thread(headless: Option<bool>) -> Option<bool> {
    HEADLESS_AUDIO_LOCAL.with(|cell| cell.replace(headless))
}

/// Cloneable, thread-safe streaming PCM audio output with a monotonic playback clock.
///
/// All post-open methods — including `Drop` — are non-blocking and safe to call from any thread.
/// Volume and mute are applied after buffering/rendering so UI slider changes take effect on the
/// next write quantum.
#[derive(Clone)]
pub struct AudioOutput {
    shared: Arc<Shared>,
}

impl fmt::Debug for AudioOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let g = self.shared.lock_inner();
        f.debug_struct("AudioOutput")
            .field("device_id", &self.shared.device_id)
            .field("backend", &self.shared.backend)
            .field("format", &self.shared.format)
            .field("sample_rate", &self.shared.sample_rate())
            .field("channels", &self.shared.channels())
            .field("pull_mode", &self.shared.is_pull_mode())
            .field("state", &g.phase.public_state())
            .finish()
    }
}

impl AudioOutput {
    /// Opens a real OS audio output stream for `spec`, or automatically falls back to
    /// [`AudioOutput::open_silent`] when headless ([`is_headless_audio`] / `rune::is_headless()`).
    ///
    /// Returns [`AudioOutputError::Unsupported`] on platforms without a native backend when not
    /// headless.
    pub fn open(spec: AudioOutputSpec) -> Result<Self, AudioOutputError> {
        let validated = spec.validate()?;
        if let Some(fake) = fake_devices::installed_fake() {
            return fake.open_output(validated, Arc::new(rune_core::time::now));
        }
        if is_headless_audio() {
            let clock: ClockFn = Arc::new(rune_core::time::now);
            let device = Box::new(silent::SilentDevice::new(&validated, clock.clone()));
            return Self::from_device(validated, device, clock);
        }
        if !backend::IS_SUPPORTED {
            return Err(AudioOutputError::Unsupported);
        }
        let opener: ReopenFn = Arc::new(backend::open);
        let shared = Shared::new_from_opener(validated, opener, Arc::new(rune_core::time::now))?;
        Ok(Self { shared })
    }

    /// Opens a silent clock-paced virtual output that works on every platform (including `wasm32`)
    /// without opening any OS audio device or producing sound.
    pub fn open_silent(spec: AudioOutputSpec) -> Result<Self, AudioOutputError> {
        let validated = spec.validate()?;
        let clock: ClockFn = Arc::new(rune_core::time::now);
        let device = Box::new(silent::SilentDevice::new(&validated, clock.clone()));
        Self::from_device(validated, device, clock)
    }

    pub(crate) fn from_device(
        spec: ValidatedSpec,
        device: Box<dyn SinkDevice>,
        clock: ClockFn,
    ) -> Result<Self, AudioOutputError> {
        Ok(Self {
            shared: Shared::new_with_device(spec, device, None, clock)?,
        })
    }

    #[cfg(test)]
    pub(crate) fn from_device_with_reopen(
        spec: ValidatedSpec,
        device: Box<dyn SinkDevice>,
        reopen: ReopenFn,
        clock: ClockFn,
    ) -> Result<Self, AudioOutputError> {
        Ok(Self {
            shared: Shared::new_with_device(spec, device, Some(reopen), clock)?,
        })
    }

    fn downgrade(&self) -> std::sync::Weak<Shared> {
        Arc::downgrade(&self.shared)
    }

    /// Pinned output device ID requested via [`AudioOutputSpec::device_id`], or `None` when
    /// following the system default output.
    pub fn device_id(&self) -> Option<String> {
        self.shared.device_id.clone()
    }

    /// Sample encoding of this stream.
    pub fn format(&self) -> SampleFormat {
        self.shared.format
    }

    /// Active (possibly negotiated) sample rate in Hz.
    pub fn sample_rate(&self) -> u32 {
        self.shared.sample_rate()
    }

    /// Active (possibly negotiated) interleaved channel count per frame.
    pub fn channels(&self) -> u16 {
        self.shared.channels()
    }

    /// Backend driving this output.
    pub fn backend(&self) -> AudioBackend {
        self.shared.backend
    }

    /// Whether this output was opened in pull / render callback mode ([`AudioOutputSpec::on_render`]).
    pub fn is_pull_mode(&self) -> bool {
        self.shared.is_pull_mode()
    }

    /// Total push ring-buffer capacity in frames (`0` in pull mode).
    pub fn capacity_frames(&self) -> usize {
        self.shared.capacity_frames()
    }

    /// Frames that can be pushed right now without returning [`AudioPushError::Full`] (`0` in pull mode).
    pub fn free_frames(&self) -> usize {
        if self.shared.is_pull_mode() {
            return 0;
        }
        self.shared.sync_inline();
        self.shared.lock_inner().buffer.free_frames()
    }

    /// Bytes that can be pushed right now without returning [`AudioPushError::Full`] (`0` in pull mode).
    pub fn free_bytes(&self) -> usize {
        if self.shared.is_pull_mode() {
            return 0;
        }
        self.shared.sync_inline();
        self.shared.lock_inner().buffer.free_bytes()
    }

    /// Whether the ring buffer currently has room for at least `frames` whole frames.
    pub fn has_capacity(&self, frames: usize) -> bool {
        self.free_frames() >= frames
    }

    fn push_typed<T>(
        &self,
        expected: SampleFormat,
        samples: &[T],
        push: impl FnOnce(&mut PcmBuffer) -> Result<usize, AudioPushError>,
    ) -> Result<usize, AudioPushError> {
        let format = self.shared.format;
        let channels = usize::from(self.shared.channels());
        self.shared.push_with(
            || {
                if format != expected {
                    return Err(AudioPushError::FormatMismatch);
                }
                samples
                    .len()
                    .is_multiple_of(channels)
                    .then_some(())
                    .ok_or(AudioPushError::Unaligned)
            },
            push,
        )
    }

    /// Pushes interleaved little-endian PCM bytes without blocking. Returns the number of bytes
    /// accepted (always a whole number of frames).
    pub fn push_bytes(&self, pcm: &[u8]) -> Result<usize, AudioPushError> {
        let frame_bytes = self.shared.frame_bytes();
        self.shared.push_with(
            || {
                pcm.len()
                    .is_multiple_of(frame_bytes)
                    .then_some(())
                    .ok_or(AudioPushError::Unaligned)
            },
            |buf| buf.push_bytes(pcm),
        )
    }

    /// Pushes interleaved `i16` samples without blocking. Returns the number of frames accepted.
    pub fn push_i16(&self, samples: &[i16]) -> Result<usize, AudioPushError> {
        self.push_typed(SampleFormat::I16, samples, |buf| buf.push_i16(samples))
    }

    /// Pushes interleaved `f32` samples without blocking. Returns the number of frames accepted.
    pub fn push_f32(&self, samples: &[f32]) -> Result<usize, AudioPushError> {
        self.push_typed(SampleFormat::F32, samples, |buf| buf.push_f32(samples))
    }

    fn apply_control(&self, make_event: impl FnOnce(&mut Inner, Instant) -> Event) {
        self.shared.sync_inline();
        let now = (self.shared.clock)();
        let rate = self.shared.sample_rate();
        let outcome = {
            let mut g = self.shared.lock_inner();
            let event = make_event(&mut g, now);
            apply_event(&mut g, rate, event)
        };
        self.shared.finish_outcome(outcome);
        self.shared.sync_inline();
    }

    /// Starts or resumes playback without blocking.
    pub fn play(&self) {
        self.shared.sync_inline();
        let now = (self.shared.clock)();
        let rate = self.shared.sample_rate();
        let outcome = {
            let mut g = self.shared.lock_inner();
            let mut outcome = apply_event(&mut g, rate, Event::Play { now });
            if matches!(
                g.phase,
                machine::Phase::Playing { .. }
                    | machine::Phase::Draining { .. }
                    | machine::Phase::Interrupted { .. }
            ) {
                g.resume_requested = true;
                outcome.wake_worker = true;
            }
            outcome
        };
        self.shared.finish_outcome(outcome);
        self.shared.sync_inline();
    }

    /// Pauses playback without dropping queued audio: flushes the device immediately and rewinds
    /// unheard device-buffered frames (or rolls the pull callback cursor back to the heard frame).
    pub fn pause(&self) {
        self.apply_control(|g, now| {
            g.resume_requested = false;
            Event::Pause { now }
        });
    }

    /// Discards all queued and device-buffered audio and resets the playback clock (and pull
    /// render frame index) to zero.
    pub fn flush(&self) {
        self.apply_control(|g, now| {
            g.flush_seq = g.flush_seq.wrapping_add(1);
            Event::Flush { now }
        });
    }

    /// Signals end of stream and drains all queued / device-buffered audio without blocking.
    /// In pull mode, stops invoking the render callback and drains already-accepted OS frames.
    pub fn finish(&self) {
        let pull_mode = self.shared.is_pull_mode();
        self.apply_control(|g, now| {
            let has_buffered = !pull_mode && !g.buffer.is_empty();
            Event::Finish { now, has_buffered }
        });
    }

    /// Sets the post-buffer linear gain in `0.0..=1.0`. Non-finite values are ignored.
    pub fn set_volume(&self, volume: f32) {
        if !volume.is_finite() {
            return;
        }
        self.shared.lock_inner().volume = volume.clamp(0.0, 1.0);
    }

    /// Current linear volume gain in `0.0..=1.0`.
    pub fn volume(&self) -> f32 {
        self.shared.lock_inner().volume
    }

    /// Mutes or unmutes playback after buffering/rendering without dropping queued audio.
    pub fn set_muted(&self, muted: bool) {
        self.shared.lock_inner().muted = muted;
    }

    /// Whether playback is currently muted.
    pub fn muted(&self) -> bool {
        self.shared.lock_inner().muted
    }

    /// Current lifecycle state of this output.
    pub fn state(&self) -> AudioOutputState {
        self.shared.sync_inline();
        self.shared.lock_inner().phase.public_state()
    }

    /// Whether audio is currently playing or draining out to the device.
    pub fn is_playing(&self) -> bool {
        self.shared.sync_inline();
        self.shared.lock_inner().phase.is_playing()
    }

    /// Whether playback is currently suspended by an operating-system audio-session interruption.
    pub fn is_interrupted(&self) -> bool {
        self.shared.sync_inline();
        self.shared.lock_inner().phase.is_interrupted()
    }

    /// Whether a paused or interrupted stream was draining (`finish()` was called) and will
    /// resume draining rather than normal playback.
    pub(super) fn is_resume_draining(&self) -> bool {
        self.shared.sync_inline();
        self.shared.lock_inner().phase.is_resume_draining()
    }

    /// Monotonic playback position snapshot (heard frames, accepted frames, heard duration,
    /// queued frames, and device latency).
    pub fn position(&self) -> AudioPosition {
        self.shared.sync_inline();
        let now = (self.shared.clock)();
        let rate = self.shared.sample_rate();
        let mut g = self.shared.lock_inner();
        drop(step(&mut g.phase, rate, Event::Observe { now }));
        let queued = g.buffer.queued_frames() as u64;
        g.phase.position(now, rate, queued)
    }

    /// Monotonic count of frames heard at the speakers since open or the last [`flush`](Self::flush).
    pub fn heard_frames(&self) -> u64 {
        self.position().heard_frames()
    }

    /// Cumulative frames confirmed accepted by the OS output device since open or the last
    /// [`flush`](Self::flush).
    pub fn accepted_frames(&self) -> u64 {
        self.position().accepted_frames()
    }

    /// Monotonic playback duration corresponding to [`heard_frames`](Self::heard_frames).
    pub fn heard_duration(&self) -> Duration {
        self.position().duration()
    }

    /// Installs a waker called once per discrete [`AudioEvent`] transition. If unread events are
    /// already queued, the waker is notified once immediately.
    pub fn set_waker(&self, waker: rune_core::Waker) {
        self.shared.waker.set(waker);
        let generation = {
            let g = self.shared.lock_inner();
            (!g.events.is_empty()).then_some(g.event_generation)
        };
        self.shared.tell_if(generation);
    }

    /// Drains and returns all queued discrete [`AudioEvent`] notifications in order.
    pub fn take_events(&self) -> Vec<AudioEvent> {
        self.shared.sync_inline();
        let mut g = self.shared.lock_inner();
        if g.events.is_empty() {
            return Vec::new();
        }
        g.events.drain(..).collect()
    }
}

#[cfg(test)]
mod buffer_tests;
#[cfg(test)]
mod coreaudio_pool_tests;
#[cfg(test)]
mod coreaudio_tests;
#[cfg(test)]
mod interruption_tests;
#[cfg(test)]
mod machine_tests;
#[cfg(test)]
mod output_devices_tests;
#[cfg(test)]
mod render_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod wasapi_tests;
