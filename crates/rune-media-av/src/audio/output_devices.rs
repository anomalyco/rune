//! Audio output device enumeration and cross-platform normalization/deduplication.

#![forbid(unsafe_code)]

use super::fake_devices::installed_fake_outputs;
use super::input::clean_device_string;
#[cfg(any(target_os = "linux", test))]
use super::input::linux_sources::{AlsaHintRecord, PA_ERR_NOENTITY};
use super::{AudioOutputError, MAX_CHANNELS, MAX_SAMPLE_RATE, MIN_CHANNELS, MIN_SAMPLE_RATE};
use rune_core::HashMap;

/// Default playback sample rate (48 kHz) used when a platform reports `0`.
const DEFAULT_OUTPUT_SAMPLE_RATE: u32 = 48_000;
/// Default playback channel count (stereo) used when a platform reports `0`.
const DEFAULT_OUTPUT_CHANNELS: u16 = 2;

/// Description of an available audio output (speaker or headphones) device.
///
/// The [`id`](Self::id) field matches the platform identifier accepted by
/// [`AudioOutputSpec::device_id`](super::AudioOutputSpec::device_id) and
/// [`Player::set_output_device`](crate::Player::set_output_device).
///
/// ```
/// use rune_media_av::AudioOutputDevice;
///
/// let dev = AudioOutputDevice::new("spk-1", "Studio Monitors", true, 2, 48_000);
/// assert_eq!(dev.id(), "spk-1");
/// assert_eq!(dev.name(), "Studio Monitors");
/// assert!(dev.is_default());
/// assert_eq!(dev.channels(), 2);
/// assert_eq!(dev.sample_rate(), 48_000);
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct AudioOutputDevice {
    /// Stable platform device identifier suitable for
    /// [`AudioOutputSpec::device_id`](super::AudioOutputSpec::device_id) and
    /// [`Player::set_output_device`](crate::Player::set_output_device).
    pub id: String,
    /// Human-readable display name shown in device pickers.
    pub name: String,
    /// Whether this device is currently the system default output.
    pub is_default: bool,
    /// Preferred or native output channel count (`1..=8`).
    pub channels: u16,
    /// Preferred or native sample rate in Hz (`8_000..=192_000`).
    pub sample_rate: u32,
}

impl AudioOutputDevice {
    /// Constructs a normalized [`AudioOutputDevice`] descriptor.
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        is_default: bool,
        channels: u16,
        sample_rate: u32,
    ) -> Self {
        let id = clean_device_string(&id.into());
        let cleaned_name = clean_device_string(&name.into());
        let name = if cleaned_name.is_empty() {
            id.clone()
        } else {
            cleaned_name
        };
        let channels = normalize_channels(channels);
        let sample_rate = normalize_sample_rate(sample_rate);
        Self {
            id,
            name,
            is_default,
            channels,
            sample_rate,
        }
    }

    /// Stable platform device identifier.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Human-readable device display name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether this device is the system default output.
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

/// Lists active audio output (speaker / headphone) devices reported by the operating system.
///
/// When a [`FakeAudioDevices`](super::FakeAudioDevices) instance is installed on the current thread, returns its
/// normalized fake outputs without touching host audio hardware. Returns an empty list on web
/// (`wasm32`), iOS, Android, builds without the platform media feature, or hosts with no active
/// output hardware. Devices are deduplicated, normalized, and sorted with the default output first.
pub fn list_audio_output_devices() -> Vec<AudioOutputDevice> {
    if let Some(fake) = installed_fake_outputs() {
        return fake;
    }
    normalize_output_devices(platform_list_devices())
}

