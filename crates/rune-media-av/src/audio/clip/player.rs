//! [`AudioClipPlayer`]: gapless, sample-accurate decoded-clip player layered on [`AudioOutput`].

use super::bounds::PlaybackCursor;
use super::gain::{DEFAULT_DECLICK_RAMP, GainTransition};
use super::rate::{MAX_RATE, MIN_RATE};
use super::{AudioClip, AudioClipError, AudioLoopBounds};
use crate::audio::{
    AudioBackend, AudioEvent, AudioOutput, AudioOutputError, AudioOutputSpec, AudioOutputState,
    AudioPosition, SampleFormat, worker,
};
#[cfg(test)]
use crate::audio::{ClockFn, ReopenFn, SinkDevice};
use std::fmt;
use std::ops::Range;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::Duration;

/// Cheap, cloneable, thread-safe gapless audio player for a decoded [`AudioClip`], layered on
/// [`AudioOutput`]'s real-time pull / render callback mode.
///
/// Wraps playback at exact decoded PCM frame boundaries (`Range<u64>`) inside the audio render
/// callback — with zero seek latency, zero silence gap, and zero steady-state heap allocations.
/// Existing [`Player`](crate::Player) streaming/video backends (`AVPlayer`, Media Foundation,
/// `<audio>`) remain completely untouched.
///
/// ```
/// use rune_media_av::{AudioClip, AudioClipPlayer, AudioLoopBounds};
///
/// let clip = AudioClip::from_pcm_f32(48_000, 1, vec![0.25; 1_000])?;
/// let player = AudioClipPlayer::open_silent(clip)?;
/// // Play intro 0..200 once, then loop 200..800 gaplessly, leaving 800..1000 as an outro tail.
/// player.set_bounds(AudioLoopBounds::new().with_loop_range(200..800))?;
/// player.set_looping(true);
/// player.play();
/// assert!(player.is_playing());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone)]
pub struct AudioClipPlayer {
    clip: AudioClip,
    output: AudioOutput,
    cursor: Arc<Mutex<PlaybackCursor>>,
}

impl fmt::Debug for AudioClipPlayer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cur = self.cursor.lock().unwrap_or_else(PoisonError::into_inner);
        f.debug_struct("AudioClipPlayer")
            .field("backend", &self.output.backend())
            .field("sample_rate", &self.clip.sample_rate())
            .field("channels", &self.clip.channels())
            .field("total_frames", &self.clip.total_frames())
            .field("rate", &cur.rate())
            .field("volume", &cur.volume())
            .field("muted", &cur.muted())
            .field("looping", &cur.looping())
            .field("playable_range", &cur.resolved().playable_range())
            .field("loop_range", &cur.resolved().loop_range())
            .field("state", &self.output.state())
            .finish()
    }
}

impl AudioClipPlayer {
    /// Opens a gapless clip player using the platform's default audio output (or automatically
    /// falls back to a silent clock-paced virtual sink when headless).
    ///
    /// Uses `SampleFormat::F32` at the clip's exact [`sample_rate`](AudioClip::sample_rate) and
    /// [`channels`](AudioClip::channels) so playback is bit-exact without resampling. Starts
    /// paused at frame `0` with looping disabled.
    pub fn open(clip: AudioClip) -> Result<Self, AudioOutputError> {
        let spec = AudioOutputSpec::new(SampleFormat::F32, clip.sample_rate(), clip.channels());
        Self::open_with_spec(clip, spec)
    }

    /// Opens a gapless clip player with custom [`AudioOutputSpec`] options (such as
    /// `target_latency`, `negotiate_format`, `volume`, `muted`, `app_name`, `stream_name`, or
    /// `waker`). Any `on_render` callback on `spec` is replaced with the clip player's internal
    /// gapless render callback.
    pub fn open_with_spec(clip: AudioClip, spec: AudioOutputSpec) -> Result<Self, AudioOutputError> {
        Self::open_inner(clip, spec, AudioOutput::open)
    }

