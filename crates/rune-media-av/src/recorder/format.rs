//! Recording formats, container extensions, MIME types, and validated [`RecorderConfig`].

use std::path::{Path, PathBuf};

/// Minimum supported recording sample rate in Hz.
pub const MIN_RECORD_SAMPLE_RATE: u32 = 8_000;
/// Maximum supported recording sample rate in Hz.
pub const MAX_RECORD_SAMPLE_RATE: u32 = 192_000;
/// Default recording sample rate in Hz.
pub const DEFAULT_RECORD_SAMPLE_RATE: u32 = 44_100;
/// Default recording channel count (mono).
pub const DEFAULT_RECORD_CHANNELS: u16 = 1;
/// Maximum supported recording channel count (stereo).
pub const MAX_RECORD_CHANNELS: u16 = 2;

/// The file format a recorder writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RecordFormat {
    /// AAC in an MPEG-4 container (`.m4a`), high quality: about 1 MB a minute, mono.
    Aac,
    /// 16-bit PCM WAV: about 5 MB a minute at 44.1 kHz mono.
    Wav,
    /// Opus audio in a WebM/Matroska container (`.webm`), suitable for voice and web playback.
    OpusWebM,
}

impl RecordFormat {
    /// Default lowercase file extension (without leading dot) for this format.
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Aac => "m4a",
            Self::Wav => "wav",
            Self::OpusWebM => "webm",
        }
    }

    /// Primary MIME type for this format.
    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Aac => "audio/mp4",
            Self::Wav => "audio/wav",
            Self::OpusWebM => "audio/webm;codecs=opus",
        }
    }

    /// Ordered browser `MediaRecorder` MIME candidates for this format, from most specific to
    /// broadest fallback.
    pub const fn web_mime_candidates(self) -> &'static [&'static str] {
        match self {
            Self::OpusWebM => &["audio/webm;codecs=opus", "audio/webm", "audio/mp4"],
            Self::Aac => &["audio/mp4;codecs=mp4a.40.2", "audio/mp4", "audio/webm;codecs=opus", "audio/webm"],
            Self::Wav => &["audio/wav", "audio/webm;codecs=opus", "audio/webm", "audio/mp4"],
        }
    }

    /// Infers a [`RecordFormat`] from `path`'s extension: `.wav` maps to [`Self::Wav`],
    /// `.webm`/`.weba` map to [`Self::OpusWebM`], and everything else defaults to [`Self::Aac`].
    pub fn from_path(path: &Path) -> Self {
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            return Self::Aac;
        };
        if ext.eq_ignore_ascii_case("wav") {
            Self::Wav
        } else if ext.eq_ignore_ascii_case("webm") || ext.eq_ignore_ascii_case("weba") {
            Self::OpusWebM
        } else {
            Self::Aac
        }
    }

    /// Returns `path` with an extension compatible with `self`, preserving an already compatible
    /// extension's casing.
    pub(crate) fn with_extension(self, path: &Path) -> PathBuf {
        let ext = path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
        let (keep, want): (&[&str], &str) = match self {
            Self::Aac => (&["m4a", "mp4"], "m4a"),
            Self::Wav => (&["wav"], "wav"),
            Self::OpusWebM => (&["webm", "weba"], "webm"),
        };
        if ext.as_deref().is_some_and(|e| keep.contains(&e)) {
            path.to_path_buf()
        } else {
            path.with_extension(want)
        }
    }
}

/// Configuration for a [`Recorder`](super::Recorder): output format, sample rate, channel count,
/// and optional input device ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecorderConfig {
    /// Output container/codec format.
    pub format: RecordFormat,
    /// Target capture sample rate in Hz (`8_000..=192_000`).
    pub sample_rate: u32,
    /// Target channel count (`1` for mono, `2` for stereo).
    pub channels: u16,
    /// Optional input device identifier from [`AudioInputDevice::id`](crate::AudioInputDevice::id).
    pub device_id: Option<String>,
}

impl Default for RecorderConfig {
    fn default() -> Self {
        Self::new(RecordFormat::Aac)
    }
}

impl RecorderConfig {
    /// Creates a configuration for `format` at 44.1 kHz mono on the system default input.
    pub const fn new(format: RecordFormat) -> Self {
        Self {
            format,
            sample_rate: DEFAULT_RECORD_SAMPLE_RATE,
            channels: DEFAULT_RECORD_CHANNELS,
            device_id: None,
        }
    }

    /// Sets the output [`RecordFormat`].
    pub const fn format(mut self, format: RecordFormat) -> Self {
        self.format = format;
        self
    }

    /// Sets the target sample rate in Hz.
    pub const fn sample_rate(mut self, hz: u32) -> Self {
        self.sample_rate = hz;
        self
    }

    /// Sets the target channel count (`1` or `2`).
    pub const fn channels(mut self, channels: u16) -> Self {
        self.channels = channels;
        self
    }

    /// Selects a specific input device ID; empty or whitespace-only values reset to the default
    /// input.
    pub fn device_id(mut self, id: impl Into<String>) -> Self {
        self.device_id = clean_device_id(id.into());
        self
    }

    /// Validates `sample_rate`, `channels`, and `device_id`.
    pub fn validate(&self) -> Result<(), String> {
        if !(MIN_RECORD_SAMPLE_RATE..=MAX_RECORD_SAMPLE_RATE).contains(&self.sample_rate) {
            return Err(format!(
                "invalid sample rate {} Hz (expected {MIN_RECORD_SAMPLE_RATE}..={MAX_RECORD_SAMPLE_RATE})",
                self.sample_rate
            ));
        }
        if !(1..=MAX_RECORD_CHANNELS).contains(&self.channels) {
            return Err(format!(
                "invalid channel count {} (expected 1..={MAX_RECORD_CHANNELS})",
                self.channels
            ));
        }
        if let Some(id) = self.device_id.as_deref() {
            if id.as_bytes().contains(&0) {
                return Err("device_id must not contain NUL bytes".into());
            }
            if id.trim().is_empty() {
                return Err("device_id must not be empty or whitespace".into());
            }
        }
        Ok(())
    }
}

/// Strips NUL bytes and trims surrounding whitespace from an input device ID, returning `None`
/// when empty.
pub(crate) fn clean_device_id(mut raw: String) -> Option<String> {
    if raw.as_bytes().contains(&0) {
        raw.retain(|c| c != '\0');
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else if trimmed.len() == raw.len() {
        Some(raw)
    } else {
        Some(trimmed.to_owned())
    }
}