/// Asynchronously lists active audio output devices.
///
/// When a [`FakeAudioDevices`](super::FakeAudioDevices) instance is installed on the current thread, invokes `callback`
/// with its normalized fake outputs immediately. On web (`wasm32-unknown-unknown` without
/// `atomics`, with `web-audio`), queries `navigator.mediaDevices.enumerateDevices()`, filters
/// `audiooutput` entries, normalizes and sorts them with `"default"` first, and passes the result
/// (or [`AudioOutputError`]) to `callback`. On other platforms, invokes `callback` with
/// `Ok(list_audio_output_devices())`.
pub fn list_audio_output_devices_async(
    callback: impl FnOnce(Result<Vec<AudioOutputDevice>, AudioOutputError>) + Send + 'static,
) {
    if let Some(fake) = installed_fake_outputs() {
        callback(Ok(fake));
        return;
    }
    #[cfg(all(
        target_arch = "wasm32",
        target_os = "unknown",
        not(target_feature = "atomics"),
        feature = "web-audio"
    ))]
    {
        list_web_output_devices_async(Box::new(callback));
    }
    #[cfg(not(all(
        target_arch = "wasm32",
        target_os = "unknown",
        not(target_feature = "atomics"),
        feature = "web-audio"
    )))]
    {
        callback(Ok(list_audio_output_devices()));
    }
}

fn platform_list_devices() -> Vec<AudioOutputDevice> {
    #[cfg(target_os = "macos")]
    {
        super::macos::list_output_devices()
    }
    #[cfg(all(target_os = "windows", feature = "windows-media"))]
    {
        super::windows::list_output_devices()
    }
    #[cfg(target_os = "linux")]
    {
        select_linux_output_devices(super::input::linux::query_pulse_sinks(), || {
            build_alsa_output_devices(super::input::linux::read_alsa_pcm_hints())
        })
    }
    #[cfg(not(any(
        target_os = "macos",
        all(target_os = "windows", feature = "windows-media"),
        target_os = "linux"
    )))]
    {
        Vec::new()
    }
}

/// Normalizes, deduplicates, and deterministically sorts raw platform output descriptors.
pub(super) fn normalize_output_devices(raw: Vec<AudioOutputDevice>) -> Vec<AudioOutputDevice> {
    // OS device ids are trusted platform strings: Fx hashing.
    let mut by_id: HashMap<String, usize> =
        HashMap::with_capacity_and_hasher(raw.len(), Default::default());
    let mut out: Vec<AudioOutputDevice> = Vec::with_capacity(raw.len());

    for item in raw {
        let normalized = AudioOutputDevice::new(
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

fn normalize_channels(channels: u16) -> u16 {
    if channels == 0 {
        DEFAULT_OUTPUT_CHANNELS
    } else {
        channels.clamp(MIN_CHANNELS, MAX_CHANNELS)
    }
}

fn normalize_sample_rate(sample_rate: u32) -> u32 {
    if sample_rate == 0 {
        DEFAULT_OUTPUT_SAMPLE_RATE
    } else {
        sample_rate.clamp(MIN_SAMPLE_RATE, MAX_SAMPLE_RATE)
    }
}

// ============================================================================
// Pure-Rust Linux PulseAudio/PipeWire + ALSA output filtering and open policy

/// Snapshot of one PulseAudio / PipeWire `pa_sink_info` entry extracted from introspection.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PulseSinkRecord {
    pub(super) name: String,
    pub(super) description: Option<String>,
    pub(super) channels: u16,
    pub(super) sample_rate: u32,
}

/// Result of querying a PulseAudio / PipeWire server for its default sink and full sink list.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct PulseSinkQuery {
    pub(super) default_sink: Option<String>,
    pub(super) sinks: Vec<PulseSinkRecord>,
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn build_pulse_output_devices(query: &PulseSinkQuery) -> Vec<AudioOutputDevice> {
    let default_sink = query
        .default_sink
        .as_deref()
        .map(clean_device_string)
        .filter(|s| !s.is_empty());
    let mut devices = Vec::with_capacity(query.sinks.len());
    for sink in &query.sinks {
        let id = clean_device_string(&sink.name);
        if id.is_empty() {
            continue;
        }
        let display_name = sink
            .description
            .as_deref()
            .map(clean_device_string)
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| id.clone());
        let is_default = default_sink.as_deref() == Some(id.as_str());
        devices.push(AudioOutputDevice::new(
            id,
            display_name,
            is_default,
            sink.channels,
            sink.sample_rate,
        ));
    }
    devices
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn select_linux_output_devices(
    pulse: Result<PulseSinkQuery, String>,
    alsa_fallback: impl FnOnce() -> Vec<AudioOutputDevice>,
) -> Vec<AudioOutputDevice> {
    match pulse {
        Ok(query) => {
            let devices = build_pulse_output_devices(&query);
            if !devices.is_empty() {
                devices
            } else {
                alsa_fallback()
            }
        }
        Err(error) => {
            note_pulse_unavailable(&error);
            alsa_fallback()
        }
    }
}

#[cfg(any(target_os = "linux", test))]
fn note_pulse_unavailable(error: &str) {
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        eprintln!("rune: PulseAudio output devices unavailable ({error}); listing ALSA devices")
    });
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn build_alsa_output_devices(
    hints: impl IntoIterator<Item = AlsaHintRecord>,
) -> Vec<AudioOutputDevice> {
    let mut devices = Vec::new();
    for hint in hints {
        if hint.ioid.as_deref() == Some("Input") {
            continue;
        }
        let name_id = clean_device_string(&hint.name);
        if name_id.is_empty() || name_id == "null" {
            continue;
        }
        let desc = hint
            .description
            .as_deref()
            .and_then(|d| d.lines().next().map(clean_device_string))
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| name_id.clone());
        let is_default = name_id == "default";
        devices.push(AudioOutputDevice::new(
            name_id,
            desc,
            is_default,
            DEFAULT_OUTPUT_CHANNELS,
            DEFAULT_OUTPUT_SAMPLE_RATE,
        ));
    }
    devices
}