    /// Opens a gapless clip player backed by a silent clock-paced virtual sink (works on every
    /// platform, including `wasm32`, without touching host audio hardware).
    pub fn open_silent(clip: AudioClip) -> Result<Self, AudioOutputError> {
        let spec = AudioOutputSpec::new(SampleFormat::F32, clip.sample_rate(), clip.channels());
        Self::open_silent_with_spec(clip, spec)
    }

    /// Opens a silent gapless clip player with custom [`AudioOutputSpec`] options.
    pub fn open_silent_with_spec(
        clip: AudioClip,
        spec: AudioOutputSpec,
    ) -> Result<Self, AudioOutputError> {
        Self::open_inner(clip, spec, AudioOutput::open_silent)
    }

    #[cfg(test)]
    pub(crate) fn from_device(
        clip: AudioClip,
        spec: AudioOutputSpec,
        device: Box<dyn SinkDevice>,
        clock: ClockFn,
    ) -> Result<Self, AudioOutputError> {
        Self::open_inner(clip, spec, |configured| {
            AudioOutput::from_device(configured.validate()?, device, clock)
        })
    }

    #[cfg(test)]
    pub(crate) fn from_device_with_reopen(
        clip: AudioClip,
        spec: AudioOutputSpec,
        device: Box<dyn SinkDevice>,
        reopen: ReopenFn,
        clock: ClockFn,
    ) -> Result<Self, AudioOutputError> {
        Self::open_inner(clip, spec, |configured| {
            AudioOutput::from_device_with_reopen(configured.validate()?, device, reopen, clock)
        })
    }

    fn open_inner(
        clip: AudioClip,
        spec: AudioOutputSpec,
        open_fn: impl FnOnce(AudioOutputSpec) -> Result<AudioOutput, AudioOutputError>,
    ) -> Result<Self, AudioOutputError> {
        let (initial_volume, initial_muted) = spec.configured_gain();
        let cursor = Arc::new(Mutex::new(PlaybackCursor::with_gain(
            clip.total_frames(),
            clip.sample_rate(),
            clip.sample_rate(),
            initial_volume,
            initial_muted,
        )));
        let output_weak: Arc<OnceLock<Weak<worker::Shared>>> = Arc::new(OnceLock::new());
        let cb_weak = output_weak.clone();
        let cb_cursor = cursor.clone();
        let cb_clip = clip.clone();

        // Keep the underlying pull `AudioOutput` at unity / unmuted so `AudioClipPlayer` owns
        // click-free per-sample gain ramping inside its render cursor without double-scaling.
        let configured = spec.volume(1.0).muted(false).on_render(move |dst, info| {
            let (rendered, reached_eof) = {
                let mut cur = cb_cursor.lock().unwrap_or_else(PoisonError::into_inner);
                cur.render(&cb_clip, dst, info)
            };
            if reached_eof && let Some(shared) = cb_weak.get().and_then(Weak::upgrade) {
                shared.finish_from_callback();
            }
            rendered
        });

        let output = open_fn(configured)?;
        // Align the initial segment's sample rate with the negotiated device rate before `play()`.
        let out_rate = output.sample_rate();
        if out_rate != clip.sample_rate() {
            let mut cur = cursor.lock().unwrap_or_else(PoisonError::into_inner);
            cur.reset_to(0, out_rate, false);
        }
        drop(output_weak.set(output.downgrade()));
        Ok(Self { clip, output, cursor })
    }

    /// Starts or resumes playback without blocking.
    ///
    /// After [`AudioOutputState::Ended`], automatically restarts from the beginning of the active
    /// playable window (`effective_playable_range().start`).
    pub fn play(&self) {
        if matches!(self.output.state(), AudioOutputState::Ended) {
            let start = {
                let cur = self.cursor.lock().unwrap_or_else(PoisonError::into_inner);
                cur.resolved().playable_start
            };
            let out_rate = self.output.sample_rate();
            {
                let mut cur = self.cursor.lock().unwrap_or_else(PoisonError::into_inner);
                cur.reset_to(start, out_rate, true);
            }
            self.output.flush();
        }
        self.output.play();
    }

