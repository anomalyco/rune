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
    K_AUDIO_DEVICE_PROPERTY_DEVICE_UID, K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE,
    K_AUDIO_OBJECT_PROPERTY_NAME, K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT, default_device_id,
    enumerate_audio_device_ids, find_device_id_by_uid, is_device_alive, read_cfstring_property,
    read_nominal_sample_rate, read_output_device_timing, read_stream_channels,
    register_default_output_listener, register_device_alive_listener,
};
use super::{
    AudioOutputDevice, AudioOutputError, MAX_CHANNELS, MAX_SAMPLE_RATE, MIN_CHANNELS,
    MIN_SAMPLE_RATE, OpenedSink, ReopenSpec,
};

/// Whether this backend can open real OS audio devices.
pub(super) const IS_SUPPORTED: bool = true;

/// Enumerates CoreAudio HAL output devices using `kAudioDevicePropertyDeviceUID` as the ID.
pub(super) fn list_output_devices() -> Vec<AudioOutputDevice> {
    let default_id = default_device_id(K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE);
    let mut out = Vec::new();
    for device_id in enumerate_audio_device_ids() {
        let channels = read_stream_channels(device_id, K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT);
        if channels == 0 {
            continue;
        }
        let Some(uid) = read_cfstring_property(device_id, K_AUDIO_DEVICE_PROPERTY_DEVICE_UID)
        else {
            continue;
        };
        let name = read_cfstring_property(device_id, K_AUDIO_OBJECT_PROPERTY_NAME)
            .unwrap_or_else(|| uid.clone());
        let sample_rate = read_nominal_sample_rate(device_id);
        let is_default = default_id == Some(device_id);
        out.push(AudioOutputDevice::new(uid, name, is_default, channels, sample_rate));
    }
    out
}

/// Opens a Core Audio / AudioToolbox output queue on the requested device UID (or the system
/// default output device when `spec.device_id` is `None`).
pub(super) fn open(spec: &ReopenSpec) -> Result<OpenedSink, AudioOutputError> {
    let device_id = match spec.device_id.as_deref() {
        Some(uid) => find_device_id_by_uid(uid, K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT)
            .ok_or_else(|| AudioOutputError::DeviceNotFound(uid.to_owned()))?,
        None => default_device_id(K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE).ok_or_else(
            || AudioOutputError::OpenFailed("no default audio output device".to_owned()),
        )?,
    };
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

    let pinned = spec.device_id.is_some();
    let opened =
        open_audio_queue(spec, rate, channels, timing, MACOS_AUDIO_QUEUE_BUFFERS, |signal| {
            if pinned {
                register_device_alive_listener(device_id, signal)
                    .map(|listener| Box::new(listener) as Box<dyn Send>)
            } else {
                register_default_output_listener(signal)
                    .map(|listener| Box::new(listener) as Box<dyn Send>)
            }
        })?;
    if let Some(uid) = spec.device_id.as_deref()
        && !is_device_alive(device_id)
    {
        return Err(AudioOutputError::DeviceNotFound(uid.to_owned()));
    }
    Ok(opened)
}