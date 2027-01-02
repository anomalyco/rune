use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use super::super::{MAX_CHANNELS, MAX_SAMPLE_RATE, MIN_CHANNELS, MIN_SAMPLE_RATE};
use super::devices::clean_device_string;
use super::ring::{DEFAULT_INPUT_BUFFER_SAMPLES, MAX_INPUT_BUFFER_SAMPLES};
use super::{
    AudioInputCallback, AudioInputError, AudioInputInfo, AudioInputInfoCallback,
    DEFAULT_INPUT_CHANNELS, DEFAULT_INPUT_SAMPLE_RATE,
};

#[derive(Clone, Copy, Debug)]
enum BufferSizing {
    Samples(usize),
    Duration(Duration),
}

impl BufferSizing {
    fn resolve(self, sample_rate: u32, channels: u16) -> usize {
        match self {
            Self::Samples(samples) => samples.min(MAX_INPUT_BUFFER_SAMPLES),
            Self::Duration(duration) => {
                let frames = duration
                    .as_nanos()
                    .saturating_mul(u128::from(sample_rate.max(1)))
                    / 1_000_000_000;
                frames
                    .saturating_mul(u128::from(channels.max(1)))
                    .clamp(1, MAX_INPUT_BUFFER_SAMPLES as u128) as usize
            }
        }
    }
}

/// Configuration builder for opening an [`AudioInputStream`](super::AudioInputStream).
///
/// Defaults to 48 kHz mono with a 24 000-sample (~0.5 s) bounded drop-oldest ring buffer on the
/// system default input device.
#[derive(Clone)]
pub struct AudioInputConfig {
    device_id: Option<String>,
    loopback: bool,
    sample_rate: u32,
    channels: u16,
    buffer_sizing: BufferSizing,
    callback: Option<AudioInputCallback>,
    info_callback: Option<AudioInputInfoCallback>,
    waker: Option<rune_core::Waker>,
}

impl Default for AudioInputConfig {
    fn default() -> Self {
        Self::new(DEFAULT_INPUT_SAMPLE_RATE, DEFAULT_INPUT_CHANNELS)
    }
}

impl fmt::Debug for AudioInputConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let resolved_samples = self.buffer_sizing.resolve(self.sample_rate, self.channels);
        f.debug_struct("AudioInputConfig")
            .field("device_id", &self.device_id)
            .field("loopback", &self.loopback)
            .field("sample_rate", &self.sample_rate)
            .field("channels", &self.channels)
            .field("buffer_capacity_samples", &resolved_samples)
            .field("callback", &self.callback.is_some())
            .field("info_callback", &self.info_callback.is_some())
            .field("waker", &self.waker.is_some())
            .finish()
    }
}

impl AudioInputConfig {
    /// Creates a config with `sample_rate` (`8_000..=192_000` Hz) and interleaved `channels`
    /// (`1..=8`).
    pub fn new(sample_rate: u32, channels: u16) -> Self {
        Self {
            device_id: None,
            loopback: false,
            sample_rate,
            channels,
            buffer_sizing: BufferSizing::Samples(DEFAULT_INPUT_BUFFER_SAMPLES),
            callback: None,
            info_callback: None,
            waker: None,
        }
    }

    /// Selects a specific input device by [`AudioInputDevice::id`](super::AudioInputDevice::id). Empty or whitespace-only IDs
    /// fall back to the system default input.
    pub fn device_id(mut self, id: impl Into<String>) -> Self {
        let cleaned = clean_device_string(&id.into());
        self.device_id = (!cleaned.is_empty()).then_some(cleaned);
        self
    }

    /// Captures system/output-device loopback audio instead of a microphone (`false` by default).
    ///
    /// [`list_audio_input_devices`](super::list_audio_input_devices) stays microphone-only. When
    /// enabled, omitting [`device_id`](Self::device_id) captures the default system output; passing
    /// an ID targets a specific render endpoint (Windows WASAPI) or sink / `.monitor` source (Linux
    /// PulseAudio / PipeWire). Platforms without a native loopback backend yet (including macOS and
    /// web) return [`AudioInputError::Unsupported`].
    pub fn loopback(mut self, enabled: bool) -> Self {
        self.loopback = enabled;
        self
    }