    /// Pauses playback without losing position: flushes unheard device-buffered frames and rolls
    /// the render cursor back to the exact heard frame.
    pub fn pause(&self) {
        self.output.pause();
    }

    /// Stops playback, discards buffered audio, and rewinds to the start of the active playable
    /// window (`loop_count()` resets to `0`).
    pub fn stop(&self) {
        self.output.pause();
        let out_rate = self.output.sample_rate();
        {
            let mut cur = self.cursor.lock().unwrap_or_else(PoisonError::into_inner);
            let start = cur.resolved().playable_start;
            cur.reset_to(start, out_rate, true);
        }
        self.output.flush();
    }

    /// Jumps to decoded PCM `frame` (clamped to `playable_start..playable_end`), flushing unheard
    /// device-buffered samples and resetting `loop_count()` to `0`.
    ///
    /// Keeps playing if currently playing or draining; stays paused if paused or ended. Seeking
    /// into the outro tail (`loop_end..playable_end`) plays through to `playable_end` and ends
    /// even when looping is enabled.
    pub fn seek_frame(&self, frame: u64) {
        let was_draining = matches!(self.output.state(), AudioOutputState::Draining);
        let out_rate = self.output.sample_rate();
        {
            let mut cur = self.cursor.lock().unwrap_or_else(PoisonError::into_inner);
            let r = cur.resolved();
            let last_valid = r.playable_end.saturating_sub(1).max(r.playable_start);
            let target = frame.clamp(r.playable_start, last_valid);
            cur.reset_to(target, out_rate, true);
        }
        self.output.flush();
        if was_draining {
            self.output.play();
        }
    }

    /// Convenience wrapper over [`seek_frame`](Self::seek_frame) converting `position` to a
    /// decoded PCM frame at [`sample_rate`](Self::sample_rate).
    pub fn seek(&self, position: Duration) {
        let frames = (position.as_nanos().saturating_mul(u128::from(self.clip.sample_rate()))
            / 1_000_000_000)
            .min(u128::from(u64::MAX)) as u64;
        self.seek_frame(frames);
    }

    /// Enables or disables gapless looping seamlessly without seek stutter.
    ///
    /// Turning looping off mid-loop continues cleanly past `loop_end` through any outro tail
    /// `loop_end..playable_end`. Turning looping on while the clip is draining its final device
    /// buffer resumes looping from the current heard frame.
    pub fn set_looping(&self, looping: bool) {
        let state = self.output.state();
        let pos = self.output.position();
        let was_draining = matches!(state, AudioOutputState::Draining);
        let interrupted_draining =
            matches!(state, AudioOutputState::Interrupted) && self.output.is_resume_draining();
        if looping && (was_draining || interrupted_draining) {
            let out_rate = self.output.sample_rate();
            {
                let mut cur = self.cursor.lock().unwrap_or_else(PoisonError::into_inner);
                let heard_frame = cur.frame_position(pos.heard_frames());
                let loops = cur.loop_count(pos.heard_frames());
                let r = cur.resolved();
                let target = if heard_frame >= r.playable_end {
                    r.loop_start
                } else {
                    heard_frame
                };
                cur.reset_with_looping(target, true, loops, out_rate, true);
            }
            self.output.flush();
            if was_draining {
                self.output.play();
            }
            return;
        }
        let mut cur = self.cursor.lock().unwrap_or_else(PoisonError::into_inner);
        cur.rebase_looping(looping, pos.accepted_frames(), pos.heard_frames());
    }

    /// Whether gapless looping is currently enabled.
    pub fn is_looping(&self) -> bool {
        self.cursor.lock().unwrap_or_else(PoisonError::into_inner).looping()
    }

