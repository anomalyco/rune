//! Recording formats, container extensions, MIME types, and validated [`RecorderConfig`].

use std::path::{Path, PathBuf};
use std::time::Duration;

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
/// optional input device ID, and production controls.
///
/// Prefer constructing via [`RecorderConfig::new`] or [`RecorderConfig::default`] with builder
/// methods (or `..RecorderConfig::default()`), as this struct is exhaustive and future fields will
/// break complete struct literals.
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
    /// When `true`, forbids the implicit headless [`FakeMicrophone`](super::FakeMicrophone)
    /// fallback when no window loop is running and opens a real input device (failing with a
    /// typed [`RecorderError`](super::RecorderError) if unavailable). An explicit per-recorder
    /// [`Recorder::fake`](super::Recorder::fake) still overrides this.
    pub require_device: bool,
    /// When `true`, stages output files in a freshly created, uniquely named sibling file
    /// (`OpenOptions::create_new(true)`, mode `0o600` on Unix) and atomically renames them into
    /// place on finalize (removing only the temporary sibling on failure or cancel). Existing
    /// files are never truncated in place, symlinks are never followed (the symlink entry itself
    /// is atomically replaced), and open reader descriptors to a prior file never see new private
    /// audio. Returns [`RecorderError::Unsupported`](super::RecorderError::Unsupported) for macOS
    /// [`RecordFormat::Aac`] (`AVAudioRecorder` opens the destination path directly; use
    /// [`RecordFormat::Wav`]). On platforms without POSIX modes (such as Windows), owner-only ACLs
    /// are not enforced and file-URL codecs such as Media Foundation AAC write directly to `path`.
    pub private_file: bool,
    /// Optional duration cap (pauses excluded). Once reached, the recorder cleanly stops and
    /// finalizes into [`RecorderState::Stopped`](super::RecorderState::Stopped) at the exact
    /// sample boundary `floor(duration * sample_rate)`. Supported on PCM-backed capture (WAV,
    /// Opus/WebM, Windows AAC) and [`FakeMicrophone`](super::FakeMicrophone); returns
    /// [`RecorderError::Unsupported`](super::RecorderError::Unsupported) for macOS
    /// [`RecordFormat::Aac`] and web (`wasm32`) `MediaRecorder`, neither of which exposes
    /// sample-exact truncation.
    pub max_duration: Option<Duration>,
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
            require_device: false,
            private_file: false,
            max_duration: None,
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

    /// Sets whether to require a real input device instead of implicitly falling back to
    /// [`FakeMicrophone`](super::FakeMicrophone) in headless mode (default `false`).
    pub const fn require_device(mut self, require: bool) -> Self {
        self.require_device = require;
        self
    }

    /// Sets whether to stage output files in a unique `create_new` sibling file (`0o600` on Unix)
    /// and atomically rename them into place on finalize (default `false`). See
    /// [`Self::private_file`](Self#structfield.private_file) for guarantees and platform limits.
    pub const fn private_file(mut self, private: bool) -> Self {
        self.private_file = private;
        self
    }

    /// Caps recording length (pauses excluded) to `duration`, auto-stopping cleanly into
    /// [`RecorderState::Stopped`](super::RecorderState::Stopped) at the exact sample boundary on
    /// PCM-backed and [`FakeMicrophone`](super::FakeMicrophone) paths. Fails with
    /// [`RecorderError::Unsupported`](super::RecorderError::Unsupported) on macOS
    /// [`RecordFormat::Aac`] and web (`wasm32`) `MediaRecorder`.
    pub const fn max_duration(mut self, duration: Duration) -> Self {
        self.max_duration = Some(duration);
        self
    }

    /// Validates `sample_rate`, `channels`, `device_id`, and `max_duration`.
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
        if self.max_duration == Some(Duration::ZERO) {
            return Err("max_duration must be greater than zero".into());
        }
        Ok(())
    }
}

/// Exact whole-frame cap for `duration` at `sample_rate` Hz (`floor(duration * sample_rate)`),
/// computed in `u128` integer arithmetic so exact boundaries never drift in floating point.
pub(super) fn max_frames_for(duration: Duration, sample_rate: u32) -> u64 {
    if sample_rate == 0 {
        return 0;
    }
    let rate = u128::from(sample_rate);
    let whole = u128::from(duration.as_secs()).saturating_mul(rate);
    let frac = u128::from(duration.subsec_nanos()) * rate / 1_000_000_000;
    u64::try_from(whole.saturating_add(frac)).unwrap_or(u64::MAX)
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