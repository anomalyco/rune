//! Sample-exact multi-track PCM audio mixer with lock-free per-track controls, scheduled
//! sample-boundary solo/mute/gain/pan automation, pre-allocated mixing buffers, and direct
//! [`AudioOutput`](super::AudioOutput) pull-mode integration.

mod track;
#[cfg(test)]
mod tests;

pub use track::TrackConfig;
pub use track::TrackHandle;
pub use track::TrackId;
pub use track::TrackRole;

use super::scrub::{PcmWindowSource, ScrubError, sanitize_sample, validate_pcm_format};
use super::{AudioOutput, AudioOutputError, AudioOutputSpec, MAX_CHANNELS};
use crate::lock::{lock, try_lock};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use track::{AtomicTrackControls, MAX_LINEAR_GAIN, TrackSlot, stereo_pan_gains};

/// Default pre-allocated per-track read block size in frames.
const DEFAULT_MAX_BLOCK_FRAMES: usize = 2_048;
/// Default bounded scheduled-event queue capacity.
const DEFAULT_MAX_EVENTS: usize = 1_024;
/// Hard ceiling on pre-allocated per-track block frames (16,384 frames * 8 ch * 4 B = 512 KiB).
const MAX_ALLOWED_BLOCK_FRAMES: usize = 16_384;

/// How per-track `solo` interacts with per-track `mute`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SoloMode {
    /// Standard solo-in-place: when any track is soloed, a track is audible iff `solo && !muted`.
    /// When no track is soloed, a track is audible iff `!muted`.
    #[default]
    SoloInPlace,
    /// When any track is soloed, soloed tracks play even if their `muted` flag is set.
    SoloOverridesMute,
}

/// Output stage limiting applied after summing all active tracks and multiplying by master gain.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum OutputLimiter {
    /// No clipping or saturation: preserves exact linear sums (useful for headroom metering and
    /// downstream buses).
    #[default]
    None,
    /// Hard-clamp each output sample to `[-1.0, 1.0]`.
    HardClip,
    /// Smooth hyperbolic-tangent (`tanh`) soft-saturation into `(-1.0, 1.0)`.
    SoftClip,
}

/// Error returned when configuring, updating, or rendering a [`MultiTrackMixer`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MixerError {
    /// Sample rate, channel count, or output slice alignment is invalid.
    InvalidFormat(String),
    /// Block size, ramp length, or event queue capacity is invalid.
    InvalidConfig(String),
    /// A track's source sample rate did not match the mixer's sample rate.
    SampleRateMismatch {
        /// Mixer output sample rate in Hz.
        expected: u32,
        /// Track source sample rate in Hz.
        actual: u32,
    },
    /// Referenced [`TrackId`] does not exist in the mixer.
    TrackNotFound(TrackId),
    /// Bounded scheduled event queue reached its capacity.
    EventQueueFull {
        /// Maximum number of queued sample-exact events.
        capacity: usize,
    },
    /// A track's [`PcmWindowSource`] failed during a block read.
    Source(ScrubError),
}

impl fmt::Display for MixerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFormat(msg) => write!(f, "invalid mixer audio format: {msg}"),
            Self::InvalidConfig(msg) => write!(f, "invalid mixer configuration: {msg}"),
            Self::SampleRateMismatch { expected, actual } => write!(
                f,
                "track sample rate {actual} Hz does not match mixer sample rate {expected} Hz"
            ),
            Self::TrackNotFound(id) => write!(f, "mixer track {id} not found"),
            Self::EventQueueFull { capacity } => {
                write!(f, "mixer scheduled event queue is full (capacity {capacity})")
            }
            Self::Source(err) => write!(f, "mixer track source error: {err}"),
        }
    }
}

impl std::error::Error for MixerError {}

impl From<ScrubError> for MixerError {
    fn from(err: ScrubError) -> Self {
        Self::Source(err)
    }
}

/// Sample-exact parameter mutation scheduled on a [`MultiTrackMixer`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum MixerEventKind {
    /// Set track linear gain (`0.0..=4.0`).
    SetGain(f32),
    /// Set track stereo pan (`-1.0..=1.0`).
    SetPan(f32),
    /// Set track mute state at the exact sample boundary.
    SetMute(bool),
    /// Set track solo state at the exact sample boundary.
    SetSolo(bool),
}