    /// Sets or clears the `[loop_start, loop_end)` loop sub-range in decoded PCM frames.
    ///
    /// `None` wraps across the entire active playable window. When updated during playback,
    /// seamlessly rebases at the next unaccepted frame without flushing buffered audio.
    pub fn set_loop_range(&self, range: Option<Range<u64>>) -> Result<(), AudioClipError> {
        let pos = self.output.position();
        let mut cur = self.cursor.lock().unwrap_or_else(PoisonError::into_inner);
        let mut bounds = cur.bounds();
        bounds.set_loop_range(range);
        cur.rebase_bounds(
            bounds,
            self.clip.total_frames(),
            pos.accepted_frames(),
            pos.heard_frames(),
        )
    }

    /// Configured explicit loop sub-range, or `None` when looping across the full playable window.
    pub fn loop_range(&self) -> Option<Range<u64>> {
        self.cursor.lock().unwrap_or_else(PoisonError::into_inner).bounds().loop_range()
    }

    /// Active resolved loop range (`loop_start..loop_end`) in decoded PCM frames.
    pub fn effective_loop_range(&self) -> Range<u64> {
        self.cursor.lock().unwrap_or_else(PoisonError::into_inner).resolved().loop_range()
    }

    /// Sets or clears the playable window `[playable_start, playable_end)` in decoded PCM frames.
    ///
    /// `None` restores the full clip (`0..total_frames()`). Returns [`AudioClipError::InvalidRange`]
    /// if the window is empty, out of bounds, or excludes an already-configured `loop_range` (use
    /// [`set_bounds`](Self::set_bounds) to update both atomically).
    pub fn set_playable_range(&self, range: Option<Range<u64>>) -> Result<(), AudioClipError> {
        let pos = self.output.position();
        let mut cur = self.cursor.lock().unwrap_or_else(PoisonError::into_inner);
        let mut bounds = cur.bounds();
        bounds.set_playable_range(range);
        cur.rebase_bounds(
            bounds,
            self.clip.total_frames(),
            pos.accepted_frames(),
            pos.heard_frames(),
        )
    }

    /// Configured explicit playable window, or `None` when playing `0..total_frames()`.
    pub fn playable_range(&self) -> Option<Range<u64>> {
        self.cursor.lock().unwrap_or_else(PoisonError::into_inner).bounds().playable_range()
    }

    /// Active resolved playable window (`playable_start..playable_end`) in decoded PCM frames.
    pub fn effective_playable_range(&self) -> Range<u64> {
        self.cursor.lock().unwrap_or_else(PoisonError::into_inner).resolved().playable_range()
    }

    /// Atomically validates and updates both `playable_range` and `loop_range`.
    pub fn set_bounds(&self, bounds: AudioLoopBounds) -> Result<(), AudioClipError> {
        let pos = self.output.position();
        let mut cur = self.cursor.lock().unwrap_or_else(PoisonError::into_inner);
        cur.rebase_bounds(
            bounds,
            self.clip.total_frames(),
            pos.accepted_frames(),
            pos.heard_frames(),
        )
    }

    /// Current configured [`AudioLoopBounds`].
    pub fn bounds(&self) -> AudioLoopBounds {
        self.cursor.lock().unwrap_or_else(PoisonError::into_inner).bounds()
    }

    /// Sets the playback speed multiplier (`1.0` is normal speed, clamped to `0.01..=64.0`,
    /// matching [`Player::set_rate`](crate::Player::set_rate)). Non-finite and non-positive
    /// (`<= 0.0`) values are ignored.
    ///
    /// Live changes rebase seamlessly at the next unaccepted frame while preserving sub-frame
    /// phase so there is no discontinuity or dropped sample. Calling `set_rate` while a
    /// non-looping clip is draining its final device buffer restarts from the current heard frame
    /// at the new speed.
    pub fn set_rate(&self, rate: f32) {
        if !rate.is_finite() || rate <= 0.0 {
            return;
        }
        let clamped = rate.clamp(MIN_RATE, MAX_RATE);
        let state = self.output.state();
        let pos = self.output.position();
        let was_draining = matches!(state, AudioOutputState::Draining);
        let interrupted_draining =
            matches!(state, AudioOutputState::Interrupted) && self.output.is_resume_draining();
        if was_draining || interrupted_draining {
            let out_rate = self.output.sample_rate();
            let restarted = {
                let mut cur = self.cursor.lock().unwrap_or_else(PoisonError::into_inner);
                if cur.rate() == clamped {
                    return;
                }
                cur.reset_for_rate_while_draining(clamped, pos.heard_frames(), out_rate)
            };
            if restarted {
                self.output.flush();
                if was_draining {
                    self.output.play();
                }
            }
            return;
        }
        let mut cur = self.cursor.lock().unwrap_or_else(PoisonError::into_inner);
        cur.queue_rate(clamped, pos.heard_frames());
    }

