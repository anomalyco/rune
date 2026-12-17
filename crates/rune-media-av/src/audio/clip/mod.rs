//! Decoded PCM audio clips and gapless, sample-accurate sub-range looping built on
//! [`AudioOutput`](super::AudioOutput)'s pull / render callback mode.
//!
//! Callers decode or supply interleaved PCM once into a cheap, cloneable [`AudioClip`], then
//! play it through [`AudioClipPlayer`]. Playback wraps strictly at decoded PCM frame boundaries
//! (`Range<u64>`) inside the real-time render callback — leaving [`Player`](crate::Player)
//! (`AVPlayer`, Media Foundation, `<audio>`) untouched for video and streaming playback.

mod bounds;
pub(crate) mod decode;
mod gain;
#[cfg(feature = "audio-decode")]
mod native_decode;
mod player;
mod rate;
#[cfg(test)]
mod trim;

pub use bounds::AudioLoopBounds;
pub use player::AudioClipPlayer;

use super::machine::frames_to_duration;
use super::{MAX_CHANNELS, MAX_SAMPLE_RATE, MIN_CHANNELS, MIN_SAMPLE_RATE};
use std::fmt;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// Safety cap on decoded interleaved `f32` samples per [`AudioClip`] (64M samples = 256 MiB,
/// roughly 11 minutes of 48 kHz stereo PCM).
pub(crate) const MAX_CLIP_SAMPLES: usize = 64 * 1024 * 1024;

/// How encoder priming delay and trailing padding frames are handled when decoding an
/// [`AudioClip`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AudioTrim {
    /// Trim leading encoder priming delay and trailing padding automatically from container
    /// metadata where available (MP3 LAME/Xing/Info delay and padding, AAC/M4A `iTunSMPB` and
    /// `elst` edit lists, Ogg Vorbis granule positions, and Ogg/WebM Opus `pre_skip` and end
    /// granule position). Uncompressed formats without priming metadata (such as WAV and FLAC)
    /// are kept verbatim.
    #[default]
    Auto,
    /// Keep all raw decoded PCM frames without applying automatic container priming/padding trim.
    /// Useful when validating decoder margins or cropping explicitly with
    /// [`AudioLoopBounds::with_playable_range`] or [`AudioClip::slice`].
    None,
}

/// Error returned when decoding, constructing, slicing, or validating an [`AudioClip`] or
/// [`AudioLoopBounds`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AudioClipError {
    /// Sample rate or channel count is outside `AudioOutput`'s supported range
    /// (`8_000..=192_000` Hz, `1..=8` channels), sample length is not a whole multiple of
    /// `channels`, or the clip contains zero frames.
    InvalidFormat(String),
    /// A frame range (`playable_range`, `loop_range`, or `slice`) is empty, inverted, exceeds the
    /// clip's decoded frame count, or places `loop_range` outside `playable_range`.
    InvalidRange(String),
    /// Reading a clip file from disk failed.
    Io(String),
    /// The input format requires a disabled decoder feature (such as `audio-decode` or
    /// `ogg-audio`), uses an unsupported codec/container variant, or cannot read local files on
    /// this target.
    Unsupported(String),
    /// The container or codec stream was malformed or produced zero decoded frames.
    Decode(String),
    /// Decoded PCM exceeds the per-clip memory safety cap (256 MiB of interleaved `f32`).
    TooLarge(String),
}

impl fmt::Display for AudioClipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFormat(msg) => write!(f, "invalid audio clip format: {msg}"),
            Self::InvalidRange(msg) => write!(f, "invalid audio frame range: {msg}"),
            Self::Io(msg) => write!(f, "couldn't read audio clip: {msg}"),
            Self::Unsupported(msg) => write!(f, "unsupported audio clip format: {msg}"),
            Self::Decode(msg) => write!(f, "couldn't decode audio clip: {msg}"),
            Self::TooLarge(msg) => write!(f, "audio clip exceeds decode memory limit: {msg}"),
        }
    }
}