/// Resolves the `dev` parameter passed to `pa_simple_new` for playback.
///
/// `None`, empty strings, `"default"`, and `"@DEFAULT_SINK@"` map to `None` (`NULL` in C) so
/// PulseAudio / PipeWire routes to the active default sink.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn pulse_sink_param(device_id: Option<&str>) -> Option<String> {
    let cleaned = clean_device_string(device_id?);
    if cleaned.is_empty() || cleaned == "default" || cleaned == "@DEFAULT_SINK@" {
        None
    } else {
        Some(cleaned)
    }
}

#[cfg(any(target_os = "linux", test))]
#[cold]
#[inline(never)]
pub(super) fn classify_linux_open_failure(
    device_id: Option<&str>,
    pulse_code: i32,
    pulse_err: &str,
    alsa_not_found: bool,
    alsa_err: &str,
) -> AudioOutputError {
    if let Some(explicit_id) = pulse_sink_param(device_id)
        && (pulse_code == PA_ERR_NOENTITY || alsa_not_found)
    {
        return AudioOutputError::DeviceNotFound(explicit_id);
    }
    AudioOutputError::OpenFailed(format!("PulseAudio: {pulse_err}; ALSA: {alsa_err}"))
}

// ============================================================================
// Web `navigator.mediaDevices.enumerateDevices()` output filtering

#[cfg(any(
    all(
        target_arch = "wasm32",
        target_os = "unknown",
        not(target_feature = "atomics"),
        feature = "web-audio"
    ),
    test
))]
pub(super) fn parse_web_output_devices(
    raw: impl IntoIterator<Item = (String, String, String)>,
) -> Vec<AudioOutputDevice> {
    let devices = raw
        .into_iter()
        .filter(|(kind, _, _)| kind.trim() == "audiooutput")
        .map(|(_, id, label)| {
            let is_default = id.trim() == "default";
            AudioOutputDevice::new(
                id,
                label,
                is_default,
                DEFAULT_OUTPUT_CHANNELS,
                DEFAULT_OUTPUT_SAMPLE_RATE,
            )
        })
        .collect();
    normalize_output_devices(devices)
}