/// Timed control change applied at an exact timeline `sample_frame` inside
/// [`MultiTrackMixer::mix_block`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MixerEvent {
    /// Exact timeline PCM frame at which this event takes effect.
    pub sample_frame: u64,
    /// Target track identifier.
    pub track_id: TrackId,
    /// Parameter update to apply.
    pub kind: MixerEventKind,
}

impl MixerEvent {
    /// Convenience constructor for a sample-exact [`MixerEvent`].
    #[must_use]
    pub const fn new(sample_frame: u64, track_id: TrackId, kind: MixerEventKind) -> Self {
        Self {
            sample_frame,
            track_id,
            kind,
        }
    }
}

/// Configuration builder for [`MultiTrackMixer`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MixerConfig {
    sample_rate: u32,
    channels: u16,
    max_block_frames: usize,
    max_events: usize,
    solo_mode: SoloMode,
    limiter: OutputLimiter,
    ramp_frames: usize,
    master_gain: f32,
}

impl MixerConfig {
    /// Creates a mixer configuration for `sample_rate` and `channels` with 2,048-frame pre-allocated
    /// scratch blocks, 1,024-event bounded queue, [`SoloMode::SoloInPlace`], [`OutputLimiter::None`],
    /// and zero-frame exact sample-boundary switching.
    pub fn new(sample_rate: u32, channels: u16) -> Result<Self, MixerError> {
        validate_pcm_format(sample_rate, channels)
            .map_err(|e| MixerError::InvalidFormat(e.to_string()))?;
        Ok(Self {
            sample_rate,
            channels,
            max_block_frames: DEFAULT_MAX_BLOCK_FRAMES,
            max_events: DEFAULT_MAX_EVENTS,
            solo_mode: SoloMode::SoloInPlace,
            limiter: OutputLimiter::None,
            ramp_frames: 0,
            master_gain: 1.0,
        })
    }

    /// Sets the pre-allocated per-track read chunk size (`1..=16_384` frames).
    #[must_use]
    pub const fn max_block_frames(mut self, frames: usize) -> Self {
        self.max_block_frames = if frames == 0 {
            1
        } else if frames > MAX_ALLOWED_BLOCK_FRAMES {
            MAX_ALLOWED_BLOCK_FRAMES
        } else {
            frames
        };
        self
    }

    /// Sets the bounded capacity of the sample-exact scheduled event queue.
    #[must_use]
    pub const fn max_events(mut self, capacity: usize) -> Self {
        self.max_events = capacity;
        self
    }

    /// Sets the solo/mute interaction mode.
    #[must_use]
    pub const fn solo_mode(mut self, mode: SoloMode) -> Self {
        self.solo_mode = mode;
        self
    }

    /// Sets the output stage limiter.
    #[must_use]
    pub const fn limiter(mut self, limiter: OutputLimiter) -> Self {
        self.limiter = limiter;
        self
    }

    /// Sets an optional linear micro-ramp in frames (`0..=1_024`) when track audibility or gain
    /// changes. Defaults to `0` for immediate bit-exact sample-boundary switching.
    #[must_use]
    pub const fn ramp_frames(mut self, frames: usize) -> Self {
        self.ramp_frames = if frames > 1_024 { 1_024 } else { frames };
        self
    }

    /// Sets the initial master linear gain (`0.0..=4.0`).
    #[must_use]
    pub fn master_gain(mut self, gain: f32) -> Self {
        if gain.is_finite() {
            self.master_gain = gain.clamp(0.0, MAX_LINEAR_GAIN);
        }
        self
    }
}

/// Sample-exact multi-track PCM mixer with lock-free per-track controls and pre-allocated scratch
/// storage (zero heap allocations during [`mix_block`](Self::mix_block)).
pub struct MultiTrackMixer {
    config: MixerConfig,
    channels: usize,
    next_track_id: u64,
    tracks: Vec<TrackSlot>,
    /// Bounded, time-sorted scheduled events.
    events: Vec<MixerEvent>,
    /// Pre-allocated scratch buffer sized for `max_block_frames * MAX_CHANNELS` samples.
    track_scratch: Box<[f32]>,
    master_gain_bits: Arc<AtomicU32>,
    master_muted: Arc<AtomicBool>,
}

impl fmt::Debug for MultiTrackMixer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MultiTrackMixer")
            .field("sample_rate", &self.config.sample_rate)
            .field("channels", &self.config.channels)
            .field("track_count", &self.tracks.len())
            .field("pending_events", &self.events.len())
            .field("any_solo", &self.any_solo())
            .field("master_gain", &self.master_gain())
            .field("master_muted", &self.is_master_muted())
            .finish()
    }
}