impl std::error::Error for AudioClipError {}

struct ClipData {
    sample_rate: u32,
    channels: u16,
    samples: Box<[f32]>,
    trimmed_leading_frames: u64,
    trimmed_trailing_frames: u64,
}

/// Immutable, cheap-to-clone decoded interleaved `f32` PCM clip for gapless playback with
/// [`AudioClipPlayer`].
///
/// All positions and ranges are measured in **decoded PCM frames** (one frame contains
/// [`channels`](Self::channels) interleaved `f32` samples in `[-1.0, 1.0]`). Non-finite samples
/// are sanitized to `0.0` at construction time.
///
/// ```
/// use rune_media_av::AudioClip;
///
/// let clip = AudioClip::from_pcm_f32(48_000, 1, vec![0.0; 480])?;
/// assert_eq!(clip.sample_rate(), 48_000);
/// assert_eq!(clip.channels(), 1);
/// assert_eq!(clip.total_frames(), 480);
/// # Ok::<(), rune_media_av::AudioClipError>(())
/// ```
#[derive(Clone)]
pub struct AudioClip {
    inner: Arc<ClipData>,
}

impl fmt::Debug for AudioClip {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AudioClip")
            .field("sample_rate", &self.inner.sample_rate)
            .field("channels", &self.inner.channels)
            .field("total_frames", &self.total_frames())
            .field("trimmed_leading_frames", &self.inner.trimmed_leading_frames)
            .field("trimmed_trailing_frames", &self.inner.trimmed_trailing_frames)
            .finish()
    }
}

impl AudioClip {
    /// Builds a clip from interleaved `f32` PCM samples in `[-1.0, 1.0]`.
    ///
    /// Non-finite samples (`NaN`, `±inf`) are replaced with `0.0`.
    pub fn from_pcm_f32(
        sample_rate: u32,
        channels: u16,
        mut samples: Vec<f32>,
    ) -> Result<Self, AudioClipError> {
        validate_format(sample_rate, channels, samples.len())?;
        for s in &mut samples {
            if !s.is_finite() {
                *s = 0.0;
            }
        }
        Ok(Self::from_validated(sample_rate, channels, samples, 0, 0))
    }

    /// Builds a clip from interleaved signed 16-bit PCM samples (`i16`), normalized to `[-1.0, 1.0]`.
    pub fn from_pcm_i16(
        sample_rate: u32,
        channels: u16,
        samples: &[i16],
    ) -> Result<Self, AudioClipError> {
        validate_format(sample_rate, channels, samples.len())?;
        let pcm: Vec<f32> = samples.iter().map(|&s| f32::from(s) / 32_768.0).collect();
        Ok(Self::from_validated(sample_rate, channels, pcm, 0, 0))
    }

    /// Decodes an uncompressed `RIFF`/`WAVE` byte buffer (8/16/24/32-bit PCM, 32/64-bit IEEE float,
    /// and `WAVE_FORMAT_EXTENSIBLE`). Always available, even with default features disabled.
    /// Truncated or `0xFFFF_FFFF`-sized `data` chunks decode all complete frames present (still
    /// rejecting `data` chunks with zero complete frames).
    pub fn from_wav_bytes(bytes: &[u8]) -> Result<Self, AudioClipError> {
        let decoded = decode::decode_wav(bytes)?;
        Self::from_decoded(decoded)
    }

    /// Decodes an audio asset from memory with automatic container priming/padding trimming
    /// ([`AudioTrim::Auto`]).
    ///
    /// Always supports uncompressed WAV. With the opt-in `audio-decode` feature, also supports
    /// MP3, AAC/M4A/MP4, Ogg Vorbis, Ogg Opus, WebM/Matroska (Vorbis and Opus), FLAC, and AIFF.
    /// With only `ogg-audio` enabled, also supports Ogg and WebM/Matroska (Vorbis and Opus).
    pub fn decode(bytes: Vec<u8>) -> Result<Self, AudioClipError> {
        Self::decode_with_hint(bytes, None, AudioTrim::Auto)
    }

