//! Validation and resolution helpers for paired video/audio playback (`Player::tracks`) on Android.
//!
//! Android pairs two `MediaExtractor` + `MediaCodec` legs inside one `dev.rune.RuneMediaPlayer`
//! worker thread sharing a single `AudioTrack` clock and transport. HLS (`.m3u8`) playlists are
//! routed to Android's framework `MediaPlayer` (`RuneHlsEngine`), which cannot synchronize two
//! independent legs on one clock, so HLS legs are rejected explicitly.

use super::super::MediaSource;
use super::super::source::looks_like_hls_url;
use super::bridge::AndroidSourceSpec;
use super::state::{resolve_source_for_open, validate_source_syntax};

/// Error returned when either leg of `Player::tracks` is an HLS (`.m3u8`) playlist on Android.
pub(super) const PAIRED_HLS_UNSUPPORTED_ERROR: &str =
    "paired video and audio sources (Player::tracks) do not support HLS (.m3u8) on Android";

/// Returns `true` when `source` looks like an HLS (`.m3u8`) URL or local playlist path.
pub(super) fn is_hls_source(source: &MediaSource) -> bool {
    match source {
        MediaSource::Url(url) => looks_like_hls_url(url),
        MediaSource::File(path) => path.to_str().is_some_and(looks_like_hls_url),
        MediaSource::Stream(_) => false,
    }
}

/// Fast side-effect-free validation of both legs of `Player::tracks` at construction time.
pub(super) fn validate_paired_syntax(
    video: &MediaSource,
    video_headers: &[(String, String)],
    audio: &MediaSource,
    audio_headers: &[(String, String)],
) -> Result<(), String> {
    if video.is_live() || audio.is_live() {
        return Err(
            "paired video and audio sources (Player::tracks) do not support live byte streams"
                .to_owned(),
        );
    }
    validate_source_syntax(video, video_headers)?;
    validate_source_syntax(audio, audio_headers)?;
    if is_hls_source(video) || is_hls_source(audio) {
        return Err(PAIRED_HLS_UNSUPPORTED_ERROR.to_owned());
    }
    Ok(())
}

/// Resolves the separate audio leg of `Player::tracks` immediately before opening the JNI session.
pub(super) fn resolve_paired_audio(
    video: &MediaSource,
    audio: &MediaSource,
    audio_headers: &[(String, String)],
) -> Result<AndroidSourceSpec, String> {
    if is_hls_source(video) || is_hls_source(audio) {
        return Err(PAIRED_HLS_UNSUPPORTED_ERROR.to_owned());
    }
    resolve_source_for_open(audio, audio_headers)
}