    /// Current playback speed multiplier (`1.0` by default, clamped to `0.01..=64.0`).
    pub fn rate(&self) -> f32 {
        self.cursor.lock().unwrap_or_else(PoisonError::into_inner).rate()
    }

    fn queue_volume_transition(&self, volume: f32, transition: GainTransition) {
        if !volume.is_finite() {
            return;
        }
        let playing = self.output.is_playing();
        let heard = self.output.heard_frames();
        self.cursor.lock().unwrap_or_else(PoisonError::into_inner).queue_volume(
            volume,
            transition,
            !playing,
            heard,
        );
    }

    /// Sets post-render linear volume gain in `0.0..=1.0`. Non-finite values are ignored.
    ///
    /// While playing, transitions ramp linearly over 5 ms to prevent audible clicks; while paused
    /// or ended, the new gain snaps immediately so pre-[`play`](Self::play) configuration has no
    /// unintended fade. Volume ramps advance silently while muted.
    pub fn set_volume(&self, volume: f32) {
        self.queue_volume_transition(volume, GainTransition::Linear(DEFAULT_DECLICK_RAMP));
    }

    /// Sets post-render linear volume gain in `0.0..=1.0`, ramping linearly over `duration`
    /// while playing. Non-finite values are ignored; [`Duration::ZERO`] or calling while paused
    /// or ended snaps immediately so pre-[`play`](Self::play) setup has no unintended fade.
    /// Volume ramps advance silently while muted.
    pub fn set_volume_ramped(&self, volume: f32, duration: Duration) {
        self.queue_volume_transition(volume, GainTransition::Linear(duration));
    }

    /// Sets post-render linear volume gain in `0.0..=1.0`, ramping exponentially (perceptually
    /// constant dB/s) over `duration` while playing.
    ///
    /// Non-finite values are ignored; [`Duration::ZERO`] or calling while paused or ended snaps
    /// immediately. Endpoints at `0.0` follow a `-80 dBFS` floor and settle to exact `0.0` with
    /// zero DC leak. Volume ramps advance silently while muted.
    pub fn set_volume_exponential(&self, volume: f32, duration: Duration) {
        self.queue_volume_transition(volume, GainTransition::Exponential(duration));
    }

    /// Sets post-render linear volume gain in `0.0..=1.0`, approaching the target via an
    /// exponential RC decay (`target + (start - target) * exp(-t / time_constant)`) while playing.
    ///
    /// Non-finite values are ignored; [`Duration::ZERO`] or calling while paused or ended snaps
    /// immediately. Settles to exact `volume` after `ceil(ln(1e6) * tau_frames)` frames
    /// (`-120 dBFS`). Volume ramps advance silently while muted.
    pub fn set_volume_target(&self, volume: f32, time_constant: Duration) {
        self.queue_volume_transition(volume, GainTransition::Target(time_constant));
    }

    /// Current configured post-render target volume gain in `0.0..=1.0`.
    pub fn volume(&self) -> f32 {
        self.cursor.lock().unwrap_or_else(PoisonError::into_inner).volume()
    }

    /// Current heard gain of the volume envelope track in `0.0..=1.0`, independent of mute state.
    ///
    /// Reflects active linear, exponential, and target-decay transitions at the current heard
    /// output frame, including ramps advancing silently while muted.
    pub fn envelope_gain(&self) -> f32 {
        let heard = self.output.heard_frames();
        self.cursor.lock().unwrap_or_else(PoisonError::into_inner).envelope_gain(heard)
    }