    /// Decodes an audio asset from memory with an optional file extension hint (such as `"mp3"`,
    /// `"m4a"`, `"ogg"`, or `"wav"`) and explicit [`AudioTrim`] mode.
    pub fn decode_with_hint(
        bytes: Vec<u8>,
        extension: Option<&str>,
        trim: AudioTrim,
    ) -> Result<Self, AudioClipError> {
        let decoded = decode::decode_bytes(bytes, extension, trim)?;
        Self::from_decoded(decoded)
    }

    /// Reads and decodes a local audio file with automatic container priming/padding trimming
    /// ([`AudioTrim::Auto`]).
    ///
    /// Returns [`AudioClipError::Unsupported`] on `wasm32` where local filesystem access is
    /// unavailable; use [`decode`](Self::decode) or [`decode_with_hint`](Self::decode_with_hint)
    /// on the web.
    #[inline]
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, AudioClipError> {
        Self::from_file_inner(path.as_ref(), AudioTrim::Auto)
    }

    /// Reads and decodes a local audio file with an explicit [`AudioTrim`] mode.
    #[inline]
    pub fn from_file_with_trim(
        path: impl AsRef<Path>,
        trim: AudioTrim,
    ) -> Result<Self, AudioClipError> {
        Self::from_file_inner(path.as_ref(), trim)
    }

