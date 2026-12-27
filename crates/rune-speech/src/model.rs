//! Public data types for text-to-speech synthesis.

#![forbid(unsafe_code)]

use std::fmt;
use std::num::NonZeroU64;
use std::ops::Range;

/// Maximum UTF-8 byte length accepted for a single utterance (1 MiB).
///
/// Utterances exceeding this limit fail immediately with [`SpeechError::InvalidInput`]
/// rather than blocking or exhausting platform synthesizer buffers.
pub const MAX_UTTERANCE_BYTES: usize = 1_048_576;

/// Unique identifier for a spoken or queued utterance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UtteranceId(NonZeroU64);

impl UtteranceId {
    /// Creates an [`UtteranceId`] from a non-zero counter.
    #[inline]
    pub(crate) const fn from_non_zero(id: NonZeroU64) -> Self {
        Self(id)
    }

    /// Returns the raw non-zero numeric identifier.
    #[inline]
    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

impl fmt::Display for UtteranceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Synthesis quality tier reported by the platform voice catalog.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SpeechVoiceQuality {
    /// Standard/default system voice.
    #[default]
    Standard,
    /// Higher-quality neural or enhanced voice.
    Enhanced,
    /// Highest-quality studio or premium voice.
    Premium,
}

/// Metadata describing a voice installed on or exposed by the platform.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SpeechVoice {
    /// Stable platform identifier (for example an `AVSpeechSynthesisVoice` identifier,
    /// SAPI token ID, SSIP voice name, or Web Speech `voiceURI`).
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// BCP 47 language tag (for example `"en-US"` or `"ja-JP"`).
    pub language: String,
    /// Voice quality tier reported by the platform.
    pub quality: SpeechVoiceQuality,
    /// Whether this voice is the platform's default voice.
    pub is_default: bool,
    /// Whether synthesis runs locally on the device without network access.
    pub local_service: bool,
}

impl SpeechVoice {
    /// Constructs a [`SpeechVoice`] with [`SpeechVoiceQuality::Standard`],
    /// `is_default = false`, and `local_service = true`.
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        language: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            language: language.into(),
            quality: SpeechVoiceQuality::Standard,
            is_default: false,
            local_service: true,
        }
    }

    /// Sets the reported [`SpeechVoiceQuality`].
    pub fn quality(mut self, quality: SpeechVoiceQuality) -> Self {
        self.quality = quality;
        self
    }

    /// Marks whether this voice is the system default.
    pub fn is_default(mut self, is_default: bool) -> Self {
        self.is_default = is_default;
        self
    }

    /// Marks whether synthesis runs locally on the device.
    pub fn local_service(mut self, local_service: bool) -> Self {
        self.local_service = local_service;
        self
    }
}

/// iOS `AVAudioSession` policy held while an utterance is actively speaking.
///
/// On iOS, managed presets activate `AVAudioSessionCategoryPlayback` with
/// `AVAudioSessionModeSpokenAudio` off the main thread so speech ignores the Ring/Silent switch,
/// leave an active `PlayAndRecord` voice session untouched, share the playback lease count with
/// `rune-media-av`, and release with `NotifyOthersOnDeactivation` on pause, interruption, or when
/// the queue goes idle (re-acquiring on [`Speech::resume`](crate::Speech::resume)). Ignored on
/// non-iOS platforms.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SpeechAudioSession {
    /// Lower the volume of other apps' audio while speaking (`DuckOthers`, default).
    #[default]
    DuckOthers,
    /// Mix with other apps' audio without lowering its volume (`MixWithOthers`).
    MixWithOthers,
    /// Pause other apps' spoken audio (such as podcasts) while mixing with non-spoken audio
    /// (`InterruptSpokenAudioAndMixWithOthers`).
    InterruptSpokenAudio,
    /// Interrupt other apps' audio with no mixing options.
    Exclusive,
    /// Do not configure, activate, or deactivate `AVAudioSession`; the app manages it directly.
    Unmanaged,
}

/// Per-utterance synthesis parameters.
///
/// Defaults are `rate = 1.0`, `pitch = 1.0`, `volume = 1.0`, and the platform's
/// default voice and language.
#[derive(Clone, Debug, PartialEq)]
pub struct SpeechOptions {
    voice: Option<String>,
    language: Option<String>,
    rate: f32,
    pitch: f32,
    volume: f32,
    audio_session: SpeechAudioSession,
}

impl Default for SpeechOptions {
    fn default() -> Self {
        Self::new()
    }
}

impl SpeechOptions {
    /// Creates default speech options (`rate = 1.0`, `pitch = 1.0`, `volume = 1.0`).
    pub const fn new() -> Self {
        Self {
            voice: None,
            language: None,
            rate: 1.0,
            pitch: 1.0,
            volume: 1.0,
            audio_session: SpeechAudioSession::DuckOthers,
        }
    }

    /// Selects a specific voice by [`SpeechVoice::id`]. An empty string clears the selection.
    pub fn voice(mut self, id: impl Into<String>) -> Self {
        let s = id.into();
        self.voice = (!s.is_empty()).then_some(s);
        self
    }

    /// Requests a BCP 47 language tag (for example `"en-US"`). An empty string clears it.
    pub fn language(mut self, tag: impl Into<String>) -> Self {
        let s = tag.into();
        self.language = (!s.is_empty()).then_some(s);
        self
    }