    /// Sets the target capture sample rate in Hz (`8_000..=192_000`).
    pub fn sample_rate(mut self, hz: u32) -> Self {
        self.sample_rate = hz;
        self
    }

    /// Sets the target interleaved channel count (`1..=8`).
    pub fn channels(mut self, channels: u16) -> Self {
        self.channels = channels;
        self
    }

    /// Sets the bounded ring-buffer capacity in `f32` samples (clamped to `channels..=1_048_576`,
    /// rounded to whole frames).
    pub fn buffer_capacity_samples(mut self, samples: usize) -> Self {
        self.buffer_sizing = BufferSizing::Samples(samples);
        self
    }

    /// Sets the bounded ring-buffer capacity by duration (resolved against the final
    /// `sample_rate` and `channels`, clamped to `1..=1_048_576` samples).
    pub fn buffer_duration(mut self, duration: Duration) -> Self {
        self.buffer_sizing = BufferSizing::Duration(duration);
        self
    }

    /// Installs a real-time callback invoked with each captured chunk of interleaved `f32`
    /// samples. Called outside internal ring locks so reading levels or calling `stop` inside
    /// the callback will not deadlock.
    pub fn on_samples(mut self, callback: impl Fn(&[f32]) + Send + Sync + 'static) -> Self {
        self.callback = Some(Arc::new(callback));
        self
    }

    /// Installs a real-time callback invoked with each captured chunk of interleaved `f32`
    /// samples and its [`AudioInputInfo`] timing snapshot (capture timestamp, included hardware
    /// latency, running frame index, and capture-side discontinuity flag).
    ///
    /// Called outside internal ring locks so reading levels or calling `stop` inside the callback
    /// will not deadlock. Independent of [`on_samples`](Self::on_samples); if both are installed,
    /// `on_samples` runs first, then `on_samples_with_info`, then the waker.
    pub fn on_samples_with_info(
        mut self,
        callback: impl Fn(&[f32], AudioInputInfo) + Send + Sync + 'static,
    ) -> Self {
        self.info_callback = Some(Arc::new(callback));
        self
    }

    /// Installs a waker notified when captured samples arrive or the stream state changes.
    pub fn waker(mut self, waker: rune_core::Waker) -> Self {
        self.waker = Some(waker);
        self
    }

    pub(crate) fn validate(self) -> Result<ValidatedInputConfig, AudioInputError> {
        if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&self.sample_rate) {
            return Err(AudioInputError::InvalidConfig(format!(
                "sample rate {} Hz outside {MIN_SAMPLE_RATE}..={MAX_SAMPLE_RATE}",
                self.sample_rate
            )));
        }
        if !(MIN_CHANNELS..=MAX_CHANNELS).contains(&self.channels) {
            return Err(AudioInputError::InvalidConfig(format!(
                "channel count {} outside {MIN_CHANNELS}..={MAX_CHANNELS}",
                self.channels
            )));
        }
        let buffer_capacity_samples = self.buffer_sizing.resolve(self.sample_rate, self.channels);
        if buffer_capacity_samples == 0 {
            return Err(AudioInputError::InvalidConfig(
                "buffer_capacity_samples must be greater than zero".to_owned(),
            ));
        }
        Ok(ValidatedInputConfig {
            device_id: self.device_id,
            loopback: self.loopback,
            sample_rate: self.sample_rate,
            channels: self.channels,
            buffer_capacity_samples,
            callback: self.callback,
            info_callback: self.info_callback,
            waker: self.waker,
        })
    }
}

pub(crate) struct ValidatedInputConfig {
    pub(crate) device_id: Option<String>,
    pub(crate) loopback: bool,
    pub(crate) sample_rate: u32,
    pub(crate) channels: u16,
    pub(crate) buffer_capacity_samples: usize,
    pub(crate) callback: Option<AudioInputCallback>,
    pub(crate) info_callback: Option<AudioInputInfoCallback>,
    pub(crate) waker: Option<rune_core::Waker>,
}