    /// Non-generic body shared by every `impl AsRef<Path>` instantiation of
    /// [`from_file_with_trim`](Self::from_file_with_trim).
    fn from_file_inner(path: &Path, trim: AudioTrim) -> Result<Self, AudioClipError> {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            let _ = (path, trim);
            Err(AudioClipError::Unsupported(
                "reading local audio files isn't supported on wasm32; use AudioClip::decode".into(),
            ))
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            let bytes = std::fs::read(path).map_err(|e| clip_io_err_cold(path, &e))?;
            let ext = path.extension().and_then(|e| e.to_str());
            Self::decode_with_hint(bytes, ext, trim)
        }
    }

    pub(crate) fn from_decoded(decoded: decode::DecodedPcm) -> Result<Self, AudioClipError> {
        validate_format(decoded.sample_rate, decoded.channels, decoded.samples.len())?;
        Ok(Self::from_validated(
            decoded.sample_rate,
            decoded.channels,
            decoded.samples,
            decoded.trimmed_leading_frames,
            decoded.trimmed_trailing_frames,
        ))
    }

    fn from_validated(
        sample_rate: u32,
        channels: u16,
        samples: Vec<f32>,
        trimmed_leading_frames: u64,
        trimmed_trailing_frames: u64,
    ) -> Self {
        Self {
            inner: Arc::new(ClipData {
                sample_rate,
                channels,
                samples: samples.into_boxed_slice(),
                trimmed_leading_frames,
                trimmed_trailing_frames,
            }),
        }
    }

    /// Decoded source sample rate in Hz (`8_000..=192_000`).
    pub fn sample_rate(&self) -> u32 {
        self.inner.sample_rate
    }

    /// Interleaved channel count per frame (`1..=8`).
    pub fn channels(&self) -> u16 {
        self.inner.channels
    }

    /// Total decoded PCM frames in this clip (after any automatic or explicit trimming).
    pub fn total_frames(&self) -> u64 {
        (self.inner.samples.len() / usize::from(self.inner.channels)) as u64
    }

    /// Total duration of this clip corresponding to [`total_frames`](Self::total_frames) at
    /// [`sample_rate`](Self::sample_rate).
    pub fn duration(&self) -> Duration {
        frames_to_duration(self.total_frames(), self.inner.sample_rate)
    }

    /// All interleaved `f32` PCM samples (`total_frames() * channels()` elements).
    pub fn samples(&self) -> &[f32] {
        &self.inner.samples
    }

    /// Returns the interleaved channel slice for decoded frame `index`, or `None` if out of bounds.
    pub fn frame(&self, index: u64) -> Option<&[f32]> {
        if index >= self.total_frames() {
            return None;
        }
        let ch = usize::from(self.inner.channels);
        let start = (index as usize).checked_mul(ch)?;
        self.inner.samples.get(start..start + ch)
    }

    /// Number of leading encoder priming (or sliced) frames removed from the source stream.
    pub fn trimmed_leading_frames(&self) -> u64 {
        self.inner.trimmed_leading_frames
    }

    /// Number of trailing encoder padding (or sliced) frames removed from the source stream.
    pub fn trimmed_trailing_frames(&self) -> u64 {
        self.inner.trimmed_trailing_frames
    }

    /// Returns a new [`AudioClip`] cropped to the exact decoded PCM frame `range` (`start..end`).
    ///
    /// Cumulative [`trimmed_leading_frames`](Self::trimmed_leading_frames) and
    /// [`trimmed_trailing_frames`](Self::trimmed_trailing_frames) reflect the additional crop.
    pub fn slice(&self, range: Range<u64>) -> Result<Self, AudioClipError> {
        let total = self.total_frames();
        if range.start >= range.end || range.end > total {
            return Err(slice_range_err_cold(&range, total));
        }
        let ch = usize::from(self.inner.channels);
        let start = (range.start as usize) * ch;
        let end = (range.end as usize) * ch;
        let samples = self.inner.samples[start..end].to_vec();
        Ok(Self::from_validated(
            self.inner.sample_rate,
            self.inner.channels,
            samples,
            self.inner.trimmed_leading_frames.saturating_add(range.start),
            self.inner.trimmed_trailing_frames.saturating_add(total - range.end),
        ))
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[cold]
#[inline(never)]
fn clip_io_err_cold(path: &Path, err: &std::io::Error) -> AudioClipError {
    AudioClipError::Io(format!("{}: {err}", path.display()))
}

#[cold]
#[inline(never)]
fn slice_range_err_cold(range: &Range<u64>, total: u64) -> AudioClipError {
    AudioClipError::InvalidRange(format!(
        "slice {}..{} must satisfy start < end <= {total}",
        range.start, range.end
    ))
}

pub(crate) fn validate_format(
    sample_rate: u32,
    channels: u16,
    sample_len: usize,
) -> Result<(), AudioClipError> {
    if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&sample_rate) {
        return Err(AudioClipError::InvalidFormat(format!(
            "sample rate {sample_rate} Hz outside {MIN_SAMPLE_RATE}..={MAX_SAMPLE_RATE}"
        )));
    }
    if !(MIN_CHANNELS..=MAX_CHANNELS).contains(&channels) {
        return Err(AudioClipError::InvalidFormat(format!(
            "channel count {channels} outside {MIN_CHANNELS}..={MAX_CHANNELS}"
        )));
    }
    if sample_len > MAX_CLIP_SAMPLES {
        return Err(AudioClipError::TooLarge(format!(
            "{sample_len} samples exceeds cap of {MAX_CLIP_SAMPLES} samples (256 MiB)"
        )));
    }
    let ch = usize::from(channels);
    if !sample_len.is_multiple_of(ch) {
        return Err(AudioClipError::InvalidFormat(format!(
            "sample count {sample_len} is not a whole multiple of {channels} channels"
        )));
    }
    if sample_len == 0 {
        return Err(AudioClipError::InvalidFormat("audio clip contains zero frames".into()));
    }
    Ok(())
}

#[cfg(test)]
mod bounds_tests;
#[cfg(test)]
mod decode_tests;
#[cfg(test)]
mod gain_tests;
#[cfg(test)]
mod tests;
