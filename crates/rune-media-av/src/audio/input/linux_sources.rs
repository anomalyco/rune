//! Cross-platform pure-Rust filtering, fallback policy, and device selection logic for the Linux
//! PulseAudio/PipeWire + ALSA audio input backend.
//!
//! Keeping these rules out of `linux.rs`'s `dlopen`/FFI layer lets Windows, macOS, and Linux test
//! suites verify monitor filtering, default selection, fallback precedence, and error
//! classification directly.

use super::devices::clean_device_string;
use super::{AudioInputDevice, AudioInputError};

/// `PA_INVALID_INDEX` (`(uint32_t) -1` in `pulse/def.h`).
pub(super) const PA_INVALID_INDEX: u32 = u32::MAX;

/// `PA_ERR_NOENTITY` (`pulse/def.h` / `pulse/error.h`): requested source/entity does not exist.
pub(in crate::audio) const PA_ERR_NOENTITY: i32 = 5;

/// Snapshot of one PulseAudio / PipeWire `pa_source_info` entry extracted from introspection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PulseSourceRecord {
    pub(super) name: String,
    pub(super) description: Option<String>,
    pub(super) channels: u16,
    pub(super) sample_rate: u32,
    pub(super) monitor_of_sink: u32,
    pub(super) monitor_of_sink_name: Option<String>,
}

impl PulseSourceRecord {
    /// Returns `true` when this source is a loopback monitor of an output sink rather than a real
    /// capture input.
    pub(super) fn is_monitor(&self) -> bool {
        self.monitor_of_sink != PA_INVALID_INDEX
            || self
                .monitor_of_sink_name
                .as_deref()
                .is_some_and(|sink| !clean_device_string(sink).is_empty())
    }
}

/// Result of querying a PulseAudio / PipeWire server for its default source and full source list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct PulseQuery {
    pub(super) default_source: Option<String>,
    pub(super) sources: Vec<PulseSourceRecord>,
}

/// Snapshot of one ALSA `snd_device_name_hint` entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::audio) struct AlsaHintRecord {
    pub(in crate::audio) name: String,
    pub(in crate::audio) description: Option<String>,
    pub(in crate::audio) ioid: Option<String>,
}

/// Failure details returned by `open_pulse` so callers can distinguish missing explicit devices
/// (`PA_ERR_NOENTITY`) from generic PulseAudio connection/load errors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PulseOpenError {
    pub(super) code: i32,
    pub(super) message: String,
}

/// Converts a [`PulseQuery`] into normalized non-monitor [`AudioInputDevice`] descriptors.
///
/// Returns `(devices, saw_any_source)` where `saw_any_source` is `true` whenever the server
/// reported at least one source (even if every source was an output monitor).
pub(super) fn build_pulse_devices(query: &PulseQuery) -> (Vec<AudioInputDevice>, bool) {
    let saw_any_source = !query.sources.is_empty();
    let default_source = query
        .default_source
        .as_deref()
        .map(clean_device_string)
        .filter(|s| !s.is_empty());

    let mut devices = Vec::with_capacity(query.sources.len());
    for source in &query.sources {
        if source.is_monitor() {
            continue;
        }
        let id = clean_device_string(&source.name);
        if id.is_empty() {
            continue;
        }
        let display_name = source
            .description
            .as_deref()
            .map(clean_device_string)
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| id.clone());
        let is_default = default_source.as_deref() == Some(id.as_str());
        devices.push(AudioInputDevice::new(
            id,
            display_name,
            is_default,
            source.channels,
            source.sample_rate,
        ));
    }
    (devices, saw_any_source)
}