    /// Current heard effective output gain in `0.0..=1.0` (`envelope_gain * mute_gain`).
    pub fn effective_gain(&self) -> f32 {
        let heard = self.output.heard_frames();
        self.cursor.lock().unwrap_or_else(PoisonError::into_inner).effective_gain(heard)
    }

    /// Mutes or unmutes playback without pausing or losing position.
    ///
    /// While playing, transitions ramp linearly over 5 ms to prevent audible clicks; while paused
    /// or ended, the mute state snaps immediately.
    pub fn set_muted(&self, muted: bool) {
        let playing = self.output.is_playing();
        let heard = self.output.heard_frames();
        self.cursor.lock().unwrap_or_else(PoisonError::into_inner).queue_muted(
            muted,
            DEFAULT_DECLICK_RAMP,
            !playing,
            heard,
        );
    }

    /// Whether playback is currently muted.
    pub fn muted(&self) -> bool {
        self.cursor.lock().unwrap_or_else(PoisonError::into_inner).muted()
    }

    /// Installs a waker notified when discrete [`AudioEvent`] transitions occur (such as
    /// `AudioEvent::Ended`, `DeviceChanged`, or `DeviceLost`).
    pub fn set_waker(&self, waker: rune_core::Waker) {
        self.output.set_waker(waker);
    }

    /// Drains and returns queued discrete [`AudioEvent`] notifications in order.
    pub fn take_events(&self) -> Vec<AudioEvent> {
        self.output.take_events()
    }

    /// Underlying decoded [`AudioClip`].
    pub fn clip(&self) -> &AudioClip {
        &self.clip
    }

    /// Decoded source clip sample rate in Hz.
    pub fn sample_rate(&self) -> u32 {
        self.clip.sample_rate()
    }

    /// Decoded source clip channel count.
    pub fn channels(&self) -> u16 {
        self.clip.channels()
    }

    /// Total decoded PCM frames in the clip (after decode-time trimming).
    pub fn total_frames(&self) -> u64 {
        self.clip.total_frames()
    }

    /// Total decoded clip duration.
    pub fn duration(&self) -> Duration {
        self.clip.duration()
    }

    /// Active (possibly negotiated) output device sample rate in Hz.
    pub fn output_sample_rate(&self) -> u32 {
        self.output.sample_rate()
    }

    /// Active (possibly negotiated) output device channel count.
    pub fn output_channels(&self) -> u16 {
        self.output.channels()
    }

    /// Backend driving the underlying [`AudioOutput`].
    pub fn backend(&self) -> AudioBackend {
        self.output.backend()
    }

    /// Current lifecycle state of playback.
    pub fn state(&self) -> AudioOutputState {
        self.output.state()
    }

    /// Whether audio is currently playing or draining out to the device.
    pub fn is_playing(&self) -> bool {
        self.output.is_playing()
    }

    /// Whether playback is currently suspended by an operating-system audio-session interruption.
    pub fn is_interrupted(&self) -> bool {
        self.output.is_interrupted()
    }

    /// Current heard playback position in decoded PCM frames (`playable_start..=playable_end`).
    /// Equals `effective_playable_range().end` once a non-looping clip has ended.
    pub fn frame_position(&self) -> u64 {
        let heard = self.output.heard_frames();
        self.cursor.lock().unwrap_or_else(PoisonError::into_inner).frame_position(heard)
    }

    /// Number of completed gapless loop wraps heard since open, [`stop`](Self::stop), or the last
    /// [`seek_frame`](Self::seek_frame).
    pub fn loop_count(&self) -> u64 {
        let heard = self.output.heard_frames();
        self.cursor.lock().unwrap_or_else(PoisonError::into_inner).loop_count(heard)
    }

    /// Underlying monotonic [`AudioOutput`] position snapshot.
    pub fn position(&self) -> AudioPosition {
        self.output.position()
    }

    /// Borrowed reference to the underlying pull-mode [`AudioOutput`].
    pub fn output(&self) -> &AudioOutput {
        &self.output
    }
}
