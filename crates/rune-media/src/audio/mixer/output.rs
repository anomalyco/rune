//! Real-time [`AudioOutput`] driver pulling sample-exact audio from a [`MultiTrackMixer`].

use super::{MixerError, MixerEvent, MultiTrackMixer};
use crate::audio::{AudioOutput, AudioOutputError, AudioOutputSpec};
use crate::lock::{lock, try_lock};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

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