#[cfg(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(target_feature = "atomics"),
    feature = "web-audio"
))]
fn format_js_error(err: &wasm_bindgen::JsValue, context: &str) -> AudioOutputError {
    use wasm_bindgen::JsValue;
    let name = js_sys::Reflect::get(err, &JsValue::from_str("name"))
        .ok()
        .and_then(|v| v.as_string())
        .unwrap_or_default();
    let message = js_sys::Reflect::get(err, &JsValue::from_str("message"))
        .ok()
        .and_then(|v| v.as_string())
        .unwrap_or_default();
    let detail = match (name.trim(), message.trim()) {
        ("", "") => "unknown browser error".to_owned(),
        (n, "") => n.to_owned(),
        ("", m) => m.to_owned(),
        (n, m) => format!("{n}: {m}"),
    };
    AudioOutputError::OpenFailed(format!("{context} failed ({detail})"))
}

#[cfg(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(target_feature = "atomics"),
    feature = "web-audio"
))]
fn list_web_output_devices_async(
    callback: Box<dyn FnOnce(Result<Vec<AudioOutputDevice>, AudioOutputError>) + Send>,
) {
    use rune_core::web_promise::{JsFuture, spawn_local};
    use wasm_bindgen::{JsCast, JsValue};

    let Some(window) = web_sys::window() else {
        callback(Err(AudioOutputError::OpenFailed(
            "browser window is unavailable".to_owned(),
        )));
        return;
    };
    let Ok(navigator) = js_sys::Reflect::get(window.as_ref(), &JsValue::from_str("navigator"))
    else {
        callback(Err(AudioOutputError::OpenFailed(
            "browser navigator is unavailable".to_owned(),
        )));
        return;
    };
    let Some(media_devices) =
        js_sys::Reflect::get(&navigator, &JsValue::from_str("mediaDevices"))
            .ok()
            .filter(|v| !v.is_null() && !v.is_undefined())
    else {
        callback(Err(AudioOutputError::OpenFailed(
            "navigator.mediaDevices is unavailable (HTTPS required)".to_owned(),
        )));
        return;
    };
    let Some(enum_fn) =
        js_sys::Reflect::get(&media_devices, &JsValue::from_str("enumerateDevices"))
            .ok()
            .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
    else {
        callback(Err(AudioOutputError::OpenFailed(
            "enumerateDevices isn't supported by this browser".to_owned(),
        )));
        return;
    };
    let promise = match enum_fn.call0(&media_devices) {
        Ok(value) => match value.dyn_into::<js_sys::Promise>() {
            Ok(promise) => promise,
            Err(_) => {
                callback(Err(AudioOutputError::OpenFailed(
                    "enumerateDevices did not return a Promise".to_owned(),
                )));
                return;
            }
        },
        Err(err) => {
            callback(Err(format_js_error(&err, "enumerateDevices")));
            return;
        }
    };
    spawn_local(async move {
        match JsFuture::from(promise).await {
            Ok(list) => {
                let arr = js_sys::Array::from(&list);
                let mut raw = Vec::with_capacity(arr.length() as usize);
                for idx in 0..arr.length() {
                    let item = arr.get(idx);
                    let kind = js_sys::Reflect::get(&item, &JsValue::from_str("kind"))
                        .ok()
                        .and_then(|v| v.as_string())
                        .unwrap_or_default();
                    let id = js_sys::Reflect::get(&item, &JsValue::from_str("deviceId"))
                        .ok()
                        .and_then(|v| v.as_string())
                        .unwrap_or_default();
                    let label = js_sys::Reflect::get(&item, &JsValue::from_str("label"))
                        .ok()
                        .and_then(|v| v.as_string())
                        .unwrap_or_default();
                    raw.push((kind, id, label));
                }
                callback(Ok(parse_web_output_devices(raw)));
            }
            Err(err) => callback(Err(format_js_error(&err, "enumerateDevices"))),
        }
    });
}