/// Selects the Linux input device list from a PulseAudio/PipeWire query result and an ALSA
/// fallback closure.
///
/// - When PulseAudio/PipeWire connects cleanly and returns real non-monitor input sources, those
///   sources are returned directly and ALSA is never queried.
/// - When PulseAudio/PipeWire connects cleanly and reports only sink monitor sources (for example
///   a desktop with speakers and no microphone plugged in), an empty list is returned rather than
///   polluting the picker with ALSA PCM plugin hints.
/// - When PulseAudio/PipeWire is unavailable (error) or reports zero sources of any kind, falls
///   back to ALSA.
pub(super) fn select_linux_devices(
    pulse: Result<PulseQuery, String>,
    alsa_fallback: impl FnOnce() -> Vec<AudioInputDevice>,
) -> Vec<AudioInputDevice> {
    match pulse {
        Ok(query) => {
            let (devices, saw_any_source) = build_pulse_devices(&query);
            if !devices.is_empty() || saw_any_source {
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

/// Says why PulseAudio/PipeWire didn't answer the device query, once for the process, so a
/// machine without it gets ALSA's list without a repeated line on every refresh and the reason
/// isn't thrown away.
fn note_pulse_unavailable(error: &str) {
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        eprintln!("rune: PulseAudio input devices unavailable ({error}); listing ALSA devices")
    });
}

/// Converts raw ALSA `snd_device_name_hint` records into capture [`AudioInputDevice`] descriptors.
pub(super) fn build_alsa_devices(
    hints: impl IntoIterator<Item = AlsaHintRecord>,
) -> Vec<AudioInputDevice> {
    let mut devices = Vec::new();
    for hint in hints {
        if hint.ioid.as_deref() == Some("Output") {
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
        devices.push(AudioInputDevice::new(name_id, desc, is_default, 1, 48_000));
    }
    devices
}

/// Resolves the `dev` parameter passed to `pa_simple_new`.
///
/// `None`, empty strings, `"default"`, and `"@DEFAULT_SOURCE@"` map to `None` (`NULL` in C) so
/// PulseAudio / PipeWire routes to the active default input source instead of looking up a
/// literal source named `"default"`.
pub(super) fn pulse_device_param(device_id: Option<&str>) -> Option<String> {
    let cleaned = clean_device_string(device_id?);
    if cleaned.is_empty() || cleaned == "default" || cleaned == "@DEFAULT_SOURCE@" {
        None
    } else {
        Some(cleaned)
    }
}

/// Determines the resolved device ID recorded on [`SharedInput`](super::SharedInput) after opening
/// a PulseAudio / PipeWire capture stream.
pub(super) fn resolved_pulse_device_id(
    requested_id: Option<&str>,
    default_source: Option<&str>,
) -> String {
    if let Some(explicit) = pulse_device_param(requested_id) {
        return explicit;
    }
    if let Some(default_name) = default_source
        .map(clean_device_string)
        .filter(|s| !s.is_empty())
    {
        return default_name;
    }
    "default".to_owned()
}

/// Classifies an open failure after both PulseAudio and ALSA failed.
///
/// When an explicit non-default device ID was requested and PulseAudio reported `PA_ERR_NOENTITY`,
/// returns [`AudioInputError::DeviceNotFound`] to match Windows and macOS; otherwise surfaces both
/// backend diagnostics in [`AudioInputError::OpenFailed`].
#[cold]
#[inline(never)]
pub(super) fn classify_open_failure(
    device_id: Option<&str>,
    pulse_err: PulseOpenError,
    alsa_err: String,
) -> AudioInputError {
    if let Some(explicit_id) = pulse_device_param(device_id)
        && pulse_err.code == PA_ERR_NOENTITY
    {
        return AudioInputError::DeviceNotFound(explicit_id);
    }
    AudioInputError::OpenFailed(format!(
        "PulseAudio: {}; ALSA: {alsa_err}",
        pulse_err.message
    ))
}

/// Resolves the PulseAudio / PipeWire `.monitor` source name for system-audio loopback capture.
///
/// When `device_id` is explicit, accepts either a monitor source name or an output sink name (mapped
/// to its matching monitor source when present in `query`). When omitted, prefers the monitor
/// source attached to `default_sink` (falling back to `<default_sink>.monitor`), and otherwise the
/// first monitor source reported in `query`.
pub(super) fn resolve_pulse_loopback_source(
    device_id: Option<&str>,
    default_sink: Option<&str>,
    query: Option<&PulseQuery>,
) -> Option<String> {
    let find_by_sink = |sink: &str| {
        query.and_then(|q| {
            q.sources.iter().find_map(|src| {
                if !src.is_monitor() {
                    return None;
                }
                let matches_sink = src
                    .monitor_of_sink_name
                    .as_deref()
                    .is_some_and(|s| clean_device_string(s) == sink);
                matches_sink
                    .then(|| clean_device_string(&src.name))
                    .filter(|n| !n.is_empty())
            })
        })
    };

    if let Some(explicit) = pulse_device_param(device_id) {
        if let Some(q) = query
            && q.sources
                .iter()
                .any(|src| src.is_monitor() && clean_device_string(&src.name) == explicit)
        {
            return Some(explicit);
        }
        if let Some(mon) = find_by_sink(&explicit) {
            return Some(mon);
        }
        return Some(explicit);
    }

    if let Some(sink) = default_sink.map(clean_device_string).filter(|s| !s.is_empty()) {
        return Some(find_by_sink(&sink).unwrap_or_else(|| format!("{sink}.monitor")));
    }

    query.and_then(|q| {
        q.sources
            .iter()
            .filter(|src| src.is_monitor())
            .map(|src| clean_device_string(&src.name))
            .find(|n| !n.is_empty())
    })
}
