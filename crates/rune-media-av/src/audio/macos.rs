//! macOS Core Audio / AudioToolbox (`AudioQueueNewOutput`) audio output backend behind
//! [`SinkDevice`](super::SinkDevice).
//!
//! Queries the default CoreAudio HAL output device's timing and stream configuration, optionally
//! negotiates the device's native mix sample rate and channel count, opens a shared
//! [`super::apple`] `AudioQueue` output sink, and attaches a lock-free
//! `kAudioHardwarePropertyDefaultOutputDevice` property listener to trigger transparent
//! default-device handoff via [`super::SinkError::Rebind`].

use super::apple::open_audio_queue;
use super::coreaudio::MACOS_AUDIO_QUEUE_BUFFERS;
use super::coreaudio_hal::{
    K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE, K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT,
    default_device_id, read_output_device_timing, read_stream_channels,
    register_default_output_listener,
};
use super::{
    AudioOutputError, MAX_CHANNELS, MAX_SAMPLE_RATE, MIN_CHANNELS, MIN_SAMPLE_RATE, OpenedSink,
    ReopenSpec,
};

/// Whether this backend can open real OS audio devices.
pub(super) const IS_SUPPORTED: bool = true;

/// Opens a Core Audio / AudioToolbox output queue on the system default output device.
pub(super) fn open(spec: &ReopenSpec) -> Result<OpenedSink, AudioOutputError> {
    let device_id = default_device_id(K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE)
        .ok_or_else(|| AudioOutputError::OpenFailed("no default audio output device".to_owned()))?;
    let timing = read_output_device_timing(device_id);

    let (mut rate, mut channels) = (spec.sample_rate, spec.channels);
    if spec.negotiate_format {
        if (MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&timing.nominal_sample_rate) {
            rate = timing.nominal_sample_rate;
        }
        let native_channels = read_stream_channels(device_id, K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT);
        if (MIN_CHANNELS..=MAX_CHANNELS).contains(&native_channels) {
            channels = native_channels;
        } else if native_channels > MAX_CHANNELS {
            channels = MAX_CHANNELS;
        }
    }

    open_audio_queue(spec, rate, channels, timing, MACOS_AUDIO_QUEUE_BUFFERS, |signal| {
        register_default_output_listener(signal).map(|listener| Box::new(listener) as Box<dyn Send>)
    })
}