impl MultiTrackMixer {
    /// Creates a new mixer with pre-allocated scratch and bounded event storage.
    pub fn new(config: MixerConfig) -> Result<Self, MixerError> {
        validate_pcm_format(config.sample_rate, config.channels)
            .map_err(|e| MixerError::InvalidFormat(e.to_string()))?;
        if config.max_block_frames == 0 || config.max_block_frames > MAX_ALLOWED_BLOCK_FRAMES {
            return Err(MixerError::InvalidConfig(format!(
                "max_block_frames {} outside 1..={MAX_ALLOWED_BLOCK_FRAMES}",
                config.max_block_frames
            )));
        }
        let scratch_len = config.max_block_frames * usize::from(MAX_CHANNELS);
        Ok(Self {
            config,
            channels: usize::from(config.channels),
            next_track_id: 1,
            tracks: Vec::new(),
            events: Vec::with_capacity(config.max_events),
            track_scratch: vec![0.0; scratch_len].into_boxed_slice(),
            master_gain_bits: Arc::new(AtomicU32::new(config.master_gain.to_bits())),
            master_muted: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Mixer output sample rate in Hz.
    #[must_use]
    pub const fn sample_rate(&self) -> u32 {
        self.config.sample_rate
    }

    /// Mixer output channel count (`1..=8`).
    #[must_use]
    pub const fn channels(&self) -> u16 {
        self.config.channels
    }

    /// Number of tracks currently registered.
    #[must_use]
    pub fn track_count(&self) -> usize {
        self.tracks.len()
    }

    /// Number of scheduled sample-exact events currently queued.
    #[must_use]
    pub fn pending_event_count(&self) -> usize {
        self.events.len()
    }

    /// Pre-allocated per-track scratch buffer size in bytes.
    #[must_use]
    pub fn scratch_bytes(&self) -> usize {
        self.track_scratch.len() * size_of::<f32>()
    }

    /// Whether at least one registered track currently has `solo == true`.
    #[must_use]
    pub fn any_solo(&self) -> bool {
        self.tracks.iter().any(|t| t.controls.is_solo())
    }

    /// Current master linear gain (`0.0..=4.0`).
    #[must_use]
    pub fn master_gain(&self) -> f32 {
        f32::from_bits(self.master_gain_bits.load(Ordering::Acquire))
    }

    /// Sets master linear gain lock-free (`0.0..=4.0`; non-finite values ignored).
    pub fn set_master_gain(&self, gain: f32) {
        if gain.is_finite() {
            self.master_gain_bits
                .store(gain.clamp(0.0, MAX_LINEAR_GAIN).to_bits(), Ordering::Release);
        }
    }

    /// Whether master output is muted.
    #[must_use]
    pub fn is_master_muted(&self) -> bool {
        self.master_muted.load(Ordering::Acquire)
    }

    /// Sets master mute state lock-free.
    pub fn set_master_muted(&self, muted: bool) {
        self.master_muted.store(muted, Ordering::Release);
    }

    /// Registers a streaming PCM track and returns its lock-free [`TrackHandle`].
    pub fn add_track(
        &mut self,
        source: Arc<dyn PcmWindowSource>,
        config: TrackConfig,
    ) -> Result<TrackHandle, MixerError> {
        let sr = source.sample_rate();
        let ch = source.channels();
        validate_pcm_format(sr, ch).map_err(|e| MixerError::InvalidFormat(e.to_string()))?;
        if sr != self.config.sample_rate {
            return Err(MixerError::SampleRateMismatch {
                expected: self.config.sample_rate,
                actual: sr,
            });
        }
        let id = TrackId::new(self.next_track_id);
        self.next_track_id = self.next_track_id.saturating_add(1);
        let controls = Arc::new(AtomicTrackControls::from_config(config));
        let slot = TrackSlot::new(id, config.role, source, controls);
        let handle = slot.handle();
        self.tracks.push(slot);
        Ok(handle)
    }

    /// Removes a track by [`TrackId`], also dropping any pending scheduled events for it.
    pub fn remove_track(&mut self, id: TrackId) -> Result<(), MixerError> {
        let Some(pos) = self.tracks.iter().position(|t| t.id == id) else {
            return Err(MixerError::TrackNotFound(id));
        };
        self.tracks.remove(pos);
        self.events.retain(|e| e.track_id != id);
        Ok(())
    }

    /// Returns a cloned lock-free [`TrackHandle`] for `id`, if present.
    #[must_use]
    pub fn track_handle(&self, id: TrackId) -> Option<TrackHandle> {
        self.tracks.iter().find(|t| t.id == id).map(TrackSlot::handle)
    }

    /// Queues a sample-exact [`MixerEvent`] to be applied at `event.sample_frame` during
    /// [`mix_block`](Self::mix_block).
    ///
    /// Events with identical `sample_frame` preserve FIFO insertion order.
    pub fn schedule_event(&mut self, event: MixerEvent) -> Result<(), MixerError> {
        if !self.tracks.iter().any(|t| t.id == event.track_id) {
            return Err(MixerError::TrackNotFound(event.track_id));
        }
        if self.events.len() >= self.config.max_events {
            return Err(MixerError::EventQueueFull {
                capacity: self.config.max_events,
            });
        }
        // Stable upper-bound insertion keeps events sorted by sample_frame while preserving FIFO
        // order for ties.
        let idx = self
            .events
            .partition_point(|existing| existing.sample_frame <= event.sample_frame);
        self.events.insert(idx, event);
        Ok(())
    }

    /// Clears all pending scheduled events.
    pub fn clear_scheduled_events(&mut self) {
        self.events.clear();
    }

    /// Mixes `out.len() / channels` interleaved `f32` frames starting at timeline frame
    /// `start_frame` into `out` with zero heap allocations.
    ///
    /// Scheduled [`MixerEvent`]s are split and applied at exact sample boundaries inside `out`.
    /// Returns the number of whole frames written.
    pub fn mix_block(&mut self, start_frame: u64, out: &mut [f32]) -> Result<usize, MixerError> {
        let ch = self.channels;
        if !out.len().is_multiple_of(ch) {
            return Err(MixerError::InvalidFormat(format!(
                "output buffer length {} is not a multiple of {ch} channels",
                out.len()
            )));
        }
        let total_frames = out.len() / ch;
        if total_frames == 0 {
            return Ok(0);
        }
        out.fill(0.0);

        let end_frame = start_frame.saturating_add(total_frames as u64);
        let mut cursor = start_frame;
        let mut out_offset = 0usize;

        while cursor < end_frame {
            self.apply_due_events(cursor);

            let remaining = (end_frame - cursor) as usize;
            let next_event_delta = self
                .events
                .first()
                .filter(|ev| ev.sample_frame > cursor && ev.sample_frame < end_frame)
                .map(|ev| (ev.sample_frame - cursor) as usize);
            let span = remaining
                .min(self.config.max_block_frames)
                .min(next_event_delta.unwrap_or(usize::MAX));

            let sub_out = &mut out[out_offset * ch..(out_offset + span) * ch];
            self.mix_sub_span(cursor, span, sub_out)?;

            cursor = cursor.saturating_add(span as u64);
            out_offset += span;
        }

        self.apply_master_and_limiter(out);
        Ok(total_frames)
    }

    fn apply_due_events(&mut self, up_to_frame: u64) {
        let due_count = self
            .events
            .partition_point(|ev| ev.sample_frame <= up_to_frame);
        if due_count == 0 {
            return;
        }
        for ev in self.events.drain(..due_count) {
            if let Some(slot) = self.tracks.iter().find(|t| t.id == ev.track_id) {
                match ev.kind {
                    MixerEventKind::SetGain(g) => slot.controls.set_gain(g),
                    MixerEventKind::SetPan(p) => slot.controls.set_pan(p),
                    MixerEventKind::SetMute(m) => slot.controls.set_muted(m),
                    MixerEventKind::SetSolo(s) => slot.controls.set_solo(s),
                }
            }
        }
    }

    fn mix_sub_span(
        &mut self,
        cursor: u64,
        span: usize,
        sub_out: &mut [f32],
    ) -> Result<(), MixerError> {
        let any_solo = self.any_solo();
        let out_ch = self.channels;
        let solo_mode = self.config.solo_mode;
        let ramp_frames = self.config.ramp_frames;

        for track in &mut self.tracks {
            let muted = track.controls.is_muted();
            let solo = track.controls.is_solo();
            let audible = match solo_mode {
                SoloMode::SoloInPlace => {
                    if any_solo {
                        solo && !muted
                    } else {
                        !muted
                    }
                }
                SoloMode::SoloOverridesMute => {
                    if any_solo {
                        solo
                    } else {
                        !muted
                    }
                }
            };
            let target_gain = if audible { track.controls.gain() } else { 0.0 };
            let prev_gain = if track.gain_initialized {
                track.smoothed_gain
            } else {
                track.gain_initialized = true;
                track.smoothed_gain = target_gain;
                target_gain
            };

            if target_gain == 0.0 && (ramp_frames == 0 || prev_gain == 0.0) {
                track.smoothed_gain = 0.0;
                continue;
            }

            let track_start = track.controls.start_frame();
            let leading_silence = track_start.saturating_sub(cursor).min(span as u64) as usize;
            let active_frames = span - leading_silence;
            if active_frames == 0 {
                track.smoothed_gain = advance_smoothed_gain(prev_gain, target_gain, span, ramp_frames);
                continue;
            }

            let source_offset = cursor.saturating_add(leading_silence as u64) - track_start;
            let total_src = track.source.total_frames();
            if source_offset >= total_src {
                track.smoothed_gain = advance_smoothed_gain(prev_gain, target_gain, span, ramp_frames);
                continue;
            }

            let want = (total_src - source_offset).min(active_frames as u64) as usize;
            let track_ch = usize::from(track.source.channels()).clamp(1, usize::from(MAX_CHANNELS));
            let scratch_samples = want * track_ch;
            let read = track
                .source
                .read_window(source_offset, &mut self.track_scratch[..scratch_samples])?
                .min(want);

            let (pan_l, pan_r) = stereo_pan_gains(track.controls.pan());
            let gain_step = if ramp_frames > 0 && prev_gain != target_gain {
                (target_gain - prev_gain) / (ramp_frames as f32)
            } else {
                0.0
            };
            let mut cur_gain = if ramp_frames == 0 {
                target_gain
            } else {
                advance_smoothed_gain(prev_gain, target_gain, leading_silence, ramp_frames)
            };

            for i in 0..read {
                if ramp_frames > 0 && cur_gain != target_gain {
                    cur_gain = step_towards(cur_gain, target_gain, gain_step);
                }
                let src_base = i * track_ch;
                let dst_base = (leading_silence + i) * out_ch;
                accumulate_frame(
                    &self.track_scratch[src_base..src_base + track_ch],
                    &mut sub_out[dst_base..dst_base + out_ch],
                    cur_gain,
                    pan_l,
                    pan_r,
                );
            }

            let rem_after_read = active_frames.saturating_sub(read);
            track.smoothed_gain = if ramp_frames == 0 {
                target_gain
            } else {
                advance_smoothed_gain(cur_gain, target_gain, rem_after_read, ramp_frames)
            };
        }

        Ok(())
    }

    fn apply_master_and_limiter(&self, out: &mut [f32]) {
        let master = if self.is_master_muted() {
            0.0
        } else {
            self.master_gain()
        };
        if master == 0.0 {
            out.fill(0.0);
            return;
        }
        let apply_gain = (master - 1.0).abs() > f32::EPSILON;
        match self.config.limiter {
            OutputLimiter::None => {
                if apply_gain {
                    for s in out.iter_mut() {
                        *s = sanitize_sample(*s * master);
                    }
                }
            }
            OutputLimiter::HardClip => {
                for s in out.iter_mut() {
                    let v = if apply_gain { *s * master } else { *s };
                    *s = sanitize_sample(v).clamp(-1.0, 1.0);
                }
            }
            OutputLimiter::SoftClip => {
                for s in out.iter_mut() {
                    let v = if apply_gain { *s * master } else { *s };
                    *s = sanitize_sample(v).tanh();
                }
            }
        }
    }
}

#[inline]
fn step_towards(current: f32, target: f32, step: f32) -> f32 {
    if step > 0.0 {
        (current + step).min(target)
    } else if step < 0.0 {
        (current + step).max(target)
    } else {
        target
    }
}

#[inline]
fn advance_smoothed_gain(current: f32, target: f32, frames: usize, ramp_frames: usize) -> f32 {
    if ramp_frames == 0 || current == target {
        return target;
    }
    let step = (target - current) / (ramp_frames as f32);
    let moved = current + step * (frames as f32);
    if step > 0.0 {
        moved.min(target)
    } else {
        moved.max(target)
    }
}

#[inline]
fn accumulate_frame(src: &[f32], dst: &mut [f32], gain: f32, pan_l: f32, pan_r: f32) {
    let src_ch = src.len();
    let dst_ch = dst.len();
    if dst_ch == 2 {
        if src_ch == 1 {
            let s = sanitize_sample(src[0]) * gain;
            dst[0] += s * pan_l;
            dst[1] += s * pan_r;
        } else {
            let l = sanitize_sample(src[0]) * gain;
            let r = sanitize_sample(src[1]) * gain;
            dst[0] += l * pan_l;
            dst[1] += r * pan_r;
        }
        return;
    }
    if dst_ch == 1 {
        let mut sum = 0.0f32;
        for &sample in src {
            sum += sanitize_sample(sample);
        }
        dst[0] += (sum / (src_ch.max(1) as f32)) * gain;
        return;
    }
    if src_ch == 1 {
        let s = sanitize_sample(src[0]) * gain;
        for out_s in dst.iter_mut() {
            *out_s += s;
        }
        return;
    }
    let copy_ch = src_ch.min(dst_ch);
    for c in 0..copy_ch {
        dst[c] += sanitize_sample(src[c]) * gain;
    }
}

/// Real-time [`AudioOutput`] driver backed by a [`MultiTrackMixer`] through
/// [`AudioOutputSpec::on_render`].
///
/// Per-track [`TrackHandle`] controls remain completely lock-free on the UI thread while playback
/// renders sample-exact audio on the audio worker. The real-time render callback acquires the mixer
/// strictly via non-blocking `try_lock` and emits silence on brief contention rather than blocking.
#[derive(Clone)]
pub struct AudioMixerOutput {
    mixer: Arc<Mutex<MultiTrackMixer>>,
    base_frame: Arc<AtomicU64>,
    output: AudioOutput,
}

impl fmt::Debug for AudioMixerOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AudioMixerOutput")
            .field("position_frame", &self.position_frame())
            .field("output", &self.output)
            .finish()
    }
}

impl AudioMixerOutput {
    /// Opens a real OS audio stream (or silent fallback in headless mode) driven by `mixer`.
    pub fn open(mixer: MultiTrackMixer, spec: AudioOutputSpec) -> Result<Self, AudioOutputError> {
        Self::open_inner(mixer, spec, AudioOutput::open)
    }

