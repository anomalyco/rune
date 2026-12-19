//! Audio input device descriptor and cross-platform normalization/deduplication.

use super::{
    AudioInputError, DEFAULT_INPUT_CHANNELS, DEFAULT_INPUT_SAMPLE_RATE, MAX_CHANNELS,
    MAX_SAMPLE_RATE, MIN_CHANNELS, MIN_SAMPLE_RATE, platform,
};
use rune_core::HashMap;

/// Description of an available audio input (microphone) device.
///
/// ```
/// use rune_media_av::AudioInputDevice;
///
/// let dev = AudioInputDevice::new("mic-1", "USB Microphone", true, 1, 48_000);
/// assert_eq!(dev.id(), "mic-1");
/// assert_eq!(dev.name(), "USB Microphone");
/// assert!(dev.is_default());
/// assert_eq!(dev.channels(), 1);
/// assert_eq!(dev.sample_rate(), 48_000);
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct AudioInputDevice {
    /// Stable platform device identifier suitable for [`AudioInputConfig::device_id`](super::AudioInputConfig::device_id) and
    /// [`Recorder::device_id`](crate::Recorder::device_id).
    pub id: String,
    /// Human-readable display name shown in device pickers.
    pub name: String,
    /// Whether this device is currently the system default input.
    pub is_default: bool,
    /// Preferred or native input channel count (`1..=8`).
    pub channels: u16,
    /// Preferred or native sample rate in Hz (`8_000..=192_000`).
    pub sample_rate: u32,
}

impl AudioInputDevice {
    /// Constructs a normalized [`AudioInputDevice`] descriptor.
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        is_default: bool,
        channels: u16,
        sample_rate: u32,
    ) -> Self {
        let id = clean_device_string(&id.into());
        let cleaned_name = clean_device_string(&name.into());
        let name = if cleaned_name.is_empty() { id.clone() } else { cleaned_name };
        let channels = normalize_channels(channels);
        let sample_rate = normalize_sample_rate(sample_rate);
        Self { id, name, is_default, channels, sample_rate }
    }

    /// Stable platform device identifier.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Human-readable device display name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether this device is the system default input.
    pub fn is_default(&self) -> bool {
        self.is_default
    }

    /// Native or preferred channel count.
    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// Native or preferred sample rate in Hz.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
}

/// Lists active audio input (microphone) devices reported by the operating system.
///
/// Returns an empty list on web (`wasm32`), unsupported platforms, or headless hosts with no
/// active audio capture hardware. Devices are normalized and sorted with the default input first.
pub fn list_audio_input_devices() -> Vec<AudioInputDevice> {
    if let Some(fake) = super::super::fake_devices::installed_fake_inputs() {
        return fake;
    }
    normalize_input_devices(platform::list_devices())
}

/// Asynchronously lists active audio input (microphone) devices.
///
/// On web (`wasm32-unknown-unknown` with `web-audio`), queries
/// `navigator.mediaDevices.enumerateDevices()`, filters `audioinput` entries, normalizes and
/// sorts them with `"default"` first, and passes the result (or a typed [`AudioInputError`]) to
/// `callback`. Before permission is granted, browsers omit device IDs and labels, yielding an
/// empty list. On other platforms, invokes `callback` with `Ok(list_audio_input_devices())`.
pub fn list_audio_input_devices_async(
    callback: impl FnOnce(Result<Vec<AudioInputDevice>, AudioInputError>) + Send + 'static,
) {
    if let Some(fake) = super::super::fake_devices::installed_fake_inputs() {
        callback(Ok(fake));
        return;
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(target_feature = "atomics"), feature = "web-audio"))]
    {
        super::web::list_devices_async(Box::new(callback));
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(target_feature = "atomics"), feature = "web-audio")))]
    {
        callback(Ok(list_audio_input_devices()));
    }
}

/// Normalizes, deduplicates, and deterministically sorts raw platform device descriptors.
pub(crate) fn normalize_input_devices(raw: Vec<AudioInputDevice>) -> Vec<AudioInputDevice> {
    // OS device ids are trusted platform strings: Fx hashing.
    let mut by_id: HashMap<String, usize> =
        HashMap::with_capacity_and_hasher(raw.len(), Default::default());
    let mut out: Vec<AudioInputDevice> = Vec::with_capacity(raw.len());

    for item in raw {
        let normalized = AudioInputDevice::new(
            item.id,
            item.name,
            item.is_default,
            item.channels,
            item.sample_rate,
        );
        if normalized.id.is_empty() {
            continue;
        }
        if let Some(&idx) = by_id.get(&normalized.id) {
            if normalized.is_default {
                out[idx].is_default = true;
            }
            if out[idx].name == out[idx].id && normalized.name != normalized.id {
                out[idx].name = normalized.name;
            }
        } else {
            let idx = out.len();
            by_id.insert(normalized.id.clone(), idx);
            out.push(normalized);
        }
    }

    // Ensure at most one device is marked as default.
    let mut seen_default = false;
    for dev in &mut out {
        if dev.is_default {
            if seen_default {
                dev.is_default = false;
            } else {
                seen_default = true;
            }
        }
    }

    rune_core::sort::small_sort_unstable_by(&mut out, |a, b| {
        b.is_default
            .cmp(&a.is_default)
            .then_with(|| {
                a.name
                    .bytes()
                    .map(|byte| byte.to_ascii_lowercase())
                    .cmp(b.name.bytes().map(|byte| byte.to_ascii_lowercase()))
            })
            .then_with(|| a.id.cmp(&b.id))
            .is_lt()
    });
    out
}

pub(crate) fn clean_device_string(raw: &str) -> String {
    if !raw.as_bytes().contains(&0) {
        return raw.trim().to_owned();
    }
    let mut cleaned = String::with_capacity(raw.len());
    for part in raw.split('\0') {
        cleaned.push_str(part);
    }
    let trimmed = cleaned.trim();
    if trimmed.len() == cleaned.len() {
        cleaned
    } else {
        trimmed.to_owned()
    }
}

fn normalize_channels(channels: u16) -> u16 {
    if channels == 0 {
        DEFAULT_INPUT_CHANNELS
    } else {
        channels.clamp(MIN_CHANNELS, MAX_CHANNELS)
    }
}

fn normalize_sample_rate(sample_rate: u32) -> u32 {
    if sample_rate == 0 {
        DEFAULT_INPUT_SAMPLE_RATE
    } else {
        sample_rate.clamp(MIN_SAMPLE_RATE, MAX_SAMPLE_RATE)
    }
}