    /// Sets the speaking rate multiplier, clamped to `0.1..=4.0`. Non-finite values are ignored.
    pub fn rate(mut self, rate: f32) -> Self {
        if rate.is_finite() {
            self.rate = rate.clamp(0.1, 4.0);
        }
        self
    }

    /// Sets the pitch multiplier, clamped to `0.5..=2.0`. Non-finite values are ignored.
    pub fn pitch(mut self, pitch: f32) -> Self {
        if pitch.is_finite() {
            self.pitch = pitch.clamp(0.5, 2.0);
        }
        self
    }

    /// Sets the output volume, clamped to `0.0..=1.0`. Non-finite values are ignored.
    pub fn volume(mut self, volume: f32) -> Self {
        if volume.is_finite() {
            self.volume = volume.clamp(0.0, 1.0);
        }
        self
    }

    /// Sets the iOS `AVAudioSession` lease policy for this utterance (defaults to
    /// [`SpeechAudioSession::DuckOthers`]). Ignored on non-iOS platforms.
    pub fn audio_session(mut self, policy: SpeechAudioSession) -> Self {
        self.audio_session = policy;
        self
    }

    /// Returns the requested voice ID, if any.
    #[inline]
    pub fn voice_id(&self) -> Option<&str> {
        self.voice.as_deref()
    }

    /// Returns the requested BCP 47 language tag, if any.
    #[inline]
    pub fn language_tag(&self) -> Option<&str> {
        self.language.as_deref()
    }

    /// Returns the clamped speaking rate in `0.1..=4.0`.
    #[inline]
    pub fn rate_value(&self) -> f32 {
        self.rate
    }

    /// Returns the clamped pitch multiplier in `0.5..=2.0`.
    #[inline]
    pub fn pitch_value(&self) -> f32 {
        self.pitch
    }

    /// Returns the clamped output volume in `0.0..=1.0`.
    #[inline]
    pub fn volume_value(&self) -> f32 {
        self.volume
    }

    /// Returns the configured iOS [`SpeechAudioSession`] policy.
    #[inline]
    pub const fn audio_session_policy(&self) -> SpeechAudioSession {
        self.audio_session
    }
}

/// Playback state of a [`Speech`](crate::Speech) synthesizer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SpeechState {
    /// No utterance is currently active.
    #[default]
    Idle,
    /// An utterance is actively being spoken.
    Speaking,
    /// The active utterance is paused and can be resumed.
    Paused,
    /// The active utterance was interrupted by the OS audio session (for example an incoming
    /// call or Siri on iOS) and stays paused until an explicit
    /// [`Speech::resume`](crate::Speech::resume).
    Interrupted,
}

/// Errors reported when synthesis cannot start or fails mid-utterance.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SpeechError {
    /// This target platform does not have a native speech backend.
    Unsupported,
    /// The platform speech service is not installed, disabled, or unreachable.
    Unavailable(String),
    /// The caller supplied invalid utterance input (for example exceeding [`MAX_UTTERANCE_BYTES`]).
    InvalidInput(String),
    /// The platform synthesizer reported a runtime error.
    Backend(String),
}

impl fmt::Display for SpeechError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => write!(f, "text-to-speech is not supported on this platform"),
            Self::Unavailable(msg) => write!(f, "speech service unavailable: {msg}"),
            Self::InvalidInput(msg) => write!(f, "invalid speech input: {msg}"),
            Self::Backend(msg) => write!(f, "speech backend error: {msg}"),
        }
    }
}

impl std::error::Error for SpeechError {}

/// Lifecycle and boundary events emitted by a [`Speech`](crate::Speech) handle.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SpeechEvent {
    /// The platform voice catalog changed; call [`Speech::voices`](crate::Speech::voices) to read it.
    VoicesChanged,
    /// Playback of utterance `id` started.
    Started { id: UtteranceId },
    /// The synthesizer reached a word boundary within the utterance's UTF-8 text.
    Word { id: UtteranceId, byte_range: Range<usize> },
    /// The synthesizer reached a sentence boundary within the utterance's UTF-8 text.
    Sentence { id: UtteranceId, byte_range: Range<usize> },
    /// Playback of utterance `id` paused.
    Paused { id: UtteranceId },
    /// Playback of utterance `id` was interrupted by the OS audio session and awaits an explicit
    /// [`Speech::resume`](crate::Speech::resume).
    Interrupted { id: UtteranceId },
    /// Playback of utterance `id` resumed from pause.
    Resumed { id: UtteranceId },
    /// Utterance `id` finished speaking.
    Finished { id: UtteranceId },
    /// Utterance `id` was cancelled before completion.
    Cancelled { id: UtteranceId },
    /// Utterance `id` failed with `error`.
    Failed { id: UtteranceId, error: SpeechError },
}

impl SpeechEvent {
    /// Returns `true` for high-frequency boundary events (`Word`, `Sentence`) that may be
    /// evicted before lifecycle events when the event ring reaches capacity.
    #[inline]
    pub(crate) const fn is_boundary(&self) -> bool {
        matches!(self, Self::Word { .. } | Self::Sentence { .. })
    }
}