    /// Opens a silent clock-paced virtual audio stream driven by `mixer` (works on all targets,
    /// including `wasm32`).
    pub fn open_silent(
        mixer: MultiTrackMixer,
        spec: AudioOutputSpec,
    ) -> Result<Self, AudioOutputError> {
        Self::open_inner(mixer, spec, AudioOutput::open_silent)
    }

    fn open_inner(
        mixer: MultiTrackMixer,
        spec: AudioOutputSpec,
        open_fn: impl FnOnce(AudioOutputSpec) -> Result<AudioOutput, AudioOutputError>,
    ) -> Result<Self, AudioOutputError> {
        let shared_mixer = Arc::new(Mutex::new(mixer));
        let base_frame = Arc::new(AtomicU64::new(0));
        let cb_mixer = shared_mixer.clone();
        let cb_base = base_frame.clone();

        let configured = spec.on_render(move |dst, info| {
            let timeline_frame = cb_base
                .load(Ordering::Acquire)
                .saturating_add(info.frame_index());
            let frames = dst.len() / usize::from(info.channels()).max(1);
            let Some(mut m) = try_lock(&cb_mixer) else {
                dst.fill(0.0);
                return frames;
            };
            match m.mix_block(timeline_frame, dst) {
                Ok(mixed) => mixed,
                Err(_) => {
                    dst.fill(0.0);
                    frames
                }
            }
        });

        let output = open_fn(configured)?;
        Ok(Self {
            mixer: shared_mixer,
            base_frame,
            output,
        })
    }

    /// Starts or resumes playback without blocking.
    pub fn play(&self) {
        self.output.play();
    }

    /// Pauses playback without blocking.
    pub fn pause(&self) {
        self.output.pause();
    }

    /// Seeks the timeline playback anchor to `frame` and flushes buffered device audio.
    pub fn seek_frame(&self, frame: u64) {
        self.base_frame.store(frame, Ordering::Release);
        self.output.flush();
    }

    /// Current heard timeline frame (`base_frame + heard_frames`).
    #[must_use]
    pub fn position_frame(&self) -> u64 {
        self.base_frame
            .load(Ordering::Acquire)
            .saturating_add(self.output.position().heard_frames())
    }

    /// Schedules a sample-exact [`MixerEvent`] on the underlying mixer.
    pub fn schedule_event(&self, event: MixerEvent) -> Result<(), MixerError> {
        lock(&self.mixer).schedule_event(event)
    }

    /// Accesses the underlying [`AudioOutput`] handle.
    #[must_use]
    pub fn output(&self) -> &AudioOutput {
        &self.output
    }
}